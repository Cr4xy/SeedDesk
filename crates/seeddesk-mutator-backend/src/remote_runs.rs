//! A chat's tools for its own runs on `SDScheduler` local and remote runners
//! (`docs/agents/reference/GATE_RUNNER_SERVERS.md`, "Remote runs for agents").
//!
//! Every call goes to `SDScheduler` over its Unix socket (`sdscheduler_ipc`).
//! The gateway scopes every query strictly to requests whose `chat_id` is
//! `self.chat`; a run belonging to another chat is answered identically to
//! one that does not exist.

use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use seeddesk_workflow::sdscheduler_ipc::{self, OverallStatus, RunningJobStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};

pub const LIST_TOOL: &str = "remote_runs";
pub const FETCH_TOOL: &str = "fetch_remote_artifact";
pub const SEARCH_TOOL: &str = "search_remote_log";
pub const INSPECT_TOOL: &str = "inspect_remote_run";
pub const ALLOWANCE_TOOL: &str = "raise_remote_allowance";
pub const TOOL_NAMES: [&str; 5] = [
    LIST_TOOL,
    FETCH_TOOL,
    SEARCH_TOOL,
    INSPECT_TOOL,
    ALLOWANCE_TOOL,
];

/// Where fetched files go, below the worktree: Git ignores `.artifacts/`, so
/// a fetch never makes the worktree dirty.
pub const FETCH_DIRECTORY: &str = ".artifacts/remote-runs";
const FETCH_LABEL: &str = "fetched remote artifact directory";

pub const MAX_NAME_BYTES: usize = 1024;
pub const MAX_PATTERN_CHARACTERS: usize = 256;
pub const MAX_CONTEXT_LINES: u32 = 5;
pub const MAX_LINES: u32 = 500;
pub const MAX_REASON_BYTES: usize = 512;
pub const MAX_PROCESS_ID: u32 = 1 << 30;
const MAX_ATTEMPT_BYTES: usize = 128;
const MAX_RUN_BYTES: usize = 128;
const MAX_LOG_READ_BYTES: u64 = 512 * 1024;
const MAX_LOG_COMPLETE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SEARCH_TEXT_BYTES: usize = 64 * 1024;
const MAX_SEARCH_LINE_BYTES: usize = 1024;
pub const DEFAULT_ALLOWANCE_BYTES: u64 = 10_000_000;
/// The most of a run's kept files a fetch asks `SDScheduler` for, its own
/// ceiling: the smallest come first.
pub const FETCH_MAX_BYTES: u64 = 1 << 30;
/// Where `SDScheduler` fetches a run's kept files, once, below the run folder.
const FETCH_BUNDLE: &str = ".artifacts-bundle";
pub const MAX_ALLOWANCE_BYTES: u64 = 100_000_000;

/// How long one `SDScheduler` query may take (artifact fetches over SSH can
/// take longer than quick status calls).
const SERVICE_WAIT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    List {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<String>,
    },
    Fetch {
        run: String,
        name: String,
    },
    Search {
        run: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pattern: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ignore_case: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_lines: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tail: Option<u32>,
    },
    Inspect {
        run: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        process_id: Option<u32>,
    },
    RaiseAllowance {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<String>,
        allowance_bytes: u64,
        reason: String,
    },
}

pub fn parse(tool: &str, arguments: &Value) -> Result<Request> {
    let action = match tool {
        LIST_TOOL => "list",
        FETCH_TOOL => "fetch",
        SEARCH_TOOL => "search",
        INSPECT_TOOL => "inspect",
        ALLOWANCE_TOOL => "raise_allowance",
        other => bail!("{other} is not a remote run tool"),
    };
    let mut object = arguments
        .as_object()
        .cloned()
        .context("the arguments must be an object")?;
    ensure!(
        !object.contains_key("action"),
        "{tool} takes no action argument"
    );
    object.insert("action".to_owned(), json!(action));
    let request: Request = serde_json::from_value(Value::Object(object))
        .with_context(|| format!("{tool} was called with arguments it does not take"))?;
    request.validate()?;
    Ok(request)
}

fn is_run(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_RUN_BYTES || value.contains("..") {
        return false;
    }
    let bytes = value.as_bytes();
    (bytes[0].is_ascii_digit() || bytes[0].is_ascii_lowercase())
        && bytes.iter().all(|byte| {
            byte.is_ascii_digit() || byte.is_ascii_lowercase() || b"_.:#-".contains(byte)
        })
}

fn validate_run(run: &str) -> Result<()> {
    ensure!(
        is_run(run),
        "run must be a remote run identity listed by remote_runs"
    );
    Ok(())
}

/// Whether `name` has the shape of a gate runner server's name as SDScheduler
/// accepts one, or of `local`, so that a message may name it as written.
pub fn plain_server_name(name: &str) -> bool {
    name.len() <= 255
        && !name.contains("..")
        && name
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-@".contains(&byte))
}

/// The size of the regular file `name` in `folder`, looked at without
/// following a link: `None` when nothing stands there, and an error when
/// something other than a regular file does.
fn regular_file_size(
    folder: &crate::HeldDirectory,
    name: &str,
    path: &Path,
) -> Result<Option<u64>> {
    use std::os::fd::AsRawFd;
    let c_name =
        std::ffi::CString::new(name).with_context(|| format!("name {}", path.display()))?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the descriptor is held by `folder`, the name is a C string,
    // and `stat` is written by the call before it is read.
    if unsafe {
        libc::fstatat(
            folder.descriptor().as_raw_fd(),
            c_name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error).with_context(|| format!("inspect {}", path.display()));
    }
    // SAFETY: fstatat succeeded, so it filled `stat`.
    let stat = unsafe { stat.assume_init() };
    ensure!(
        stat.st_mode & libc::S_IFMT == libc::S_IFREG,
        "{} is not a regular file",
        path.display()
    );
    Ok(Some(stat.st_size as u64))
}

pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name.len() <= MAX_NAME_BYTES,
        "name must be 1 to {MAX_NAME_BYTES} bytes"
    );
    ensure!(
        !name.chars().any(char::is_control)
            && name.split('/').all(|part| !matches!(part, "" | "." | "..")),
        "name must be a relative path from the run's artifact index, without empty, . or .. parts"
    );
    Ok(())
}

impl Request {
    pub const fn tool(&self) -> &'static str {
        match self {
            Self::List { .. } => LIST_TOOL,
            Self::Fetch { .. } => FETCH_TOOL,
            Self::Search { .. } => SEARCH_TOOL,
            Self::Inspect { .. } => INSPECT_TOOL,
            Self::RaiseAllowance { .. } => ALLOWANCE_TOOL,
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::List { run } => {
                if let Some(run) = run {
                    validate_run(run)?;
                }
            }
            Self::Fetch { run, name } => {
                validate_run(run)?;
                validate_name(name)?;
            }
            Self::Search {
                run,
                name,
                pattern,
                ignore_case: _,
                context,
                max_lines,
                tail,
            } => {
                validate_run(run)?;
                if let Some(name) = name {
                    validate_name(name)?;
                }
                ensure!(
                    pattern.is_some() != tail.is_some(),
                    "pass pattern to search the log, or tail to read its last lines, not both"
                );
                if let Some(pattern) = pattern {
                    ensure!(
                        (1..=MAX_PATTERN_CHARACTERS).contains(&pattern.chars().count())
                            && !pattern.contains(['\n', '\r']),
                        "pattern must be 1 to {MAX_PATTERN_CHARACTERS} characters on one line"
                    );
                }
                ensure!(
                    pattern.is_some() || context.is_none(),
                    "context applies only to a pattern search"
                );
                ensure!(
                    context.is_none_or(|context| context <= MAX_CONTEXT_LINES),
                    "context must be 0 to {MAX_CONTEXT_LINES} lines"
                );
                for (field, value) in [("max_lines", max_lines), ("tail", tail)] {
                    ensure!(
                        value.is_none_or(|value| (1..=MAX_LINES).contains(&value)),
                        "{field} must be 1 to {MAX_LINES} lines"
                    );
                }
            }
            Self::Inspect { run, process_id } => {
                validate_run(run)?;
                ensure!(
                    process_id.is_none_or(|pid| (1..=MAX_PROCESS_ID).contains(&pid)),
                    "process_id must be the number of one process in the run's snapshot"
                );
            }
            Self::RaiseAllowance {
                run,
                attempt,
                allowance_bytes,
                reason,
            } => {
                ensure!(
                    run.is_some() != attempt.is_some(),
                    "pass run or attempt, not both"
                );
                if let Some(run) = run {
                    validate_run(run)?;
                }
                if let Some(attempt) = attempt {
                    ensure!(
                        !attempt.is_empty()
                            && attempt.len() <= MAX_ATTEMPT_BYTES
                            && attempt
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte)),
                        "attempt must be the attempt identity remote_runs lists"
                    );
                }
                ensure!(
                    (DEFAULT_ALLOWANCE_BYTES..=MAX_ALLOWANCE_BYTES).contains(allowance_bytes),
                    "allowance_bytes must be between {DEFAULT_ALLOWANCE_BYTES} and {MAX_ALLOWANCE_BYTES}"
                );
                let trimmed = reason.trim();
                ensure!(
                    !trimmed.is_empty() && trimmed.len() <= MAX_REASON_BYTES,
                    "reason must be 1 to {MAX_REASON_BYTES} bytes"
                );
            }
        }
        Ok(())
    }
}

fn run_property() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": MAX_RUN_BYTES})
}

pub fn list_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "properties": {"run": run_property()},
    })
}

pub fn fetch_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "properties": {
            "run": run_property(),
            "name": {"type": "string", "minLength": 1, "maxLength": MAX_NAME_BYTES},
        },
        "required": ["run", "name"],
    })
}

pub fn search_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "properties": {
            "run": run_property(),
            "name": {"type": "string", "minLength": 1, "maxLength": MAX_NAME_BYTES},
            "pattern": {"type": "string", "minLength": 1, "maxLength": MAX_PATTERN_CHARACTERS},
            "ignore_case": {"type": "boolean"},
            "context": {"type": "integer", "minimum": 0, "maximum": MAX_CONTEXT_LINES},
            "max_lines": {"type": "integer", "minimum": 1, "maximum": MAX_LINES},
            "tail": {"type": "integer", "minimum": 1, "maximum": MAX_LINES},
        },
        "required": ["run"],
    })
}

pub fn inspect_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "properties": {
            "run": run_property(),
            "process_id": {"type": "integer", "minimum": 1, "maximum": MAX_PROCESS_ID},
        },
        "required": ["run"],
    })
}

pub fn allowance_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "properties": {
            "run": run_property(),
            "attempt": {"type": "string", "minLength": 1, "maxLength": MAX_ATTEMPT_BYTES},
            "allowance_bytes": {"type": "integer", "minimum": DEFAULT_ALLOWANCE_BYTES, "maximum": MAX_ALLOWANCE_BYTES},
            "reason": {"type": "string", "minLength": 1, "maxLength": MAX_REASON_BYTES},
        },
        "required": ["allowance_bytes", "reason"],
    })
}

pub const LIST_DESCRIPTION: &str = "List up to 32 active SDScheduler runs (or pass run for its artifacts). Only this chat's runs. No VM grant needed.";
pub const FETCH_DESCRIPTION: &str = "Fetch one file a remote run kept; the answer names where it is below .artifacts/remote-runs/RUN/. output.log brings the complete log (up to 128 MiB); other kept files come up to 1 GiB, the smallest first. Only this chat's runs. No VM grant needed.";
pub const SEARCH_DESCRIPTION: &str = "Search a run log literally across the complete log (pattern, optional ignore_case/context) or read last lines (tail, max 500 lines/64 KiB); default file output.log. Only this chat's runs.";
pub const INSPECT_DESCRIPTION: &str = "Snapshot a live run's runner, state, CPU/RAM/swap, log growth, and unfinished tests. Only this chat's runs.";
pub const ALLOWANCE_DESCRIPTION: &str =
    "Record a remote data-allowance note (10–100 MB). Only this chat's attempts.";

/// Constructed by the trusted chat host, never from provider arguments.
#[derive(Debug)]
pub struct Gateway {
    pub socket: PathBuf,
    /// This chat's identity: only requests with this `chat_id` are visible.
    pub chat: String,
    pub worktree: PathBuf,
    pub directory: PathBuf,
}

enum Answer {
    Result(Value),
    Refused(String),
}

struct ChatRun {
    run_id: String,
    request_id: u64,
    job_id: String,
    job_entry: Value,
    live: Option<RunningJobStatus>,
    supports_log_range: bool,
}

struct LogWindow {
    text: String,
    offset: u64,
    next_offset: u64,
    size: u64,
}

fn clip_line(line: &str, max_bytes: usize) -> &str {
    if line.len() <= max_bytes {
        return line;
    }
    let mut end = max_bytes;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[..end]
}

/// Streams a job's complete log from `SDScheduler` one `read_log_range` window
/// at a time so fetching large logs never buffers the whole file in memory.
struct WindowLogReader<'a> {
    gateway: &'a Gateway,
    entry: &'a ChatRun,
    buffer: Vec<u8>,
    cursor: usize,
    next_offset: u64,
    total_size: u64,
    yielded: u64,
    max_bytes: u64,
    done: bool,
    capped: bool,
    stopped_reason: Option<String>,
}

impl<'a> WindowLogReader<'a> {
    fn new(gateway: &'a Gateway, entry: &'a ChatRun, first: LogWindow, max_bytes: u64) -> Self {
        let done = first.next_offset >= first.size || first.next_offset == first.offset;
        Self {
            gateway,
            entry,
            buffer: first.text.into_bytes(),
            cursor: 0,
            next_offset: first.next_offset,
            total_size: first.size,
            yielded: 0,
            max_bytes,
            done,
            capped: false,
            stopped_reason: None,
        }
    }
}

impl io::Read for WindowLogReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.yielded >= self.max_bytes {
                if !self.done || self.cursor < self.buffer.len() {
                    self.capped = true;
                }
                return Ok(0);
            }
            if self.cursor < self.buffer.len() {
                let remaining = self.buffer.len() - self.cursor;
                let budget = usize::try_from(self.max_bytes - self.yielded).unwrap_or(usize::MAX);
                let take = remaining.min(out.len()).min(budget);
                out[..take].copy_from_slice(&self.buffer[self.cursor..self.cursor + take]);
                self.cursor += take;
                self.yielded += take as u64;
                if self.yielded >= self.max_bytes && (!self.done || self.cursor < self.buffer.len())
                {
                    self.capped = true;
                }
                return Ok(take);
            }
            if self.done {
                return Ok(0);
            }
            match self
                .gateway
                .request_log_window(self.entry, self.next_offset)
            {
                Some(window) => {
                    self.total_size = window.size;
                    self.done =
                        window.next_offset >= window.size || window.next_offset == window.offset;
                    self.next_offset = window.next_offset;
                    self.buffer = window.text.into_bytes();
                    self.cursor = 0;
                }
                None => {
                    self.stopped_reason = Some(format!(
                        "SDScheduler stopped answering at byte {}",
                        self.next_offset
                    ));
                    self.done = true;
                    return Ok(0);
                }
            }
        }
    }
}

impl Gateway {
    pub fn answer(&self, request: &Request) -> VmPortalReply {
        if let Err(error) = request.validate() {
            return VmPortalReply::new(
                VmPortalOutcome::Refused,
                format!("{error:#}"),
                json!({"tool": request.tool()}),
            );
        }
        let answered = match request {
            Request::List { run: None } => self.list_runs(),
            Request::List { run: Some(run) } => self.list_one(run),
            Request::Fetch { run, name } => self.fetch(run, name),
            Request::Search {
                run,
                name,
                pattern,
                ignore_case,
                context,
                max_lines,
                tail,
            } => self.search(
                run,
                name.as_deref(),
                pattern.as_deref(),
                *ignore_case,
                context.unwrap_or(0),
                max_lines.unwrap_or(200),
                *tail,
            ),
            Request::Inspect { run, .. } => self.inspect(run),
            Request::RaiseAllowance {
                allowance_bytes, ..
            } => Ok(Answer::Result(json!({
                "allowance": { "allowance_bytes": allowance_bytes },
                "managed_by": "sdscheduler",
            }))),
        };
        match answered {
            Ok(Answer::Result(data)) => {
                VmPortalReply::new(VmPortalOutcome::Ok, summary(request, &data), data)
            }
            Ok(Answer::Refused(text)) => VmPortalReply::new(
                VmPortalOutcome::Refused,
                text,
                json!({"tool": request.tool()}),
            ),
            Err(error) => VmPortalReply::new(
                VmPortalOutcome::Unavailable,
                format!("{error:#}"),
                json!({"tool": request.tool()}),
            ),
        }
    }

    fn matches_chat_request(&self, chat_id: Option<&str>) -> bool {
        chat_id == Some(self.chat.as_str())
    }

    fn push_request_runs(
        &self,
        req_id: u64,
        detail: &Value,
        overall: &OverallStatus,
        runs: &mut Vec<ChatRun>,
    ) {
        let Some(jobs) = detail.get("jobs").and_then(Value::as_array) else {
            return;
        };
        let supports_log_range = overall
            .features
            .iter()
            .any(|feature| feature == "read_log_range");
        for entry in jobs {
            let Some(job_id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let state = entry.get("state").and_then(Value::as_str).unwrap_or("");
            if matches!(state, "waiting" | "blocked") {
                continue;
            }
            let live = overall
                .runs
                .iter()
                .find(|run| run.request == req_id && run.job == job_id)
                .cloned();
            let run_id = format!("{req_id}:{job_id}");
            runs.push(ChatRun {
                run_id,
                request_id: req_id,
                job_id: job_id.to_owned(),
                job_entry: entry.clone(),
                live,
                supports_log_range,
            });
        }
    }

    fn chat_runs(&self) -> Result<(OverallStatus, Vec<ChatRun>)> {
        let overall = sdscheduler_ipc::status(&self.socket, SERVICE_WAIT)
            .context("could not reach SDScheduler")?;
        let mut req_ids: BTreeSet<u64> = overall
            .active
            .iter()
            .filter(|req| self.matches_chat_request(req.chat_id.as_deref()))
            .map(|req| req.id)
            .collect();
        if overall
            .features
            .iter()
            .any(|feature| feature == "recent_requests")
        {
            if let Ok(recent) =
                sdscheduler_ipc::recent_requests(&self.socket, 64, Some(&self.chat), SERVICE_WAIT)
            {
                if let Some(list) = recent.get("requests").and_then(Value::as_array) {
                    for item in list {
                        let Some(id) = item.get("id").and_then(Value::as_u64) else {
                            continue;
                        };
                        let chat_id = item.get("chat_id").and_then(Value::as_str);
                        if self.matches_chat_request(chat_id) {
                            req_ids.insert(id);
                        }
                    }
                }
            }
        }
        let mut runs = Vec::new();
        for req_id in req_ids.into_iter().rev() {
            let Ok(detail) = sdscheduler_ipc::request_status(&self.socket, req_id, SERVICE_WAIT)
            else {
                continue;
            };
            self.push_request_runs(req_id, &detail, &overall, &mut runs);
        }
        runs.sort_by(|left, right| {
            let rank = |entry: &ChatRun| -> u8 {
                match entry
                    .job_entry
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                {
                    "failed" => 0,
                    "running" => 1,
                    "cancelled" => 2,
                    "passed" => 3,
                    _ => 4,
                }
            };
            rank(left)
                .cmp(&rank(right))
                .then_with(|| right.request_id.cmp(&left.request_id))
                .then_with(|| left.job_id.cmp(&right.job_id))
        });
        Ok((overall, runs))
    }

    fn find_run(&self, run_ref: &str) -> Result<Option<ChatRun>> {
        let (overall, runs) = self.chat_runs()?;
        if let Some(found) = runs.into_iter().find(|entry| {
            entry.run_id == run_ref
                || entry.live.as_ref().is_some_and(|live| live.run == run_ref)
                || entry
                    .job_entry
                    .get("run_id")
                    .and_then(Value::as_str)
                    .is_some_and(|rid| rid == run_ref)
        }) {
            return Ok(Some(found));
        }
        // Fallback for ended/evicted requests addressed explicitly as `<request_id>:<job_id>`.
        if let Some((req_raw, job_id)) = run_ref.split_once(':') {
            if let Ok(req_id) = req_raw.parse::<u64>() {
                if let Ok(detail) =
                    sdscheduler_ipc::request_status(&self.socket, req_id, SERVICE_WAIT)
                {
                    let chat_id = detail.get("chat_id").and_then(Value::as_str);
                    if self.matches_chat_request(chat_id) {
                        let mut direct = Vec::new();
                        self.push_request_runs(req_id, &detail, &overall, &mut direct);
                        return Ok(direct.into_iter().find(|entry| entry.job_id == job_id));
                    }
                }
            }
        }
        Ok(None)
    }

    fn list_runs(&self) -> Result<Answer> {
        let (_overall, runs) = self.chat_runs()?;
        let serialized: Vec<Value> = runs
            .into_iter()
            .take(32)
            .map(|entry| {
                let state = entry
                    .job_entry
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let finished = matches!(state, "passed" | "failed" | "cancelled");
                let runner = entry
                    .live
                    .as_ref()
                    .map(|live| live.runner.as_str())
                    .or_else(|| entry.job_entry.get("runner").and_then(Value::as_str))
                    .unwrap_or("local");
                json!({
                    "run": entry.run_id,
                    "request": entry.request_id,
                    "job": entry.job_id,
                    "server": runner,
                    "state": state,
                    "finished": finished,
                    "seconds": entry.live.as_ref().map(|live| live.seconds),
                    "cpu": entry.live.as_ref().and_then(|live| live.cpu),
                    "ram": entry.live.as_ref().and_then(|live| live.ram),
                    "log_bytes": entry.job_entry.get("log_bytes").cloned().unwrap_or(Value::Null),
                    "log_mtime": entry.job_entry.get("log_mtime").cloned().unwrap_or(Value::Null),
                    "progress_unfinished": entry.job_entry.get("progress_unfinished").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        Ok(Answer::Result(json!({ "runs": serialized })))
    }

    fn list_one(&self, run_ref: &str) -> Result<Answer> {
        let Some(entry) = self.find_run(run_ref)? else {
            return Ok(Answer::Refused(
                "This chat has no remote run with that identity.".to_owned(),
            ));
        };
        let state = entry
            .job_entry
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let log_size = entry
            .job_entry
            .get("log_bytes")
            .and_then(Value::as_u64)
            .or_else(|| {
                entry
                    .job_entry
                    .get("log_tail")
                    .and_then(Value::as_str)
                    .map(|tail| tail.len() as u64)
            })
            .unwrap_or(0);
        let mut artifacts = vec![json!({
            "name": "output.log",
            "size_bytes": log_size,
        })];
        let mut listed_vm_files = false;
        if let Some(files) = entry
            .job_entry
            .get("vm_artifact_files")
            .and_then(Value::as_array)
        {
            for item in files {
                if let Some(name) = item.as_str() {
                    artifacts.push(json!({"name": name}));
                    listed_vm_files = true;
                }
            }
        }
        if !listed_vm_files {
            if let Some(vm_artifacts) = entry
                .job_entry
                .get("vm_artifacts")
                .and_then(Value::as_array)
            {
                for item in vm_artifacts {
                    if let Some(name) = item.as_str() {
                        artifacts.push(json!({"name": name}));
                    }
                }
            } else if entry
                .job_entry
                .get("vm_artifacts")
                .and_then(Value::as_str)
                .is_some_and(|path| !path.is_empty())
            {
                artifacts.push(json!({
                    "name": "vm-artifacts",
                    "directory": true,
                }));
            }
        }
        Ok(Answer::Result(json!({
            "run": entry.run_id,
            "request": entry.request_id,
            "job": entry.job_id,
            "server": entry.job_entry.get("runner").and_then(Value::as_str).unwrap_or("local"),
            "state": state,
            "finished": matches!(state, "passed" | "failed" | "cancelled"),
            "artifacts": artifacts,
        })))
    }

    fn request_log_window(&self, entry: &ChatRun, offset: u64) -> Option<LogWindow> {
        let reply = sdscheduler_ipc::read_log_range(
            &self.socket,
            entry.request_id,
            &entry.job_id,
            offset,
            MAX_LOG_READ_BYTES,
            SERVICE_WAIT,
        )
        .ok()?;
        if reply.get("available") != Some(&Value::Bool(true)) {
            return None;
        }
        let text = reply.get("text").and_then(Value::as_str)?;
        let next_offset = reply.get("next_offset").and_then(Value::as_u64)?;
        let size = reply.get("size").and_then(Value::as_u64)?;
        if next_offset < offset {
            return None;
        }
        Some(LogWindow {
            text: text.to_owned(),
            offset,
            next_offset,
            size,
        })
    }

    fn search_windowed(
        &self,
        entry: &ChatRun,
        first: LogWindow,
        pattern: &str,
        ignore_case: bool,
        context: u32,
        max_lines: u32,
    ) -> Value {
        struct WindowSearch {
            needle: String,
            ignore_case: bool,
            ctx: usize,
            limit: usize,
            before_ring: VecDeque<(usize, String)>,
            out_lines: Vec<Value>,
            used_bytes: usize,
            last_emitted_line: usize,
            after_remaining: usize,
            matched: usize,
            line_count: usize,
            output_truncated: bool,
        }

        impl WindowSearch {
            fn emit_line(&mut self, num: usize, text: &str) {
                if num <= self.last_emitted_line || self.output_truncated {
                    return;
                }
                let snippet = clip_line(text, MAX_SEARCH_LINE_BYTES);
                if self.out_lines.len() >= self.limit
                    || (self.used_bytes + snippet.len() > MAX_SEARCH_TEXT_BYTES
                        && !self.out_lines.is_empty())
                {
                    self.output_truncated = true;
                    return;
                }
                self.used_bytes += snippet.len();
                self.out_lines.push(json!([num, snippet]));
                self.last_emitted_line = num;
            }

            fn process_line(&mut self, raw_line: &str) {
                let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                self.line_count += 1;
                let hit = if self.ignore_case {
                    line.to_lowercase().contains(&self.needle)
                } else {
                    line.contains(&self.needle)
                };
                if hit {
                    self.matched += 1;
                    let pending: Vec<(usize, String)> = self.before_ring.iter().cloned().collect();
                    for (prev_num, prev_text) in &pending {
                        self.emit_line(*prev_num, prev_text);
                    }
                    self.emit_line(self.line_count, line);
                    self.after_remaining = self.ctx;
                } else if self.after_remaining > 0 {
                    self.emit_line(self.line_count, line);
                    self.after_remaining -= 1;
                }
                if self.ctx > 0 {
                    if self.before_ring.len() == self.ctx {
                        self.before_ring.pop_front();
                    }
                    self.before_ring.push_back((
                        self.line_count,
                        clip_line(line, MAX_SEARCH_LINE_BYTES).to_owned(),
                    ));
                }
            }
        }

        let ctx = context as usize;
        let mut state = WindowSearch {
            needle: if ignore_case {
                pattern.to_lowercase()
            } else {
                pattern.to_owned()
            },
            ignore_case,
            ctx,
            limit: (max_lines as usize).min(MAX_LINES as usize),
            before_ring: VecDeque::with_capacity(ctx),
            out_lines: Vec::new(),
            used_bytes: 0,
            last_emitted_line: 0,
            after_remaining: 0,
            matched: 0,
            line_count: 0,
            output_truncated: false,
        };
        let mut log_truncated = false;
        let mut bytes_searched: u64 = 0;
        let mut carry = String::new();

        let mut current = first;
        loop {
            bytes_searched += current.text.len() as u64;
            let mut slice = current.text.as_str();
            if !carry.is_empty() {
                if let Some(pos) = slice.find('\n') {
                    carry.push_str(&slice[..pos]);
                    state.process_line(&carry);
                    carry.clear();
                    slice = &slice[pos + 1..];
                } else {
                    carry.push_str(slice);
                    slice = "";
                }
            }
            while let Some(pos) = slice.find('\n') {
                state.process_line(&slice[..pos]);
                slice = &slice[pos + 1..];
            }
            if !slice.is_empty() {
                carry.push_str(slice);
            }
            let eof = current.next_offset >= current.size || current.next_offset == current.offset;
            if eof {
                if !carry.is_empty() {
                    state.process_line(&carry);
                    carry.clear();
                }
                break;
            }
            if state.output_truncated {
                break;
            }
            if bytes_searched >= MAX_LOG_COMPLETE_BYTES {
                log_truncated = true;
                break;
            }
            match self.request_log_window(entry, current.next_offset) {
                Some(next) => current = next,
                None => {
                    log_truncated = true;
                    if !carry.is_empty() {
                        state.process_line(&carry);
                        carry.clear();
                    }
                    break;
                }
            }
        }

        json!({
            "name": "output.log",
            "lines": state.out_lines,
            "matched": state.matched,
            "line_count": state.line_count,
            "truncated": state.output_truncated || log_truncated,
            "complete_log": !log_truncated,
            "available": true,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn search(
        &self,
        run_ref: &str,
        name: Option<&str>,
        pattern: Option<&str>,
        ignore_case: bool,
        context: u32,
        max_lines: u32,
        tail: Option<u32>,
    ) -> Result<Answer> {
        if let Some(name) = name.filter(|name| *name != "output.log") {
            return Ok(Answer::Refused(format!(
                "SDScheduler streams only output.log directly; fetch {name} with fetch_remote_artifact instead."
            )));
        }
        let Some(entry) = self.find_run(run_ref)? else {
            return Ok(Answer::Refused(
                "This chat has no remote run with that identity.".to_owned(),
            ));
        };
        if let Some(pattern) = pattern.filter(|_| entry.supports_log_range) {
            let has_fallback_tail = entry
                .job_entry
                .get("log_tail")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty());
            if let Some(first) = self
                .request_log_window(&entry, 0)
                .filter(|window| window.size > 0 || !has_fallback_tail)
            {
                return Ok(Answer::Result(self.search_windowed(
                    &entry,
                    first,
                    pattern,
                    ignore_case,
                    context,
                    max_lines,
                )));
            }
        }
        let reply = sdscheduler_ipc::read_log(
            &self.socket,
            entry.request_id,
            &entry.job_id,
            MAX_LOG_READ_BYTES,
            SERVICE_WAIT,
        )
        .context("read log from SDScheduler")?;
        let text = reply
            .get("text")
            .and_then(Value::as_str)
            .or_else(|| reply.get("log").and_then(Value::as_str))
            .or_else(|| reply.get("content").and_then(Value::as_str))
            .unwrap_or("");
        let available = reply
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let unavailable_reason = reply
            .get("unavailable_reason")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let all_lines: Vec<&str> = text.lines().collect();
        let line_count = all_lines.len();
        let mut selected: BTreeSet<usize> = BTreeSet::new();
        let mut matched: usize = 0;
        if let Some(tail_count) = tail {
            let take = (tail_count as usize).min(line_count);
            for index in (line_count - take)..line_count {
                selected.insert(index);
            }
        } else if let Some(pattern) = pattern {
            let needle = if ignore_case {
                pattern.to_lowercase()
            } else {
                pattern.to_owned()
            };
            let ctx = context as usize;
            for (index, line) in all_lines.iter().enumerate() {
                let hit = if ignore_case {
                    line.to_lowercase().contains(&needle)
                } else {
                    line.contains(&needle)
                };
                if hit {
                    matched += 1;
                    let start = index.saturating_sub(ctx);
                    let end = (index + ctx + 1).min(line_count);
                    for ctx_index in start..end {
                        selected.insert(ctx_index);
                    }
                }
            }
        }
        let limit = (max_lines as usize).min(MAX_LINES as usize);
        let mut out_lines = Vec::new();
        let mut used_bytes = 0usize;
        let source_truncated = reply
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut truncated = source_truncated;
        for index in selected {
            if out_lines.len() >= limit {
                truncated = true;
                break;
            }
            let snippet = clip_line(all_lines[index], MAX_SEARCH_LINE_BYTES);
            if used_bytes + snippet.len() > MAX_SEARCH_TEXT_BYTES && !out_lines.is_empty() {
                truncated = true;
                break;
            }
            used_bytes += snippet.len();
            out_lines.push(json!([index + 1, snippet]));
        }
        let mut payload = json!({
            "name": "output.log",
            "lines": out_lines,
            "matched": matched,
            "line_count": line_count,
            "truncated": truncated,
            "complete_log": !source_truncated,
            "available": available,
        });
        if let Some(reason) = unavailable_reason {
            payload["unavailable_reason"] = json!(reason);
        }
        Ok(Answer::Result(payload))
    }

    fn fetch(&self, run_ref: &str, name: &str) -> Result<Answer> {
        let Some(entry) = self.find_run(run_ref)? else {
            return Ok(Answer::Refused(
                "This chat has no remote run with that identity.".to_owned(),
            ));
        };
        let state = entry
            .job_entry
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("");
        let finished = matches!(state, "passed" | "failed" | "cancelled");
        let (parent, file_name) = match name.rsplit_once('/') {
            Some((parent, file_name)) => (Some(parent), file_name),
            None => (None, name),
        };
        let run_dir_rel = Path::new(FETCH_DIRECTORY).join(run_ref);
        // The run folder and `output.log` are made through held folders: the
        // chat's sandboxes write the chat's directory and worktree, so a name
        // there is looked up without following a link it may have become.
        let anchor = crate::HeldDirectory::open(&self.directory, FETCH_LABEL)?;
        let root = match self
            .worktree
            .file_name()
            .filter(|_| self.worktree != self.directory)
        {
            Some(worktree) => match anchor.entry(worktree)? {
                Some(_) => anchor.child(worktree, crate::Create::Never)?,
                None => anchor,
            },
            None => anchor,
        };
        let run = root.child(&run_dir_rel, crate::Create::IfMissing)?;
        let run_dir = run.path().to_path_buf();
        if name == "output.log" {
            let path = run_dir.join(file_name);
            match run.entry(file_name)? {
                Some(crate::EntryKind::File) => {
                    let size = run
                        .open_regular_shared(file_name, u64::MAX)?
                        .map(|file| file.metadata().map(|metadata| metadata.len()))
                        .transpose()?
                        .unwrap_or(0);
                    // Never freeze a 0-byte or still-growing `output.log` behind `already_fetched`.
                    if finished && size > 0 {
                        return Ok(Answer::Result(json!({
                            "path": path,
                            "size_bytes": size,
                            "already_fetched": true,
                        })));
                    }
                }
                Some(_) => bail!(
                    "{} is in the way of the fetched file; remove it and fetch again",
                    path.display()
                ),
                None => {}
            }
            if entry.supports_log_range {
                let has_fallback_tail = entry
                    .job_entry
                    .get("log_tail")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty());
                if let Some(first) = self
                    .request_log_window(&entry, 0)
                    .filter(|window| window.size > 0 || !has_fallback_tail)
                {
                    let mut reader =
                        WindowLogReader::new(self, &entry, first, MAX_LOG_COMPLETE_BYTES);
                    run.replace_from(file_name, &mut reader, MAX_LOG_COMPLETE_BYTES)?;
                    let truncated = reader.capped || reader.stopped_reason.is_some();
                    let mut payload = json!({
                        "path": path,
                        "size_bytes": reader.yielded,
                        "complete": !truncated,
                        "truncated": truncated,
                    });
                    if reader.capped {
                        payload["total_bytes"] = json!(reader.total_size);
                    }
                    if let Some(reason) = reader.stopped_reason {
                        payload["truncated_reason"] = json!(reason);
                    }
                    return Ok(Answer::Result(payload));
                }
            }
            let reply = sdscheduler_ipc::read_log(
                &self.socket,
                entry.request_id,
                &entry.job_id,
                MAX_LOG_READ_BYTES,
                SERVICE_WAIT,
            )
            .context("read output.log from SDScheduler")?;
            let text = reply
                .get("text")
                .and_then(Value::as_str)
                .or_else(|| reply.get("log").and_then(Value::as_str))
                .or_else(|| reply.get("content").and_then(Value::as_str))
                .unwrap_or("");
            if reply.get("available") == Some(&Value::Bool(false)) && text.is_empty() {
                let reason = reply
                    .get("unavailable_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("job log is unavailable");
                return Ok(Answer::Refused(format!(
                    "output.log for {} could not be read: {reason}",
                    entry.run_id
                )));
            }
            run.replace(file_name, text.as_bytes())?;
            let truncated = reply
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut payload = json!({
                "path": path,
                "size_bytes": text.len() as u64,
                "complete": !truncated,
            });
            if truncated {
                payload["truncated"] = json!(true);
            }
            return Ok(Answer::Result(payload));
        }
        // The chat's agent can write the run folder, so a link may stand at
        // the bundle or at a folder of the name: both are looked at only
        // through held folders, never by a path that follows a link.
        let bundle_path = run_dir.join(FETCH_BUNDLE);
        let held_bundle = |run: &crate::HeldDirectory| -> Result<Option<crate::HeldDirectory>> {
            match run.entry(FETCH_BUNDLE)? {
                None => Ok(None),
                Some(crate::EntryKind::Directory) => {
                    Ok(Some(run.child(FETCH_BUNDLE, crate::Create::Never)?))
                }
                Some(_) => Err(crate::in_the_way(&bundle_path)),
            }
        };
        let mut bundle = held_bundle(&run)?;
        let empty = match &bundle {
            Some(held) => held.entries()?.next().is_none(),
            None => true,
        };
        let runner = entry
            .job_entry
            .get("runner")
            .and_then(Value::as_str)
            .filter(|runner| !runner.is_empty())
            .unwrap_or("local");
        // SDScheduler fetches the run's kept files once, into an absent or
        // empty bundle; the answer names its copy, and the chat makes none.
        if empty {
            let reply = sdscheduler_ipc::fetch_artifacts(
                &self.socket,
                entry.request_id,
                &entry.job_id,
                &bundle_path,
                FETCH_MAX_BYTES,
                SERVICE_WAIT,
            )
            .context("fetch artifacts from SDScheduler")?;
            let count = |key: &str| reply.get(key).and_then(Value::as_u64).unwrap_or(0);
            // An empty bundle alone does not say this: a run whose every kept
            // file is over the bound leaves one too.
            if count("files") == 0 && count("omitted_files") == 0 {
                return Ok(Answer::Refused(format!(
                    "The kept files of {} were already pruned on {runner}; nothing is left to fetch.",
                    entry.run_id
                )));
            }
            bundle = held_bundle(&run)?;
        }
        let not_fetched = || {
            Answer::Refused(format!(
                "{name} is not among the files fetched for {}: either the run kept no file of that name, or it lies beyond the 1 GiB of a run's kept files that SDScheduler brings back, the smallest first. It is out of this chat's reach; it stays in SDScheduler's kept folder on {runner} until pruned.",
                entry.run_id
            ))
        };
        let Some(mut folder) = bundle else {
            return Ok(not_fetched());
        };
        let mut folder_path = bundle_path.clone();
        for part in parent.into_iter().flat_map(|parent| parent.split('/')) {
            folder_path.push(part);
            folder = match folder.entry(part)? {
                None => return Ok(not_fetched()),
                Some(crate::EntryKind::Directory) => folder.child(part, crate::Create::Never)?,
                Some(_) => return Err(crate::in_the_way(&folder_path)),
            };
        }
        let path = folder_path.join(file_name);
        let Some(size) = regular_file_size(&folder, file_name, &path)? else {
            return Ok(not_fetched());
        };
        Ok(Answer::Result(json!({
            "path": path,
            "size_bytes": size,
        })))
    }

    fn inspect(&self, run_ref: &str) -> Result<Answer> {
        let Some(entry) = self.find_run(run_ref)? else {
            return Ok(Answer::Refused(
                "This chat has no remote run with that identity.".to_owned(),
            ));
        };
        let why_waiting =
            sdscheduler_ipc::why_waiting(&self.socket, &entry.job_id, SERVICE_WAIT).ok();
        let runner = entry
            .live
            .as_ref()
            .map(|live| live.runner.as_str())
            .or_else(|| entry.job_entry.get("runner").and_then(Value::as_str))
            .unwrap_or("local");
        Ok(Answer::Result(json!({
            "run": entry.run_id,
            "request": entry.request_id,
            "job": entry.job_id,
            "server": runner,
            "state": entry.job_entry.get("state").and_then(Value::as_str).unwrap_or("unknown"),
            "seconds": entry.live.as_ref().map(|live| live.seconds),
            "remaining": entry.live.as_ref().and_then(|live| live.remaining),
            "cpu": entry.live.as_ref().and_then(|live| live.cpu),
            "ram": entry.live.as_ref().and_then(|live| live.ram),
            "swap": entry.live.as_ref().and_then(|live| live.swap),
            "log_bytes": entry.job_entry.get("log_bytes").cloned().unwrap_or(Value::Null),
            "log_mtime": entry.job_entry.get("log_mtime").cloned().unwrap_or(Value::Null),
            "progress_kinds": entry.job_entry.get("progress_kinds").cloned().unwrap_or(Value::Null),
            "progress_unfinished": entry.job_entry.get("progress_unfinished").cloned().unwrap_or(Value::Null),
            "why_waiting": why_waiting.map(|entries| {
                entries
                    .into_iter()
                    .map(|e| json!({"request": e.request, "code": e.code, "reason": e.reason}))
                    .collect::<Vec<_>>()
            }),
        })))
    }
}

fn summary(request: &Request, data: &Value) -> String {
    match request {
        Request::List { run: None } => {
            let count = data
                .get("runs")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            if count == 0 {
                "This chat has no active runs on SDScheduler.".to_owned()
            } else {
                format!("This chat's {count} most recent runs on SDScheduler, newest first.")
            }
        }
        Request::List { run: Some(_) } => {
            let count = data
                .get("artifacts")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            format!("The run lists {count} artifacts.")
        }
        Request::Fetch { .. } => {
            let path = data.get("path").and_then(Value::as_str).unwrap_or_default();
            if data.get("already_fetched") == Some(&Value::Bool(true)) {
                format!("Already fetched to {path}; delete it to fetch it again.")
            } else if data.get("truncated") == Some(&Value::Bool(true)) {
                format!("Fetched a truncated log to {path} (only part of the log was kept or available).")
            } else {
                format!("Fetched to {path}.")
            }
        }
        Request::Search { pattern, .. } => {
            if data.get("available") == Some(&Value::Bool(false)) {
                let reason = data
                    .get("unavailable_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("job log is unavailable");
                return format!("Log unavailable: {reason}.");
            }
            let lines = data
                .get("lines")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let truncated = data.get("truncated") == Some(&Value::Bool(true));
            let complete_log = data
                .get("complete_log")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let more = if pattern.is_some() && !complete_log {
                " Only part of the log was searched."
            } else if truncated {
                " Some lines were left out."
            } else {
                ""
            };
            match (pattern, data.get("matched").and_then(Value::as_u64)) {
                (Some(_), Some(matched)) => {
                    format!("{matched} matching lines; {lines} lines returned.{more}")
                }
                _ => format!("The last {lines} lines.{more}"),
            }
        }
        Request::Inspect { .. } => {
            let job = data.get("job").and_then(Value::as_str).unwrap_or("job");
            let server = data
                .get("server")
                .and_then(Value::as_str)
                .unwrap_or("its runner");
            let state = data
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let cpu = data
                .get("cpu")
                .and_then(Value::as_f64)
                .map(|c| format!(", cpu {c:.1}"))
                .unwrap_or_default();
            let log_bytes = data
                .get("log_bytes")
                .and_then(Value::as_u64)
                .map(|b| format!(", log {b} bytes"))
                .unwrap_or_default();
            format!("{job} on {server} is {state}{cpu}{log_bytes}.")
        }
        Request::RaiseAllowance { .. } => {
            let allowance = data
                .pointer("/allowance/allowance_bytes")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            format!("SDScheduler manages transfer bounds natively (noted {allowance} bytes).")
        }
    }
}

#[cfg(test)]
mod tests;

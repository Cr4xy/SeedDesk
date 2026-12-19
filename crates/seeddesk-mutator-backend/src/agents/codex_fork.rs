//! The version-sensitive native Codex rollout adapter for terminal handoffs.
//! Never import a profile, database or history beyond a recorded lineage prefix.

use super::{
    model::{AgentModel, Backend},
    provider_state::{private_provider_state, read_regular},
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

pub const MAX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_FILES: usize = 100_000;
const MAX_ANCESTORS: usize = 128;
const MANIFEST: &str = "terminal-fork.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prefix {
    pub length: usize,
    digest: String,
    #[serde(default)]
    ancestors: Vec<String>,
}

impl Prefix {
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            length: bytes.len(),
            digest: seeddesk_core::digest::hex(Sha256::digest(bytes)),
            ancestors: Vec::new(),
        }
    }
    pub fn verify_snapshot(&self, snapshot: &Snapshot) -> Result<()> {
        ensure!(
            self.ancestors == ancestor_digests(snapshot),
            "a Codex ancestor changed during the handoff"
        );
        Ok(())
    }

    pub fn verify(&self, bytes: &[u8]) -> Result<()> {
        let prefix = bytes
            .get(..self.length)
            .context("the Codex handoff prefix disappeared")?;
        ensure!(
            Self::of(prefix).digest == self.digest,
            "the Codex conversation changed before the handoff boundary"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fork {
    pub thread: String,
    pub path: PathBuf,
    pub effort: String,
    pub service_tier: Option<String>,
    /// Ordinary models allow either automatic or explicit standard access.
    /// Restricted programs are always determined by the selected model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub explicit_standard: bool,
}

#[derive(Debug)]
pub struct Snapshot {
    pub fork: Fork,
    pub files: Vec<(PathBuf, Vec<u8>)>,
    pub goal: Option<NativeGoal>,
}

/// Codex 0.165.0 does not rebuild its goal table from rollout events; restore via API with unspent
/// budget instead of copying the host DB.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeGoal {
    thread_id: String,
    pub objective: String,
    pub status: String,
    pub token_budget: Option<i64>,
    tokens_used: i64,
    time_used_seconds: i64,
    created_at: i64,
    updated_at: i64,
}

impl NativeGoal {
    fn charge(&mut self, payload: &Value, owner: &Value) -> Result<()> {
        ensure!(
            payload["thread_id"] == *owner,
            "invalid token usage thread_id"
        );
        let tokens = |field: &str| {
            payload["usage"][field]
                .as_i64()
                .filter(|n| *n >= 0)
                .with_context(|| format!("invalid usage.{field} for an active goal"))
        };
        let input = tokens("input_tokens")?;
        let cached = tokens("cached_input_tokens")?;
        let output = tokens("output_tokens")?;
        ensure!(input >= cached, "invalid usage.cached_input_tokens");
        self.tokens_used = self
            .tokens_used
            .checked_add(input - cached)
            .and_then(|n| n.checked_add(output))
            .context("Codex goal token count overflow")?;
        Ok(())
    }

    pub fn restore_params(&self, thread: &str) -> Value {
        let remaining = self
            .token_budget
            .map(|budget| budget.saturating_sub(self.tokens_used).max(0));
        let status = &self.status;
        serde_json::json!({"threadId":thread,"objective":self.objective,"status":status,"tokenBudget":remaining,"origin":"automatic"})
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    fork: Fork,
    goal: Option<NativeGoal>,
}

fn recorded_goal(files: &[(PathBuf, Vec<u8>)]) -> Result<Option<NativeGoal>> {
    let mut goal: Option<NativeGoal> = None;
    for (_, bytes) in files.iter().rev() {
        let mut native_records = records(bytes);
        let meta = native_records
            .next()
            .context("missing Codex goal source metadata")??;
        let owner = &meta["payload"]["id"];
        for (index, record) in native_records.enumerate() {
            let record = record?;
            // Goal snapshots are sparse; token_usage_record adds interim usage until the next goal
            // event replaces it.
            if record["type"] == "token_usage_record" {
                if let Some(active) = goal
                    .as_mut()
                    .filter(|g| g.status == "active" && g.token_budget.is_some())
                {
                    active
                        .charge(&record["payload"], owner)
                        .with_context(|| location(&meta, &record, index + 2))?;
                }
            }
            if record["type"] != "event_msg"
                || !record["payload"]["type"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("thread_goal_"))
            {
                continue;
            }
            let update = || -> Result<Option<NativeGoal>> {
                ensure!(
                    record["payload"]["threadId"] == *owner,
                    "invalid goal threadId"
                );
                match record["payload"]["type"].as_str() {
                    Some("thread_goal_updated") => {
                        let updated: NativeGoal = serde_json::from_value(
                            record["payload"]["goal"].clone(),
                        )
                        .map_err(|_| anyhow::anyhow!("unsupported Codex native goal fields"))?;
                        validate_thread(&updated.thread_id)?;
                        ensure!(
                            owner == &updated.thread_id,
                            "Codex goal event names a different conversation"
                        );
                        ensure!(
                            updated.objective.len() <= 64 * 1024
                                && serde_json::to_vec(&updated)?.len() <= 100 * 1024
                                && !updated.objective.trim().is_empty()
                                && updated.tokens_used >= 0
                                && updated.time_used_seconds >= 0
                                && updated.token_budget.is_none_or(|budget| budget >= 0)
                                && matches!(
                                    updated.status.as_str(),
                                    "active"
                                        | "paused"
                                        | "blocked"
                                        | "usageLimited"
                                        | "budgetLimited"
                                        | "complete"
                                ),
                            "invalid Codex native goal"
                        );
                        Ok(Some(updated))
                    }
                    Some("thread_goal_cleared") => Ok(None),
                    _ => bail!("unsupported Codex native goal event"),
                }
            };
            goal = update().with_context(|| location(&meta, &record, index + 2))?;
        }
    }
    Ok(goal)
}

#[derive(Debug, Deserialize)]
struct HistoryBase {
    thread_id: String,
    end_byte_offset: u64,
    end_ordinal_exclusive: u64,
}

struct History {
    base: Option<HistoryBase>,
    records: u64,
}

pub fn validate_thread(thread: &str) -> Result<()> {
    ensure!(
        uuid::Uuid::parse_str(thread).is_ok_and(|id| id.to_string() == thread),
        "Codex did not name a valid native conversation UUID"
    );
    Ok(())
}

pub fn relative_path(path: &Path) -> Result<()> {
    ensure!(
        path.components()
            .all(|part| matches!(part, Component::Normal(_)))
            && matches!(path.components().next(), Some(Component::Normal(name)) if name == "sessions" || name == "archived_sessions")
            && path
                .extension()
                .is_some_and(|extension| extension == "jsonl"),
        "invalid Codex conversation path"
    );
    Ok(())
}

/// Pin each owned directory before descending. A replaced directory or symlink
/// cannot turn a source filename into a read of some other part of the profile.
fn parent(profile: &Path, relative: &Path) -> Result<fs::File> {
    relative_path(relative)?;
    let mut directory = crate::open_owned_real_directory(profile, "Codex profile")?;
    for part in relative
        .parent()
        .context("Codex history has no parent")?
        .components()
    {
        directory = crate::open_owned_real_directory(
            &crate::pinned_directory_path(&directory).join(part),
            "Codex history directory",
        )?;
    }
    Ok(directory)
}

pub fn open_rollout(profile: &Path, relative: &Path) -> Result<fs::File> {
    let directory = parent(profile, relative)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(
            crate::pinned_directory_path(&directory)
                .join(relative.file_name().context("history has no filename")?),
        )?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() } && metadata.nlink() == 1,
        "unsafe Codex conversation file"
    );
    Ok(file)
}

fn read_prefix(
    profile: &Path,
    relative: &Path,
    end: Option<u64>,
    remaining: u64,
) -> Result<Vec<u8>> {
    let file = open_rollout(profile, relative)?;
    let size = file.metadata()?.len();
    let length = end.unwrap_or(size);
    ensure!(
        length <= size && length <= remaining,
        "Codex history prefix is missing or exceeds the fork's size limit"
    );
    let mut bytes = Vec::new();
    file.take(length).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == length,
        "Codex history changed while copying its prefix"
    );
    if end.is_none() {
        bytes.truncate(
            bytes
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(0, |at| at + 1),
        );
    }
    ensure!(
        !bytes.is_empty() && bytes.last() == Some(&b'\n'),
        "Codex history prefix ends inside a record"
    );
    Ok(bytes)
}

/// Index filenames, not contents, and refuse duplicate identities. Only files
/// on the selected lineage will be opened. No global state database is read.
pub fn index(profile: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let root = crate::open_owned_real_directory(profile, "Codex profile")?;
    let mut pending = Vec::new();
    for name in ["sessions", "archived_sessions"] {
        let path = crate::pinned_directory_path(&root).join(name);
        if path.try_exists()? {
            pending.push((
                PathBuf::from(name),
                crate::open_owned_real_directory(&path, "Codex sessions")?,
                0,
            ));
        }
    }
    let mut found = BTreeMap::new();
    let mut visited = 0;
    while let Some((relative, directory, depth)) = pending.pop() {
        for entry in fs::read_dir(crate::pinned_directory_path(&directory))? {
            visited += 1;
            ensure!(
                visited <= MAX_FILES,
                "Codex conversation discovery exceeded its file limit"
            );
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                ensure!(depth < 4, "unsupported Codex history directory depth");
                pending.push((
                    relative.join(entry.file_name()),
                    crate::open_owned_real_directory(&entry.path(), "Codex history directory")?,
                    depth + 1,
                ));
            } else if let Some(name) = entry.file_name().to_str() {
                if let Some(stem) = name.strip_suffix(".jsonl") {
                    if let Some(id) = stem.len().checked_sub(36).and_then(|at| stem.get(at..)) {
                        if validate_thread(id).is_ok() {
                            ensure!(kind.is_file(), "Codex conversation is not a regular file");
                            ensure!(
                                found.insert(id.to_owned(), relative.join(name)).is_none(),
                                "ambiguous Codex conversation identity {id}"
                            );
                        }
                    }
                }
            }
        }
    }
    Ok(found)
}

// Never interpolate payload text, paths, arguments or serde values into a diagnostic.
fn tag(value: &Value) -> &str {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 80
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.+-".contains(&c))
        })
        .unwrap_or("unknown")
}

fn location(meta: &Value, record: &Value, line: usize) -> String {
    format!(
        "Codex {} history line {line} ({}). Check for Mutator and Codex updates before retrying",
        tag(&meta["payload"]["cli_version"]),
        tag(&record["type"])
    )
}

fn records(bytes: &[u8]) -> impl Iterator<Item = Result<Value>> + '_ {
    bytes
        .split_inclusive(|byte| *byte == b'\n')
        .enumerate()
        .map(|(i, line)| {
            ensure!(
                line.last() == Some(&b'\n'),
                "incomplete Codex history record at line {}",
                i + 1
            );
            serde_json::from_slice(line)
                .map_err(|_| anyhow::anyhow!("malformed Codex history record at line {}", i + 1))
        })
}

// Native JSONL is an opaque byte transport. Only metadata families can grow
// without a new interpretation of history. An arbitrary new operation cannot
// prove it is self-contained just by omitting a known pointer field.
fn standalone_metadata(kind: &str) -> bool {
    let family = kind
        .strip_suffix("_record")
        .unwrap_or(kind)
        .split('_')
        .next_back()
        .unwrap_or_default();
    matches!(
        family,
        "metadata"
            | "metrics"
            | "telemetry"
            | "statistics"
            | "stats"
            | "usage"
            | "diagnostics"
            | "annotation"
    ) && !kind.split('_').any(|part| {
        matches!(
            part,
            "pointer"
                | "ref"
                | "reference"
                | "redirect"
                | "link"
                | "external"
                | "attachment"
                | "goal"
                | "lineage"
                | "boundary"
                | "base"
                | "patch"
                | "reset"
                | "truncate"
                | "replace"
                | "delta"
        )
    })
}

fn validate_record(record: &Value, header: bool, thread: &str) -> Result<()> {
    let kind = record["type"].as_str().context("missing record type")?;
    ensure!(
        record["payload"].is_object(),
        "missing or invalid record payload"
    );
    let extension = match kind {
        "session_meta" => {
            ensure!(header, "unexpected second session_meta");
            false
        }
        "response_item"
        | "turn_context"
        | "event_msg"
        | "compacted"
        | "world_state"
        | "dynamic_tools_updated"
        | "inter_agent_communication"
        | "inter_agent_communication_metadata"
        | "token_usage_record"
        | "retained_context"
        | "security_risk_score"
        | "realtime_item" => false,
        other => {
            ensure!(
                standalone_metadata(other),
                "unsupported Codex history operation or reference"
            );
            true
        }
    };
    validate_embedded_content(record, extension.then_some(thread), header)
}

fn history_base(meta: &Value, thread: &str) -> Result<Option<HistoryBase>> {
    ensure!(
        meta["type"] == "session_meta" && meta["payload"]["id"] == thread,
        "Codex history does not match its source identity"
    );
    validate_record(meta, true, thread)?;
    let payload = &meta["payload"];
    ensure!(
        payload["history_mode"].is_null() || payload["history_mode"].is_string(),
        "malformed Codex history mode"
    );
    ensure!(
        payload["model_provider"].is_null() || payload["model_provider"] == "openai",
        "this Codex conversation uses an unsupported model provider"
    );
    match payload["history_mode"].as_str() {
        None | Some("legacy") => {
            ensure!(
                payload["history_base"].is_null(),
                "unsupported legacy Codex history lineage"
            );
            Ok(None)
        }
        Some("paginated") if payload["history_base"].is_null() => {
            ensure!(
                payload["forked_from_ordinal_exclusive"].is_null(),
                "missing history_base for fork boundary"
            );
            Ok(None)
        }
        Some("paginated") => paginated_base(payload,thread).map(Some),
        Some(_) => bail!(
            "unsupported Codex native history mode. Update Mutator before forking this conversation."
        ),
    }
}

fn paginated_base(payload: &Value, thread: &str) -> Result<HistoryBase> {
    // A new label is harmless, but an additional boundary or source
    // selector changes which bytes would be inherited.
    let fields = payload["history_base"]
        .as_object()
        .context("invalid history_base")?;
    for (name, value) in fields {
        if matches!(
            name.as_str(),
            "thread_id" | "end_byte_offset" | "end_ordinal_exclusive"
        ) || value.is_null()
        {
            continue;
        }
        let field = name.to_ascii_lowercase();
        let selectors = [
            "offset", "ordinal", "start", "end_", "source", "parent", "thread", "range", "segment",
            "chunk", "url", "path", "uri", "ancestor",
        ];
        ensure!(
            !selectors.iter().any(|part| field.contains(part)),
            "unsupported history_base selector or boundary"
        );
        validate_embedded_content(value, Some(thread), false)?;
    }
    let base: HistoryBase = serde_json::from_value(payload["history_base"].clone())
        .map_err(|_| anyhow::anyhow!("invalid history_base fields"))?;
    validate_thread(&base.thread_id)?;
    ensure!(
        base.end_byte_offset > 0 && base.end_ordinal_exclusive > 0,
        "empty Codex ancestor prefix"
    );
    let parent = &payload["forked_from_id"];
    let boundary = &payload["forked_from_ordinal_exclusive"];
    ensure!(
        (parent.is_null() || *parent == base.thread_id)
            && (boundary.is_null() || *boundary == base.end_ordinal_exclusive),
        "history_base disagrees with fork origin"
    );
    Ok(base)
}

fn history(bytes: &[u8], thread: &str) -> Result<History> {
    let mut records = records(bytes);
    let meta = records.next().context("empty Codex history")??;
    let base = history_base(&meta, thread).with_context(|| location(&meta, &meta, 1))?;
    let start = base.as_ref().map_or(0, |base| base.end_ordinal_exclusive);
    let paginated = meta["payload"]["history_mode"] == "paginated";
    ensure!(
        !paginated || meta["ordinal"].as_u64() == Some(start),
        "{}: invalid starting ordinal",
        location(&meta, &meta, 1)
    );
    let mut count = 1;
    for record in records {
        let record = record
            .with_context(|| format!("Codex {} history", tag(&meta["payload"]["cli_version"])))?;
        validate_record(&record, false, thread)
            .with_context(|| location(&meta, &record, count as usize + 1))?;
        if record["type"] == "token_usage_record" {
            ensure!(
                record["payload"]
                    .get("thread_id")
                    .is_none_or(|id| id == thread),
                "{}: wrong token usage thread_id",
                location(&meta, &record, count as usize + 1)
            );
        }
        if paginated {
            let expected = start.checked_add(count).context("Codex ordinal overflow")?;
            ensure!(
                record["ordinal"].as_u64() == Some(expected),
                "{}: noncontiguous ordinal",
                location(&meta, &record, count as usize + 1)
            );
        }
        count += 1;
    }
    Ok(History {
        base,
        records: count,
    })
}

/// Inline attachments are portable. Account-owned file IDs and local URLs
/// need a separate transfer contract; accepting them would silently drop input
/// after an account change or removal of the terminal profile.
fn validate_embedded_content(value: &Value, extension: Option<&str>, header: bool) -> Result<()> {
    match value {
        Value::Object(object) => {
            if matches!(
                object.get("type").and_then(Value::as_str),
                Some("input_image" | "input_audio" | "input_file")
            ) {
                ensure!(["file_id", "file_path"].iter().all(|key| object.get(*key).is_none_or(Value::is_null)), "this Codex history has an attachment that is not self-contained; it cannot yet be forked into Mutator");
                for key in ["image_url", "audio_url", "file_url"] {
                    if let Some(value) = object.get(key).filter(|value| !value.is_null()) {
                        let url = value.as_str().context("unsupported Codex attachment URL")?;
                        ensure!(url.starts_with("data:") || url.starts_with("https://"), "this Codex history has a local attachment that cannot yet be forked into Mutator");
                    }
                }
            }
            for (key, child) in object {
                let field = key.to_ascii_lowercase();
                if !child.is_null() {
                    if let Some(owner) =
                        extension.filter(|_| matches!(key.as_str(), "thread_id" | "threadId"))
                    {
                        ensure!(
                            child == owner,
                            "metadata thread_id does not match its source"
                        );
                        continue;
                    }
                    let reference = matches!(
                        field.as_str(),
                        "historypointer"
                            | "historyref"
                            | "historybase"
                            | "historypath"
                            | "fileid"
                            | "filepath"
                            | "attachmentid"
                            | "externalid"
                            | "history_pointer"
                            | "history_ref"
                            | "history_url"
                            | "history_path"
                            | "history_chunk"
                            | "rollout_path"
                            | "ancestor_id"
                            | "attachment_id"
                            | "file_id"
                            | "file_path"
                            | "external_id"
                    ) || (!header && field == "history_base")
                        || field.ends_with("_pointer")
                        || field.ends_with("_reference")
                        || field.ends_with("_ref")
                        || key.ends_with("Pointer")
                        || key.ends_with("Reference")
                        || key.ends_with("Ref")
                        || (field == "type"
                            && child
                                .as_str()
                                .is_some_and(|kind| kind.ends_with("_history_pointer")))
                        || (extension.is_some()
                            && (field.split('_').any(|part| {
                                matches!(
                                    part,
                                    "path"
                                        | "uri"
                                        | "url"
                                        | "ref"
                                        | "pointer"
                                        | "reference"
                                        | "link"
                                        | "offset"
                                        | "attachment"
                                        | "file"
                                        | "ancestor"
                                        | "external"
                                        | "history"
                                        | "goal"
                                )
                            }) || field.ends_with("_id")
                                || key.ends_with("Id")
                                || key.ends_with("Path")
                                || key.ends_with("Url")));
                    ensure!(
                        !reference,
                        "unsupported external reference or history boundary"
                    );
                }
                // A history_base is only meaningful in the session header.
                validate_embedded_content(child, extension, header && key == "payload")?;
            }
        }
        Value::Array(items) => {
            for item in items {
                validate_embedded_content(item, extension, header)?;
            }
        }
        Value::String(text) if extension.is_some() => {
            ensure!(
                !text.starts_with('/') && !text.starts_with("../") && !text.contains("://"),
                "unsupported reference in Codex metadata"
            );
        }
        _ => {}
    }
    Ok(())
}

pub(crate) struct TurnSettings {
    effort: String,
    service_tier: Option<String>,
    explicit_standard: bool,
}

pub(crate) fn model(bytes: &[u8]) -> Result<(AgentModel, TurnSettings)> {
    let mut context = None;
    let mut meta = Value::Null;
    let mut settings = None;
    for (index, record) in records(bytes).enumerate() {
        let record = record
            .with_context(|| format!("Codex {} history", tag(&meta["payload"]["cli_version"])))?;
        if index == 0 && record["type"] == "session_meta" {
            meta = record;
        } else if record["type"] == "turn_context" {
            context = Some((record, index + 1));
        } else if record["type"] == "event_msg"
            && record["payload"]["type"] == "thread_settings_applied"
        {
            let payload = &record["payload"];
            ensure!(
                payload["thread_id"] == meta["payload"]["id"]
                    && payload["thread_settings"].is_object(),
                "{}: invalid thread_settings or thread_id",
                location(&meta, &record, index + 1)
            );
            settings = Some((record, index + 1));
        }
    }
    let (record,line) = context.context("Codex has not recorded the current turn's model; ephemeral or unavailable histories cannot be forked")?;
    let context = &record["payload"];
    let parse = || -> Result<(AgentModel, TurnSettings)> {
        let name = context["model"]
            .as_str()
            .context("Codex turn context has no model")?;
        let effort = context["effort"]
            .as_str()
            .context("Codex turn context has no reasoning effort")?;
        // ReasoningEffort is an open string in the app-server schema. An
        // exact echo is still required before the first turn.
        ensure!(
            !effort.trim().is_empty() && effort.len() <= 128 && !effort.contains(char::is_control),
            "invalid Codex reasoning effort"
        );
        let access = context["cyber_access_program"].as_str();
        ensure!(
            context["cyber_access_program"].is_null() || access.is_some(),
            "malformed Codex access program"
        );
        // Catalog lookup treats "standard" like None, but Codex distinguishes them on turn/start.
        let explicit_standard = access == Some("standard");
        let required_program = if explicit_standard { None } else { access };
        let candidates: Vec<_> = AgentModel::ALL
            .into_iter()
            .filter(|candidate| {
                candidate.backend() == Some(Backend::Codex)
                    && candidate.id() == name
                    && candidate.codex_access_program() == required_program
                    && candidate
                        .codex_reasoning_effort()
                        .is_none_or(|pinned| pinned == effort)
            })
            .collect();
        ensure!(candidates.len() == 1, "No unique Mutator model matches the recorded model, reasoning effort and access program. Enable the exact model or update Mutator before retrying.");
        // New rollouts put service_tier on the applied settings event.
        let applied = settings
            .as_ref()
            .map(|(settings, _)| &settings["payload"]["thread_settings"]);
        let tier_value = context
            .get("service_tier")
            .or_else(|| applied.and_then(|s| s.get("service_tier")))
            .unwrap_or(&Value::Null);
        if let Some((settings, index)) = &settings {
            let applied = &settings["payload"]["thread_settings"];
            for (field, expected) in [
                ("model_provider_id", "openai"),
                ("model", name),
                ("reasoning_effort", effort),
            ] {
                ensure!(
                    applied.get(field).is_none_or(|value| value == expected),
                    "{}: incompatible thread_settings.{field}",
                    location(&meta, settings, *index)
                );
            }
            ensure!(
                applied.get("service_tier").is_none() || applied["service_tier"] == *tier_value,
                "{}: incompatible service_tier",
                location(&meta, settings, *index)
            );
        }
        let tier = tier_value.as_str().map(str::to_owned);
        ensure!(
            tier_value.is_null()
                || tier.as_ref().is_some_and(|tier| !tier.trim().is_empty()
                    && tier.len() <= 128
                    && !tier.contains(char::is_control)),
            "malformed Codex service tier"
        );
        Ok((
            candidates[0],
            TurnSettings {
                effort: effort.to_owned(),
                service_tier: tier,
                explicit_standard,
            },
        ))
    };
    parse().with_context(|| location(&meta, &record, line))
}

fn ancestor_digests(snapshot: &Snapshot) -> Vec<String> {
    snapshot
        .files
        .iter()
        .skip(1)
        .map(|(_, bytes)| Prefix::of(bytes).digest)
        .collect()
}

pub fn discover(profile: &Path, thread: &str) -> Result<(PathBuf, AgentModel, Prefix)> {
    validate_thread(thread)?;
    let files = index(profile)?;
    let path = files.get(thread).context("Codex conversation has no native history in the active CODEX_HOME; ephemeral conversations cannot be forked")?;
    let bytes = read_prefix(profile, path, None, MAX_BYTES)?;
    let mut prefix = Prefix::of(&bytes);
    let snapshot = snapshot_from_index(profile, &files, thread, path, bytes)?;
    prefix.ancestors = ancestor_digests(&snapshot);
    let selected = model(&snapshot.files[0].1)?.0;
    Ok((profile.join(path), selected, prefix))
}

pub fn snapshot(profile: &Path, thread: &str, path: &Path, bytes: Vec<u8>) -> Result<Snapshot> {
    let files = index(profile)?;
    let relative = path
        .strip_prefix(profile)
        .context("Codex source is outside its selected profile")?;
    ensure!(
        files.get(thread).is_some_and(|found| found == relative),
        "Codex source identification changed during the handoff"
    );
    snapshot_from_index(profile, &files, thread, relative, bytes)
}

fn snapshot_from_index(
    profile: &Path,
    index: &BTreeMap<String, PathBuf>,
    thread: &str,
    path: &Path,
    bytes: Vec<u8>,
) -> Result<Snapshot> {
    let (_, settings) = model(&bytes)?;
    let mut result = Snapshot {
        fork: Fork {
            thread: thread.into(),
            path: path.into(),
            effort: settings.effort,
            service_tier: settings.service_tier,
            explicit_standard: settings.explicit_standard,
        },
        files: Vec::new(),
        goal: None,
    };
    let mut seen = BTreeSet::new();
    let mut current = thread.to_owned();
    let mut path = path.to_owned();
    let mut bytes = bytes;
    let mut remaining = MAX_BYTES;
    let mut expected_ordinal = None;
    loop {
        ensure!(
            seen.len() < MAX_ANCESTORS && seen.insert(current.clone()),
            "Codex history lineage is cyclic or too deep"
        );
        ensure!(
            bytes.len() as u64 <= remaining,
            "Codex history exceeds the fork's size limit"
        );
        remaining -= bytes.len() as u64;
        let history = history(&bytes, &current)?;
        let ordinal = history
            .base
            .as_ref()
            .map_or(0, |base| base.end_ordinal_exclusive)
            .checked_add(history.records)
            .context("Codex ordinal overflow")?;
        ensure!(
            expected_ordinal.is_none_or(|end| end == ordinal),
            "Codex ancestor byte and record boundaries disagree"
        );
        result.files.push((path, bytes));
        let Some(base) = history.base else {
            break;
        };
        current = base.thread_id;
        expected_ordinal = Some(base.end_ordinal_exclusive);
        path = index
            .get(&current)
            .context("Codex history lineage is missing an ancestor")?
            .clone();
        bytes = read_prefix(profile, &path, Some(base.end_byte_offset), remaining)?;
    }
    result.goal = recorded_goal(&result.files)?;
    // The goal API rejects zero. Omitting tokenBudget would grant an
    // unlimited budget to a goal with nothing left.
    if let Some(goal) = &result.goal {
        ensure!(
            goal.token_budget.is_none_or(|budget| budget > goal.tokens_used),
            "Codex thread/goal/set requires a positive remaining tokenBudget. Increase or clear the exhausted goal in the terminal before forking."
        );
    }
    Ok(result)
}

pub fn stage(common: &Path, identity: &str, model: AgentModel, snapshot: &Snapshot) -> Result<()> {
    let (_, bytes) = snapshot
        .files
        .first()
        .context("empty Codex fork snapshot")?;
    let (recorded, settings) = self::model(bytes)?;
    ensure!(
        recorded == model
            && settings.effort == snapshot.fork.effort
            && settings.service_tier == snapshot.fork.service_tier
            && settings.explicit_standard == snapshot.fork.explicit_standard,
        "a Codex fork must keep its recorded model"
    );
    let root = private_provider_state(common, identity, model)?;
    ensure!(
        !root.join(MANIFEST).exists(),
        "this Codex fork has already been staged"
    );
    for (path, bytes) in &snapshot.files {
        relative_path(path)?;
        crate::create_or_verify_real_subdirectory(
            &root,
            path.parent().context("native path has no parent")?,
            "private Codex history",
        )?;
        seeddesk_atomic_file::write(root.join(path), bytes)?;
    }
    // Publication marker last, before the roster's separate atomic commit.
    seeddesk_atomic_file::write(
        root.join(MANIFEST),
        serde_json::to_vec(&Manifest {
            fork: snapshot.fork.clone(),
            goal: snapshot.goal.clone(),
        })?,
    )?;
    Ok(())
}

pub fn staged(root: &Path) -> Result<Option<Fork>> {
    staged_manifest(root).map(|manifest| manifest.map(|manifest| manifest.fork))
}

pub fn staged_goal(root: &Path) -> Result<Option<NativeGoal>> {
    staged_manifest(root).map(|manifest| manifest.and_then(|manifest| manifest.goal))
}

fn staged_manifest(root: &Path) -> Result<Option<Manifest>> {
    read_regular(&root.join(MANIFEST), 128 * 1024)?
        .map(|bytes| {
            let manifest: Manifest = serde_json::from_slice(&bytes)?;
            let fork = &manifest.fork;
            validate_thread(&fork.thread)?;
            relative_path(&fork.path)?;
            ensure!(
                root.join(&fork.path).is_file(),
                "the staged Codex fork is missing its native history"
            );
            Ok(manifest)
        })
        .transpose()
}

/// If Codex committed a fork but the host died before receiving its answer,
/// adopt that one direct child. The private profile contains only this lineage;
/// ambiguity is a refusal, never permission to invent another continuation.
pub fn recover_created(root: &Path, fork: &Fork) -> Result<Option<(String, PathBuf)>> {
    let mut recovered = None;
    let mut parents = BTreeMap::new();
    for (id, path) in index(root)? {
        let file = open_rollout(root, &path)?;
        let mut line = Vec::new();
        std::io::BufRead::read_until(
            &mut std::io::BufReader::new(file.take(1024 * 1024)),
            b'\n',
            &mut line,
        )?;
        ensure!(
            line.last() == Some(&b'\n'),
            "incomplete private Codex metadata; refusing to create another fork"
        );
        let meta: Value =
            serde_json::from_slice(&line).context("malformed private Codex metadata")?;
        ensure!(
            meta["type"] == "session_meta" && meta["payload"]["id"] == id,
            "private Codex identity mismatch"
        );
        let payload = &meta["payload"];
        let parent = payload["history_base"]["thread_id"]
            .as_str()
            .map(str::to_owned);
        parents.insert(id.clone(), parent.clone());
        if payload["forked_from_id"] == fork.thread {
            ensure!(
                id != fork.thread && parent.as_deref().is_none_or(|p| p == fork.thread),
                "invalid recovered fork lineage"
            );
            ensure!(
                recovered.is_none(),
                "more than one native continuation was found for this fork; refusing to choose one"
            );
            recovered = Some((id, root.join(path)));
        }
    }
    // Refuse to fork again if an unrecognized rollout file appears; it may be a committed fork in a
    // new format.
    if let Some((id, _)) = &recovered {
        parents.remove(id);
    }
    let mut next = Some(fork.thread.clone());
    while let Some(id) = next {
        next = parents
            .remove(&id)
            .context("missing or cyclic private Codex history")?;
    }
    ensure!(parents.is_empty(),"unidentified private Codex continuation. Check for updates before retrying to avoid creating a second fork.");
    Ok(recovered)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_fixtures {
    use crate::agents::model::{AgentModel, Backend};
    use serde_json::{json, Value};
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    pub const ROOT: &str = "11111111-1111-4111-8111-111111111111";
    pub const CHILD: &str = "22222222-2222-4222-8222-222222222222";
    pub const LEAF: &str = "33333333-3333-4333-8333-333333333333";
    pub const OTHER: &str = "44444444-4444-4444-8444-444444444444";

    pub fn path(id: &str) -> PathBuf {
        PathBuf::from(format!("sessions/2026/10/28/rollout-{id}.jsonl"))
    }
    pub fn record(ordinal: u64, kind: &str, payload: Value) -> Vec<u8> {
        format!(
            "{}\n",
            json!({"ordinal":ordinal,"type":kind,"payload":payload})
        )
        .into_bytes()
    }
    pub fn context(model: AgentModel, effort: &str) -> Value {
        json!({"model":model.id(),"effort":effort,"cyber_access_program":model.codex_access_program(),"service_tier":"priority"})
    }
    pub fn goal(id: &str) -> Value {
        json!({"threadId":id,"objective":"Finish the inherited task","status":"active","tokenBudget":1000,"tokensUsed":400,"timeUsedSeconds":30,"createdAt":1,"updatedAt":2})
    }
    pub fn history(id: &str, base: Option<(&str, &[u8], u64)>, marker: &str) -> Vec<u8> {
        let start = base.map_or(0, |(_, _, end)| end);
        let base = base.map(|(id, bytes, end)| json!({"thread_id":id,"end_byte_offset":bytes.len(),"end_ordinal_exclusive":end}));
        [record(start,"session_meta",json!({"id":id,"history_mode":"paginated","history_base":base,"model_provider":"openai"})),
     record(start+1,"turn_context",context(AgentModel::first_offered(Backend::Codex),"high")),
     record(start+2,"response_item",json!({"type":"message","role":"user","content":[{"type":"input_text","text":marker}]}))].concat()
    }
    pub fn put(home: &Path, id: &str, bytes: &[u8]) {
        let path = home.join(path(id));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, bytes).unwrap();
    }
    pub fn lineage(home: &Path) -> Vec<u8> {
        let root = history(ROOT, None, "ROOT_INHERITED");
        let child = history(CHILD, Some((ROOT, &root, 3)), "CHILD_INHERITED");
        let leaf = history(LEAF, Some((CHILD, &child, 6)), "LEAF_INHERITED");
        put(
            home,
            ROOT,
            &[
                root,
                record(3, "response_item", json!({"text":"LATER_ROOT"})),
            ]
            .concat(),
        );
        put(
            home,
            CHILD,
            &[
                child,
                record(6, "response_item", json!({"text":"LATER_CHILD"})),
            ]
            .concat(),
        );
        put(home, LEAF, &leaf);
        put(home, OTHER, &history(OTHER, None, "UNRELATED"));
        leaf
    }
}

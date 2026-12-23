//! Coordinator, child, and plan tools route through `question_routing.rs` to the host
//! (`store/coordinator.rs`, `crate::plan::tools`). `ToolRoles` at launch only controls bridge
//! visibility—the host re-enforces role authorization on every call.

use std::collections::BTreeSet;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    ChildGateMode, MAX_CHILD_REPORT_NOTE_BYTES, MAX_CHILD_REPORT_RECORD_BYTES,
    MAX_CHILD_REPORT_SUMMARY_BYTES,
};

pub const SPAWN_CHILDREN_TOOL: &str = "spawn_children";
pub const MESSAGE_CHILDREN_TOOL: &str = "message_children";
pub const SPAWN_CHILD_TOOL: &str = "spawn_child";
pub const FLEET_STATUS_TOOL: &str = "fleet_status";
pub const STOP_CHILD_TOOL: &str = "stop_child";
pub const ARCHIVE_CHILD_TOOL: &str = "archive_child";
pub const SET_CHILD_GATE_MODE_TOOL: &str = "set_child_gate_mode";
pub const SET_CHILD_COORDINATOR_TOOL: &str = "set_child_coordinator";
pub const REPORT_TOOL: &str = "report_to_coordinator";

pub const COORDINATOR_WAIT_TOOL: &str = "park_until_coordinator";

pub const CHILDREN_WAIT_TOOL: &str = "park_until_children";

pub const COORDINATOR_TOOL_NAMES: [&str; 9] = [
    CHILDREN_WAIT_TOOL,
    SPAWN_CHILD_TOOL,
    SPAWN_CHILDREN_TOOL,
    MESSAGE_CHILDREN_TOOL,
    FLEET_STATUS_TOOL,
    STOP_CHILD_TOOL,
    ARCHIVE_CHILD_TOOL,
    SET_CHILD_GATE_MODE_TOOL,
    SET_CHILD_COORDINATOR_TOOL,
];
pub const CHILD_TOOL_NAMES: [&str; 2] = [REPORT_TOOL, COORDINATOR_WAIT_TOOL];

/// How many models one `set_child_coordinator` names at most: more than the
/// catalog offers at once.
const MAX_CHILD_COORDINATOR_MODELS: usize = 64;

/// How long a child's title may be, in characters: a few words a person
/// reads in the chat list, well inside what a stored chat name keeps.
pub const MAX_CHILD_TITLE_CHARACTERS: usize = 60;

/// How the host's introduction to a child's opening begins
/// (`host/runtime/children.rs`). It ends at the first `]` followed by a
/// blank line, where the coordinator's own words start.
pub const CHILD_OPENING_INTRODUCTION: &str = "[The coordinator chat ";

/// The coordinator's own words in a child's `opening`, without the host's
/// bracketed introduction before them; any other text unchanged. A chat is
/// titled by these words while it has no stored name.
pub fn without_child_introduction(opening: &str) -> &str {
    let text = opening.trim_start();
    if !text.starts_with(CHILD_OPENING_INTRODUCTION) {
        return opening;
    }
    match text.find("]\n\n") {
        Some(end) => &text[end + 3..],
        None => opening,
    }
}

/// Controls which tool groups a provider process sees via `Self::to_env`; an unreadable value fails
/// safe by showing neither coordinator nor child tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRoles {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine: Option<QuarantineToolRole>,
    /// The chat is a coordinator now: the person switched it on, or its
    /// parent made it one, and every coordinator above it still is one.
    pub coordinator: bool,
    pub child: bool,
    /// Launch-only flag gating `MAINTAINER_TOOL_NAMES` (`Self::in_maintainer_mode`); not stored on
    /// chat roles, so toggling Maintainer Mode neither restarts an agent nor updates its visible
    /// tool list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maintainer: bool,
}

/// The tools agents have only in Maintainer Mode. The host also refuses a call
/// of one whenever the mode is off, however the agent was started.
pub const MAINTAINER_TOOL_NAMES: [&str; 2] = [
    "harness_wishlist",
    crate::question_routing::IMPLEMENT_WISHLIST_TOOL,
];

/// What the host answers a call of one of [`MAINTAINER_TOOL_NAMES`] while the
/// mode is off: what the bridge answers for a tool it does not offer.
pub fn unoffered_tool_refusal(name: &str) -> String {
    format!("this chat has no tool named {name}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuarantineToolRole {
    Active,
    Unreadable,
}

impl QuarantineToolRole {
    pub const fn refusal(self) -> &'static str {
        match self {
            Self::Unreadable => {
                "This chat's quarantine record cannot be read, so Mutator refused this action to fail closed."
            }
            Self::Active => {
                "This chat is in Quarantine mode and cannot use worktrees, gates, Try, Merge, Auto-Merge, VM labs, Take Over, coordinator controls, diagnostics, soaks, or cross-chat actions."
            }
        }
    }
}

impl ToolRoles {
    pub fn in_maintainer_mode(self, on: bool) -> Self {
        Self {
            maintainer: on && self.quarantine.is_none(),
            ..self
        }
    }

    pub fn to_env(self) -> String {
        if let Some(quarantine) = self.quarantine {
            return match quarantine {
                QuarantineToolRole::Active => "quarantine:active",
                QuarantineToolRole::Unreadable => "quarantine:unreadable",
            }
            .to_owned();
        }
        let mut roles = Vec::new();
        if self.coordinator {
            roles.push("coordinator");
        }
        if self.child {
            roles.push("child");
        }
        if self.maintainer {
            roles.push("maintainer");
        }
        roles.join(",")
    }

    pub fn from_env(value: &str) -> Self {
        let mut roles = Self::default();
        for role in value.split(',') {
            match role.trim() {
                "coordinator" => roles.coordinator = true,
                "child" => roles.child = true,
                "maintainer" => roles.maintainer = true,
                value if value.starts_with("quarantine:") => {
                    let role = match value {
                        "quarantine:active" => QuarantineToolRole::Active,
                        _ => QuarantineToolRole::Unreadable,
                    };
                    // An unreadable or unknown quarantine marker cannot be downgraded by another marker.
                    if roles.quarantine != Some(QuarantineToolRole::Unreadable) {
                        roles.quarantine = Some(role);
                    }
                }
                _ => {}
            }
        }
        if roles.quarantine.is_some() {
            roles.coordinator = false;
            roles.child = false;
            roles.maintainer = false;
        }
        roles
    }

    /// Whether this role shows a tool, including the quarantine restricted
    /// catalog. Ordinary chats keep all tools outside the coordinator groups.
    pub fn shows(self, name: &str) -> bool {
        if let Some(quarantine) = self.quarantine {
            return matches!(quarantine, QuarantineToolRole::Active) && name == "mark_done";
        }
        if !self.maintainer && MAINTAINER_TOOL_NAMES.contains(&name) {
            return false;
        }
        if COORDINATOR_TOOL_NAMES.contains(&name) {
            self.coordinator
        } else if CHILD_TOOL_NAMES.contains(&name) {
            self.child
        } else if crate::plan::tools::PLAN_TOOL_NAMES.contains(&name) {
            self.keeps_a_plan()
        } else {
            true
        }
    }

    /// Whether the chat keeps its plan through the plan tools: a coordinator
    /// or a chat a coordinator started. Every other chat keeps its
    /// provider's own todo tool, as it always did.
    pub fn keeps_a_plan(self) -> bool {
        self.quarantine.is_none() && (self.coordinator || self.child)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildPathAccess {
    pub path: String,
    pub access: crate::PathAccess,
}

/// A page of observations, never a limit on how many children may be started.
pub const MAX_FLEET_ROWS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FleetOptions {
    pub include_archived: bool,
    pub offset: usize,
    pub limit: usize,
}

impl Default for FleetOptions {
    fn default() -> Self {
        Self {
            include_archived: false,
            offset: 0,
            limit: MAX_FLEET_ROWS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case", deny_unknown_fields)]
pub enum CoordinatorToolCall {
    SpawnChildren {
        shared: String,
        /// Entries are parsed individually at creation, so an invalid later
        /// entry never discards children created earlier in the call.
        children: Vec<Value>,
        request_id: String,
    },
    MessageChildren {
        text: String,
        #[serde(default)]
        options: crate::question_routing::MessageOptions,
        /// None names every direct child; an empty list names none.
        chats: Option<Vec<String>>,
    },
    SpawnChild {
        /// Set by the bridge, never an agent argument.
        #[serde(default = "fresh_spawn_request")]
        request_id: String,
        /// The few words the child is listed under, stored as its chat name.
        /// A call without one is refused rather than undecodable.
        #[serde(default)]
        title: String,
        opening: String,
        /// The model's context key, or `mixed`, as `prepare_mutator_chat`
        /// names it.
        model: String,
        /// The commit the child starts on; this chat's committed `HEAD` when
        /// absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_commit: Option<String>,
        gate_mode: ChildGateMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinator_models: Option<BTreeSet<String>>,
        #[serde(default)]
        keep_after_integration: bool,
        /// The child lands its own work on canonical under this chat's auto
        /// merge mode instead of handing it back
        /// ([`crate::ChildSetting::lands_itself`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lands_itself: bool,
        /// Files and folders of this chat's own the child may use too, each
        /// with no more access than this chat has (`store/path_access.rs`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        path_access: Vec<ChildPathAccess>,
    },
    FleetStatus(FleetOptions),
    StopChild {
        chat: String,
    },
    ArchiveChild {
        chat: String,
    },
    SetChildGateMode {
        chat: String,
        gate_mode: ChildGateMode,
    },
    SetChildCoordinator {
        chat: String,
        /// The models it may start chats on; `None` switches it off.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        models: Option<BTreeSet<String>>,
    },
    Report {
        #[serde(default)]
        mode: crate::ChildReportMode,
        #[serde(default)]
        interim: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reviewed_revision: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repositories: Vec<crate::ChildRepositoryCommit>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        diagnostics: Vec<crate::DiagnosticDeclaration>,
        summary: String,
        #[serde(default)]
        verified: String,
        #[serde(default)]
        open_risks: String,
    },
    /// The arguments exactly as the agent wrote them: the host reads them
    /// into a [`crate::plan::PlanUpdate`], including bounded argument refusals.
    PlanUpdate {
        arguments: Value,
    },
    PlanRead {
        read: crate::plan::tools::PlanRead,
    },
}

impl CoordinatorToolCall {
    pub const fn tool(&self) -> &'static str {
        match self {
            Self::SpawnChild { .. } => SPAWN_CHILD_TOOL,
            Self::FleetStatus(_) => FLEET_STATUS_TOOL,
            Self::StopChild { .. } => STOP_CHILD_TOOL,
            Self::SpawnChildren { .. } => SPAWN_CHILDREN_TOOL,
            Self::MessageChildren { .. } => MESSAGE_CHILDREN_TOOL,
            Self::ArchiveChild { .. } => ARCHIVE_CHILD_TOOL,
            Self::SetChildGateMode { .. } => SET_CHILD_GATE_MODE_TOOL,
            Self::SetChildCoordinator { .. } => SET_CHILD_COORDINATOR_TOOL,
            Self::Report { .. } => REPORT_TOOL,
            Self::PlanUpdate { .. } => crate::plan::tools::PLAN_UPDATE_TOOL,
            Self::PlanRead { .. } => crate::plan::tools::PLAN_READ_TOOL,
        }
    }

    pub const fn is_plan_call(&self) -> bool {
        matches!(self, Self::PlanUpdate { .. } | Self::PlanRead { .. })
    }

    pub fn set_spawn_request(&mut self, request: String) {
        match self {
            Self::SpawnChild { request_id, .. } | Self::SpawnChildren { request_id, .. } => {
                *request_id = request
            }
            _ => {}
        }
    }

    /// Check a call the way the bridge built it, for a host handed one by
    /// anything else.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::SpawnChildren { children, .. } => {
                ensure!(!children.is_empty(), "name at least one child to start");
            }
            Self::MessageChildren { text, options, .. } => {
                options.validate()?;
                ensure!(
                    !text.trim().is_empty()
                        && text.len() <= crate::question_routing::MAX_CHAT_MESSAGE,
                    "write a message of at most {} bytes",
                    crate::question_routing::MAX_CHAT_MESSAGE
                );
            }
            Self::SpawnChild {
                title,
                opening,
                model,
                start_commit,
                gate_mode,
                coordinator_models,
                lands_itself,
                path_access,
                ..
            } => {
                validate_title(title)?;
                ensure!(
                    path_access.len() <= crate::MAX_CHAT_PATH_GRANTS,
                    "give a child at most {} files and folders",
                    crate::MAX_CHAT_PATH_GRANTS
                );
                for entry in path_access {
                    ensure!(
                        std::path::Path::new(&entry.path).is_absolute()
                            && entry.path.len() <= crate::MAX_CHAT_PATH_GRANT_BYTES,
                        "every path_access path must be an absolute path of at most {} bytes",
                        crate::MAX_CHAT_PATH_GRANT_BYTES
                    );
                }
                ensure!(!opening.trim().is_empty(), "write a nonempty opening");
                crate::parse_prepared_chat_model(model)?;
                if *lands_itself {
                    ensure!(
                        *gate_mode == ChildGateMode::Mandatory,
                        "a child that lands itself runs mandatory gates: its own make check \
                         is the acceptance its merge carries"
                    );
                    ensure!(
                        start_commit.is_none(),
                        "a child that lands itself starts on canonical's newest commit; leave \
                         start_commit out"
                    );
                }
                if let Some(commit) = start_commit {
                    ensure!(
                        is_commit(commit),
                        "start_commit must be a full 40-character commit id"
                    );
                }
                if let Some(models) = coordinator_models {
                    validate_models(models)?;
                }
            }
            Self::FleetStatus(options) => ensure!(
                (1..=MAX_FLEET_ROWS).contains(&options.limit),
                "fleet_status limit must be between 1 and {MAX_FLEET_ROWS}"
            ),
            Self::StopChild { chat }
            | Self::ArchiveChild { chat }
            | Self::SetChildGateMode { chat, .. } => {
                validate_child(chat)?;
            }
            Self::SetChildCoordinator { chat, models } => {
                validate_child(chat)?;
                if let Some(models) = models {
                    validate_models(models)?;
                }
            }
            Self::Report {
                mode,
                interim,
                reviewed_revision,
                commit,
                repositories,
                diagnostics,
                summary,
                verified,
                open_risks,
            } => {
                ensure!(
                    !interim || mode.is_implementation(),
                    "interim belongs to implementation reports; a findings_only review is completed"
                );
                crate::validate_diagnostic_declarations(diagnostics)?;
                crate::validate_report_repositories(repositories)?;
                crate::validate_report_target(
                    *mode,
                    commit.as_deref(),
                    repositories,
                    reviewed_revision.as_deref(),
                )?;
                ensure!(
                    commit.as_deref().is_none_or(is_commit)
                        && reviewed_revision.as_deref().is_none_or(is_commit),
                    "commit and reviewed_revision must be full 40-character commit ids"
                );
                ensure!(
                    !summary.trim().is_empty() && summary.len() <= MAX_CHILD_REPORT_SUMMARY_BYTES,
                    "write a summary of at most {MAX_CHILD_REPORT_SUMMARY_BYTES} bytes"
                );
                ensure!(
                    verified.len() <= MAX_CHILD_REPORT_NOTE_BYTES
                        && open_risks.len() <= MAX_CHILD_REPORT_NOTE_BYTES,
                    "verified and open_risks take at most {MAX_CHILD_REPORT_NOTE_BYTES} bytes each"
                );
            }
            // The host parses mutations after checking the caller's role.
            // This lets even argument refusals return the unchanged plan's
            // bounded receipt and revision through the ordinary portal.
            Self::PlanUpdate { .. } => {}
            Self::PlanRead { read } => read.validate()?,
        }
        Ok(())
    }
}

fn fresh_spawn_request() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Coordinator spawns have their own purpose, separate from Prepare-chat
/// requests. Position zero is the single-child tool's identity too.
pub fn spawn_child_identity(parent: &str, request: &str, index: usize) -> String {
    crate::derived_prepare_chat_uuid(
        b"seeddesk-coordinator-child-v1",
        parent,
        &format!("{request}:{index}"),
    )
    .simple()
    .to_string()
}

pub fn is_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate_child(chat: &str) -> Result<()> {
    ensure!(
        crate::is_chat_identity(chat),
        "chat must be the exact 32-character identity of a chat this one started"
    );
    Ok(())
}

fn validate_title(title: &str) -> Result<()> {
    ensure!(
        !title.trim().is_empty(),
        "give the child a title: a few words that tell a person in the chat list what it works on"
    );
    ensure!(
        title.chars().count() <= MAX_CHILD_TITLE_CHARACTERS,
        "the child's title is a few words for the chat list, at most \
         {MAX_CHILD_TITLE_CHARACTERS} characters; put the details in its opening"
    );
    Ok(())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn validate_models(models: &BTreeSet<String>) -> Result<()> {
    ensure!(
        !models.is_empty() && models.len() <= MAX_CHILD_COORDINATOR_MODELS,
        "name between one and {MAX_CHILD_COORDINATOR_MODELS} models"
    );
    for model in models {
        crate::parse_prepared_chat_model(model)?;
    }
    Ok(())
}

fn string_argument<'a>(arguments: &'a Value, name: &str) -> Result<&'a str> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .with_context(|| format!("{name} must be text"))
}

fn optional_string(arguments: &Value, name: &str) -> Result<Option<String>> {
    arguments
        .get(name)
        .map(|_| string_argument(arguments, name).map(|text| text.trim().to_owned()))
        .transpose()
}

fn only_keys(arguments: &Value, tool: &str, allowed: &[&str]) -> Result<()> {
    let object = arguments
        .as_object()
        .with_context(|| format!("{tool} takes an object"))?;
    if let Some(unknown) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        bail!("{tool} accepts only {}, not {unknown}", allowed.join(", "));
    }
    Ok(())
}

fn gate_mode_argument(arguments: &Value, required: bool) -> Result<ChildGateMode> {
    match arguments.get("gate_mode") {
        None if !required => Ok(ChildGateMode::default()),
        None => bail!("gate_mode is required"),
        Some(value) => value
            .as_str()
            .and_then(ChildGateMode::from_key)
            .context("gate_mode must be no_gates, mandatory or child_decides"),
    }
}

fn models_argument(arguments: &Value, name: &str) -> Result<Option<BTreeSet<String>>> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .with_context(|| format!("every entry of {name} must be a model name"))
            })
            .collect::<Result<BTreeSet<_>>>()
            .map(Some),
        Some(_) => bail!("{name} must be a list of model names"),
    }
}

fn path_access_argument(arguments: &Value) -> Result<Vec<ChildPathAccess>> {
    let Some(value) = arguments.get("path_access") else {
        return Ok(Vec::new());
    };
    let entries = value
        .as_array()
        .context("path_access must be a list of {path, access} entries")?;
    ensure!(
        entries.len() <= crate::MAX_CHAT_PATH_GRANTS,
        "give a child at most {} files and folders",
        crate::MAX_CHAT_PATH_GRANTS
    );
    entries
        .iter()
        .map(|entry| {
            only_keys(entry, "a path_access entry", &["path", "access"])?;
            let access = string_argument(entry, "access")?;
            Ok(ChildPathAccess {
                path: string_argument(entry, "path")?.to_owned(),
                access: crate::PathAccess::from_key(access)
                    .context("path_access access must be read or read_write")?,
            })
        })
        .collect()
}

pub fn parse_tool_call(tool: &str, arguments: &Value) -> Result<Option<CoordinatorToolCall>> {
    let call = match tool {
        SPAWN_CHILDREN_TOOL => {
            only_keys(arguments, tool, &["shared", "children"])?;
            CoordinatorToolCall::SpawnChildren {
                shared: string_argument(arguments, "shared")?.to_owned(),
                children: arguments
                    .get("children")
                    .and_then(Value::as_array)
                    .context("children must be a list of child openings and options")?
                    .clone(),
                request_id: fresh_spawn_request(),
            }
        }
        MESSAGE_CHILDREN_TOOL => {
            only_keys(
                arguments,
                tool,
                &["text", "chats", "delivery", "progress_key"],
            )?;
            let chats = arguments
                .get("chats")
                .map(|value| {
                    value
                        .as_array()
                        .context("chats must be a list of child identities")?
                        .iter()
                        .map(|item| {
                            item.as_str()
                                .map(str::to_owned)
                                .context("every child identity must be text")
                        })
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?;
            CoordinatorToolCall::MessageChildren {
                text: string_argument(arguments, "text")?.trim().to_owned(),
                chats,
                options: crate::question_routing::MessageOptions::parse(arguments)?,
            }
        }
        SPAWN_CHILD_TOOL => {
            only_keys(
                arguments,
                tool,
                &[
                    "title",
                    "opening",
                    "model",
                    "start_commit",
                    "gate_mode",
                    "coordinator_models",
                    "keep_after_integration",
                    "lands_itself",
                    "path_access",
                ],
            )?;
            let title = match arguments.get("title") {
                None => String::new(),
                Some(_) => one_line(string_argument(arguments, "title")?),
            };
            let opening = string_argument(arguments, "opening")?.trim();
            let mut owned_opening = String::new();
            owned_opening.try_reserve_exact(opening.len()).context(
                "Not enough memory to prepare the child's opening; the task remains in this chat",
            )?;
            owned_opening.push_str(opening);
            let lands_itself = match arguments.get("lands_itself") {
                None => false,
                Some(Value::Bool(lands)) => *lands,
                Some(_) => bail!("lands_itself must be true or false"),
            };
            CoordinatorToolCall::SpawnChild {
                request_id: fresh_spawn_request(),
                title,
                opening: owned_opening,
                model: string_argument(arguments, "model")?.to_owned(),
                start_commit: optional_string(arguments, "start_commit")?,
                // A child that lands itself gates its own work, so mandatory
                // is its default as no_gates is every other child's.
                gate_mode: match arguments.get("gate_mode") {
                    None if lands_itself => ChildGateMode::Mandatory,
                    _ => gate_mode_argument(arguments, false)?,
                },
                coordinator_models: models_argument(arguments, "coordinator_models")?,
                keep_after_integration: match arguments.get("keep_after_integration") {
                    None => false,
                    Some(Value::Bool(keep)) => *keep,
                    Some(_) => bail!("keep_after_integration must be true or false"),
                },
                lands_itself,
                path_access: path_access_argument(arguments)?,
            }
        }
        FLEET_STATUS_TOOL => {
            ensure!(arguments.is_object(), "fleet_status takes an object");
            CoordinatorToolCall::FleetStatus(serde_json::from_value(arguments.clone())?)
        }
        STOP_CHILD_TOOL => {
            only_keys(arguments, tool, &["chat"])?;
            CoordinatorToolCall::StopChild {
                chat: string_argument(arguments, "chat")?.to_owned(),
            }
        }
        ARCHIVE_CHILD_TOOL => {
            only_keys(arguments, tool, &["chat"])?;
            CoordinatorToolCall::ArchiveChild {
                chat: string_argument(arguments, "chat")?.to_owned(),
            }
        }
        SET_CHILD_GATE_MODE_TOOL => {
            only_keys(arguments, tool, &["chat", "gate_mode"])?;
            CoordinatorToolCall::SetChildGateMode {
                chat: string_argument(arguments, "chat")?.to_owned(),
                gate_mode: gate_mode_argument(arguments, true)?,
            }
        }
        SET_CHILD_COORDINATOR_TOOL => {
            only_keys(arguments, tool, &["chat", "models"])?;
            CoordinatorToolCall::SetChildCoordinator {
                chat: string_argument(arguments, "chat")?.to_owned(),
                models: models_argument(arguments, "models")?,
            }
        }
        REPORT_TOOL => {
            only_keys(
                arguments,
                tool,
                &[
                    "mode",
                    "interim",
                    "reviewed_revision",
                    "commit",
                    "repositories",
                    "diagnostics",
                    "summary",
                    "verified",
                    "open_risks",
                ],
            )?;
            CoordinatorToolCall::Report {
                interim: match arguments.get("interim") {
                    Some(Value::Bool(interim)) => *interim,
                    None => false,
                    Some(_) => bail!("interim must be true or false"),
                },
                mode: arguments
                    .get("mode")
                    .map(|value| serde_json::from_value(value.clone()))
                    .transpose()
                    .context("mode must be implementation or findings_only")?
                    .unwrap_or_default(),
                reviewed_revision: optional_string(arguments, "reviewed_revision")?,
                commit: optional_string(arguments, "commit")?,
                repositories: arguments
                    .get("repositories")
                    .map(|value| serde_json::from_value(value.clone()))
                    .transpose()
                    .context("repositories must list repository names and full commit ids")?
                    .unwrap_or_default(),
                diagnostics: arguments
                    .get("diagnostics")
                    .map(|value| serde_json::from_value(value.clone()))
                    .transpose()
                    .context(
                        "diagnostics must list attempt identities and optional measurement paths",
                    )?
                    .unwrap_or_default(),
                summary: string_argument(arguments, "summary")?.trim().to_owned(),
                verified: optional_string(arguments, "verified")?.unwrap_or_default(),
                open_risks: optional_string(arguments, "open_risks")?.unwrap_or_default(),
            }
        }
        crate::plan::tools::PLAN_UPDATE_TOOL => CoordinatorToolCall::PlanUpdate {
            arguments: arguments.clone(),
        },
        crate::plan::tools::PLAN_READ_TOOL => CoordinatorToolCall::PlanRead {
            read: crate::plan::tools::parse_read(arguments)?,
        },
        _ => return Ok(None),
    };
    call.validate()?;
    Ok(Some(call))
}

fn identity_schema() -> Value {
    json!({"type": "string", "pattern": "^[0-9a-f]{32}$"})
}

fn gate_mode_schema() -> Value {
    json!({
        "type": "string",
        "enum": ChildGateMode::ALL.map(ChildGateMode::key),
        "description": "no_gates (default), mandatory, or child_decides."
    })
}

pub fn spawn_child_schema() -> Value {
    spawn_child_schema_for(&[])
}

pub fn spawn_child_schema_for(models: &[String]) -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": {"type": "string", "minLength": 1, "maxLength": MAX_CHILD_TITLE_CHARACTERS},
            "opening": {"type": "string", "minLength": 1},
            "model": {"type": "string", "enum": models},
            "start_commit": {"type": "string", "pattern": "^[0-9a-f]{40}$"},
            "gate_mode": gate_mode_schema(),
            "coordinator_models": {"type": "array", "items": {"type": "string", "enum": models}},
            "keep_after_integration": {"type": "boolean"},
            "lands_itself": {"type": "boolean",
                "description": "Start on canonical, run mandatory gates, and auto-merge directly (requires auto merge mode)."},
            "path_access": {"type": "array", "maxItems": crate::MAX_CHAT_PATH_GRANTS,
                "items": {"type": "object", "properties": {
                    "path": {"type": "string", "description": "Absolute path of one of your extra files or folders, or of something inside one."},
                    "access": {"type": "string", "enum": ["read", "read_write"]}
                }, "required": ["path", "access"], "additionalProperties": false},
                "description": "Extra files and folders the child may use, never with more access than you have."}
        },
        "required": ["title", "opening", "model"],
        "additionalProperties": false
    })
}

pub fn fleet_status_schema() -> Value {
    json!({"type": "object", "properties": {
        "include_archived": {"type": "boolean", "description": "Append archived children after unarchived ones. Defaults to false."},
        "offset": {"type": "integer", "minimum": 0, "description": "Start at next_offset from the previous result with the same archive setting."},
        "limit": {"type": "integer", "minimum": 1, "maximum": MAX_FLEET_ROWS,
            "description": format!("Rows per page (default {MAX_FLEET_ROWS}). Use 16 or fewer for more detail per child.")}
    }, "additionalProperties": false})
}

pub fn stop_child_schema() -> Value {
    archive_child_schema()
}

pub fn spawn_children_schema() -> Value {
    spawn_children_schema_for(&[])
}

pub fn spawn_children_schema_for(models: &[String]) -> Value {
    json!({
        "type": "object",
        "properties": {
            "shared": {"type": "string", "description": "Prefix prepended to each child's opening."},
            "children": {"type": "array", "minItems": 1, "items": spawn_child_schema_for(models)}
        },
        "required": ["shared", "children"],
        "additionalProperties": false
    })
}

pub fn message_children_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "text": {"type": "string", "minLength": 1, "maxLength": crate::question_routing::MAX_CHAT_MESSAGE},
            "delivery": crate::question_routing::delivery_schema(),
            "progress_key": crate::question_routing::progress_key_schema(),
            "chats": {"type": "array", "items": identity_schema(),
                "description": "Omit to message all direct children."}
        },
        "required": ["text", "delivery"],
        "additionalProperties": false
    })
}

pub fn archive_child_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "chat": identity_schema()
        },
        "required": ["chat"],
        "additionalProperties": false
    })
}

pub fn set_child_gate_mode_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "chat": identity_schema(),
            "gate_mode": gate_mode_schema()
        },
        "required": ["chat", "gate_mode"],
        "additionalProperties": false
    })
}

pub fn set_child_coordinator_schema() -> Value {
    set_child_coordinator_schema_for(&[])
}

pub fn set_child_coordinator_schema_for(models: &[String]) -> Value {
    json!({
        "type": "object",
        "properties": {
            "chat": identity_schema(),
            "models": {"type": "array", "items": {"type": "string", "enum": models},
                "description": "Allowed subset of models; omit to disable coordinator mode."}
        },
        "required": ["chat"],
        "additionalProperties": false
    })
}

pub fn report_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "mode": {"type": "string", "enum": ["implementation", "findings_only"],
                "description": "implementation (default, needs commit) or findings_only (read-only review, omit commit/repositories)."},
            "interim": {"type": "boolean", "default": false,
                "description": "Checkpoint before finishing; merging it will not automatically archive this child. Report again with false when done."},
            "reviewed_revision": {"type": "string", "pattern": "^[0-9a-f]{40}$"},
            "commit": {"type": "string", "pattern": "^[0-9a-f]{40}$"},
            "repositories": {"type": "array", "maxItems": crate::MAX_CHILD_REPORT_REPOSITORIES,
                "items": {"type": "object", "properties": {
                    "repository": {"type": "string"}, "commit": {"type": "string", "pattern": "^[0-9a-f]{40}$"}
                }, "required": ["repository", "commit"], "additionalProperties": false}},
            "diagnostics": {"type": "array", "maxItems": crate::MAX_HANDOFF_DIAGNOSTICS,
                "items": {"type": "object", "properties": {
                    "attempt": {"type": "string", "pattern": "^[0-9a-f]{32}$"},
                    "measurements": {"type": "array", "maxItems": crate::MAX_HANDOFF_MEASUREMENTS, "items": {"type": "string", "maxLength": 512}}
                }, "required": ["attempt"], "additionalProperties": false},
                "description": "Completed diagnostic attempts and optional .artifacts/*.json files (<=1 MiB) to retain durably."},
            "summary": {"type": "string", "minLength": 1, "maxLength": MAX_CHILD_REPORT_SUMMARY_BYTES,
                "description": format!("<= {MAX_CHILD_REPORT_SUMMARY_BYTES} UTF-8 bytes (not characters); total saved report <= {MAX_CHILD_REPORT_RECORD_BYTES} UTF-8 bytes incl. JSON escaping, repository commits and host metadata. Send long evidence via message_chat.")},
            "verified": {"type": "string", "maxLength": MAX_CHILD_REPORT_NOTE_BYTES,
                "description": format!("<= {MAX_CHILD_REPORT_NOTE_BYTES} UTF-8 bytes (not characters).")},
            "open_risks": {"type": "string", "maxLength": MAX_CHILD_REPORT_NOTE_BYTES,
                "description": format!("<= {MAX_CHILD_REPORT_NOTE_BYTES} UTF-8 bytes (not characters).")}
        },
        "required": ["summary"],
        "additionalProperties": false
    })
}

pub const SPAWN_CHILD_DESCRIPTION: &str = "Start a child chat on committed HEAD/start_commit; without your own SeedDesk worktree, on canonical's newest commit (root) or your recorded base (child coordinator). Partition files; optional lands_itself auto-merges from canonical. Reports via report_to_coordinator.";
pub const FLEET_STATUS_DESCRIPTION: &str = "Read unarchived direct children's state, branches, gates, reports, questions, plans, spend and provider usage. Returns archived_count. Use include_archived for archived reports and next_offset for more rows.";
pub const STOP_CHILD_DESCRIPTION: &str = "Stop one direct child's active turn without archiving.";
pub const SPAWN_CHILDREN_DESCRIPTION: &str =
    "Start multiple child chats with shared prefix, from the same start as spawn_child (no SeedDesk worktree needed; commit your own work first; idempotent per request).";
pub const MESSAGE_CHILDREN_DESCRIPTION: &str = "Message all direct children (or listed chats) with delivery informational/interrupt and optional progress_key.";
pub const ARCHIVE_CHILD_DESCRIPTION: &str =
    "Archive a direct child (branches/transcripts remain mergeable).";
pub const SET_CHILD_GATE_MODE_DESCRIPTION: &str =
    "Set a direct child's gate_mode (no_gates, mandatory, or child_decides).";
pub const SET_CHILD_COORDINATOR_DESCRIPTION: &str =
    "Set/clear a direct child's coordinator models subset.";
pub const REPORT_DESCRIPTION: &str = "Report work to parent coordinator (mode=findings_only for review, else commit/repositories, summary, verified, open_risks; interim=true for checkpoints; diagnostics returns evidence_manifest).";

#[cfg(test)]
#[path = "coordinator_tools/report_limits_tests.rs"]
mod report_limits_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_show_their_own_tools_and_every_other_tool() {
        let none = ToolRoles::default();
        let coordinator = ToolRoles {
            quarantine: None,
            coordinator: true,
            child: false,
            maintainer: false,
        };
        let both = ToolRoles {
            quarantine: None,
            coordinator: true,
            child: true,
            maintainer: false,
        };
        for name in COORDINATOR_TOOL_NAMES {
            assert!(!none.shows(name) && coordinator.shows(name) && both.shows(name));
        }
        assert!(
            !none.shows(REPORT_TOOL) && !coordinator.shows(REPORT_TOOL) && both.shows(REPORT_TOOL)
        );
        assert!(none.shows("message_chat"));
        for roles in [none, coordinator, both] {
            assert_eq!(ToolRoles::from_env(&roles.to_env()), roles);
        }
        assert_eq!(ToolRoles::from_env("garbage"), none);
    }

    /// A coordinator that only steers never has to open a worktree first.
    #[test]
    fn the_spawn_tools_say_where_a_child_starts_without_a_worktree() {
        for start in [
            "start_commit",
            "without your own SeedDesk worktree",
            "canonical's newest commit (root)",
            "your recorded base (child coordinator)",
        ] {
            assert!(SPAWN_CHILD_DESCRIPTION.contains(start), "{start}");
        }
        assert!(SPAWN_CHILDREN_DESCRIPTION.contains("no SeedDesk worktree needed"));
        assert!(!SPAWN_CHILDREN_DESCRIPTION.contains("needs committed HEAD"));
        let told = crate::agents::COORDINATOR_INSTRUCTIONS;
        assert!(
            told.contains("You need no SeedDesk worktree of your own to start children"),
            "{told}"
        );
    }

    #[test]
    fn fleet_status_parses_optional_page_settings_and_checks_the_wire_call() {
        let parse = |args| parse_tool_call(FLEET_STATUS_TOOL, &args).map(Option::unwrap);
        let empty = CoordinatorToolCall::FleetStatus(FleetOptions::default());
        assert_eq!(parse(json!({})).unwrap(), empty);
        assert_eq!(
            serde_json::from_value::<CoordinatorToolCall>(json!({"tool": "fleet_status"})).unwrap(),
            empty
        );
        let call = parse(json!({"include_archived":true,"offset":32,"limit":8})).unwrap();
        assert_eq!(
            serde_json::from_value::<CoordinatorToolCall>(serde_json::to_value(&call).unwrap())
                .unwrap(),
            call
        );
        for invalid in [
            json!({"include_archived": "yes"}),
            json!({"offset": -1}),
            json!({"limit": 0}),
            json!({"limit": MAX_FLEET_ROWS + 1}),
            json!({"unknown": true}),
            json!([]),
        ] {
            assert!(parse(invalid).is_err());
        }
    }

    #[test]
    fn a_child_opening_above_two_megabytes_is_parsed_whole() {
        let opening = "Complete child task.\n".repeat(120_000);
        assert!(opening.len() > 2 * 1024 * 1024);
        let arguments = json!({
            "title": "Long task",
            "opening": opening,
            "model": crate::AgentModel::ALL[0].context_key(),
        });
        let call = parse_tool_call(SPAWN_CHILD_TOOL, &arguments)
            .unwrap()
            .unwrap();
        let CoordinatorToolCall::SpawnChild {
            opening: received, ..
        } = call
        else {
            panic!("the opening must prepare a child");
        };
        assert_eq!(received, opening.trim());
        assert!(spawn_child_schema()["properties"]["opening"]
            .get("maxLength")
            .is_none());
    }

    #[test]
    fn calls_are_parsed_and_checked_before_the_host() {
        let model = crate::AgentModel::ALL[0].context_key();
        let spawn = parse_tool_call(
            SPAWN_CHILD_TOOL,
            &json!({"title": " The\n part ", "opening": " Do the part. ", "model": model}),
        )
        .unwrap()
        .unwrap();
        let request_id = match &spawn {
            CoordinatorToolCall::SpawnChild { request_id, .. } => request_id.clone(),
            _ => unreachable!(),
        };
        assert_eq!(
            spawn,
            CoordinatorToolCall::SpawnChild {
                request_id,
                title: "The part".to_owned(),
                opening: "Do the part.".to_owned(),
                model: model.to_owned(),
                start_commit: None,
                gate_mode: ChildGateMode::NoGates,
                coordinator_models: None,
                keep_after_integration: false,
                lands_itself: false,
                path_access: Vec::new(),
            }
        );
        let landing = parse_tool_call(
            SPAWN_CHILD_TOOL,
            &json!({"title": "x", "opening": "x", "model": model, "lands_itself": true}),
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            landing,
            CoordinatorToolCall::SpawnChild {
                gate_mode: ChildGateMode::Mandatory,
                lands_itself: true,
                ..
            }
        ));
        let given = parse_tool_call(
            SPAWN_CHILD_TOOL,
            &json!({"title": "x", "opening": "x", "model": model, "path_access": [
                {"path": "/data/project", "access": "read_write"},
                {"path": "/data/notes.txt", "access": "read"}
            ]}),
        )
        .unwrap()
        .unwrap();
        let CoordinatorToolCall::SpawnChild { path_access, .. } = given else {
            panic!("{given:?}")
        };
        assert_eq!(
            path_access,
            vec![
                ChildPathAccess {
                    path: "/data/project".to_owned(),
                    access: crate::PathAccess::ReadWrite,
                },
                ChildPathAccess {
                    path: "/data/notes.txt".to_owned(),
                    access: crate::PathAccess::Read,
                },
            ]
        );
        for refused in [
            json!([{"path": "/data", "access": "write"}]),
            json!([{"path": "relative", "access": "read"}]),
            json!([{"path": "/data", "access": "read", "extra": true}]),
            json!({"path": "/data", "access": "read"}),
        ] {
            assert!(
                parse_tool_call(
                    SPAWN_CHILD_TOOL,
                    &json!({"title": "x", "opening": "x", "model": model, "path_access": refused}),
                )
                .is_err(),
                "{refused}"
            );
        }
        assert_eq!(
            parse_tool_call(
                SET_CHILD_GATE_MODE_TOOL,
                &json!({"chat": "0123456789abcdef0123456789abcdef", "gate_mode": "mandatory"}),
            )
            .unwrap(),
            Some(CoordinatorToolCall::SetChildGateMode {
                chat: "0123456789abcdef0123456789abcdef".to_owned(),
                gate_mode: ChildGateMode::Mandatory,
            })
        );
        assert!(parse_tool_call("message_chat", &json!({}))
            .unwrap()
            .is_none());
        for (tool, arguments) in [
            (
                SPAWN_CHILD_TOOL,
                json!({"title": "x", "opening": "x", "model": "no-such-model"}),
            ),
            (
                SPAWN_CHILD_TOOL,
                json!({"title": "x", "opening": "x", "model": model, "surprise": 1}),
            ),
            (
                SPAWN_CHILD_TOOL,
                json!({"title": "x", "opening": "x", "model": model, "start_commit": "HEAD"}),
            ),
            (
                SPAWN_CHILD_TOOL,
                json!({"title": "x", "opening": "x", "model": model, "coordinator_models": []}),
            ),
            (
                SPAWN_CHILD_TOOL,
                json!({"title": "x", "opening": "x", "model": model, "lands_itself": "yes"}),
            ),
            (
                SPAWN_CHILD_TOOL,
                json!({"title": "x", "opening": "x", "model": model, "lands_itself": true,
                       "gate_mode": "no_gates"}),
            ),
            (
                SPAWN_CHILD_TOOL,
                json!({"title": "x", "opening": "x", "model": model, "lands_itself": true,
                       "start_commit": "a".repeat(40)}),
            ),
            (ARCHIVE_CHILD_TOOL, json!({"chat": "child"})),
            (
                SET_CHILD_GATE_MODE_TOOL,
                json!({"chat": "0123456789abcdef0123456789abcdef"}),
            ),
            (
                REPORT_TOOL,
                json!({"commit": "a".repeat(40), "summary": " "}),
            ),
        ] {
            assert!(
                parse_tool_call(tool, &arguments).is_err(),
                "{tool} {arguments}"
            );
        }
        let report = parse_tool_call(
            REPORT_TOOL,
            &json!({"commit": "a".repeat(40), "summary": "Done."}),
        )
        .unwrap()
        .unwrap();
        assert_eq!(report.tool(), REPORT_TOOL);
    }

    #[test]
    fn a_child_cannot_be_started_without_a_short_title() {
        let model = crate::AgentModel::ALL[0].context_key();
        let refusal = |arguments: Value| {
            format!(
                "{:#}",
                parse_tool_call(SPAWN_CHILD_TOOL, &arguments).expect_err("refused")
            )
        };
        for missing in [
            json!({"opening": "Do the part.", "model": model}),
            json!({"title": " \n ", "opening": "Do the part.", "model": model}),
        ] {
            assert!(refusal(missing).contains("give the child a title"));
        }
        assert!(refusal(json!({"title": 7, "opening": "x", "model": model}))
            .contains("title must be text"));
        let longest = "w".repeat(MAX_CHILD_TITLE_CHARACTERS);
        assert!(parse_tool_call(
            SPAWN_CHILD_TOOL,
            &json!({"title": longest, "opening": "x", "model": model}),
        )
        .is_ok());
        assert!(
            refusal(json!({"title": format!("{longest}w"), "opening": "x", "model": model}))
                .contains("at most 60 characters")
        );
        // A call that reaches the host without the bridge's parser is checked
        // the same way, even one from a bridge that never sent a title.
        let undecided: CoordinatorToolCall = serde_json::from_value(json!({
            "tool": "spawn_child", "opening": "x", "model": model, "gate_mode": "no_gates"
        }))
        .unwrap();
        assert!(
            format!("{:#}", undecided.validate().unwrap_err()).contains("give the child a title")
        );
        let schema = spawn_child_schema();
        assert_eq!(schema["required"][0], "title");
        assert_eq!(
            schema["properties"]["title"]["maxLength"],
            MAX_CHILD_TITLE_CHARACTERS
        );
    }

    #[test]
    fn a_childs_own_words_follow_the_hosts_introduction() {
        let opening = "[The coordinator chat 0123 started this chat. Gate mode: no_gates. \
                       Report with report_to_coordinator.]\n\nBuild the parser.\nThen test it.";
        assert_eq!(
            without_child_introduction(opening),
            "Build the parser.\nThen test it."
        );
        for unchanged in [
            "Build the parser.",
            "[The coordinator chat 0123 started this chat.]",
            "[A note] about the parser.\n\nBuild it.",
        ] {
            assert_eq!(without_child_introduction(unchanged), unchanged);
        }
    }

    #[test]
    fn maintainer_tools_are_shown_only_in_maintainer_mode() {
        for (coordinator, child) in [(false, false), (true, false), (false, true), (true, true)] {
            let plain = ToolRoles {
                coordinator,
                child,
                ..Default::default()
            };
            let maintainer = plain.in_maintainer_mode(true);
            assert_eq!(ToolRoles::from_env(&maintainer.to_env()), maintainer);
            assert_eq!(maintainer.in_maintainer_mode(false), plain);
            for name in MAINTAINER_TOOL_NAMES {
                assert!(maintainer.shows(name) && !plain.shows(name), "{name}");
            }
            assert!(plain.shows("mark_done"));
        }
        let quarantine = ToolRoles {
            quarantine: Some(QuarantineToolRole::Active),
            ..Default::default()
        };
        assert_eq!(quarantine.in_maintainer_mode(true), quarantine);
        assert_eq!(
            ToolRoles::from_env("maintainer,quarantine:active"),
            quarantine
        );
    }

    #[test]
    fn quarantine_roles_roundtrip_fail_closed_and_only_show_mark_done() {
        let active = ToolRoles {
            quarantine: Some(QuarantineToolRole::Active),
            ..Default::default()
        };
        assert_eq!(active.to_env(), "quarantine:active");
        assert_eq!(ToolRoles::from_env(&active.to_env()), active);
        assert!(active.shows("mark_done"));
        assert!(!active.keeps_a_plan());

        let unreadable = ToolRoles {
            quarantine: Some(QuarantineToolRole::Unreadable),
            ..Default::default()
        };
        assert_eq!(unreadable.to_env(), "quarantine:unreadable");
        assert_eq!(ToolRoles::from_env(&unreadable.to_env()), unreadable);
        assert!(!unreadable.shows("mark_done"));
        assert!(!unreadable.keeps_a_plan());

        for name in [
            "open_worktree",
            "declare_flaky_test",
            "ask_question",
            "answer_question",
            "escalate_question",
            "message_chat",
            "inspect_gate",
            "cancel_gate",
            "park_gate",
            "park_until_landed",
            "park_until_restarted",
            "park_for",
            "park_until_release_check",
            "prepare_mutator_chat",
            "implement_wishlist_entry",
            "harness_wishlist",
            "window_control",
            "app_call",
            "vm_status",
            "snapshot",
        ]
        .into_iter()
        .chain(COORDINATOR_TOOL_NAMES)
        .chain(CHILD_TOOL_NAMES)
        .chain(crate::plan::tools::PLAN_TOOL_NAMES)
        {
            assert!(
                !active.shows(name),
                "Active quarantine must not show {name}"
            );
            assert!(
                !unreadable.shows(name),
                "Unreadable quarantine must not show {name}"
            );
        }

        // Quarantine clears all other roles when combined in env, and unknown/unreadable markers fail closed.
        assert_eq!(
            ToolRoles::from_env("quarantine:active,coordinator,child"),
            active
        );
        for value in [
            "quarantine:unknown,coordinator,child",
            "quarantine:unreadable,quarantine:active",
            "quarantine:active,quarantine:unreadable",
            "coordinator,quarantine:",
        ] {
            assert_eq!(ToolRoles::from_env(value), unreadable, "{value}");
        }
    }
}

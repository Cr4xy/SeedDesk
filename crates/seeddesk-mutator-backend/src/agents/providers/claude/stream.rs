use super::protocol::{
    claude_command_lifecycle, CLAUDE_INITIALIZE_REQUEST_ID, CLAUDE_STOP_TASK_REQUEST_PREFIX,
};
use crate::agents::{
    model::{AgentModel, Backend},
    transport::{required_json_index, required_json_string},
    usage::{claude_credential_refusal, claude_usage_limit_window},
};
use crate::{
    bounded_task_description, now_unix_ms, ClaudeCallUsage, ClaudeProcessSpend, ConversationCore,
    RetainedBackgroundTask, UsageLimitWindowKind,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::collections::VecDeque;

/// Max active calls kept in open; older calls are evicted, priced as-is into settled_usd, and no
/// longer await further reports.
const MAX_OPEN_CLAUDE_CALLS: usize = 256;
/// The longest prompt suggestion a chat offers. A suggestion is a short line
/// the person may take as it stands; a longer one is not offered at all
/// rather than cut, because taking it would send the cut.
pub const MAX_PROMPT_SUGGESTION_BYTES: usize = 2 * 1024;
/// The most streams of one process — its own and each running subagent's —
/// whose current call the ledger remembers.
const MAX_RECEIVING_CLAUDE_STREAMS: usize = 64;
/// The most tool uses of the process's own whose results the decoder still
/// expects. One answer asks for a handful; an older one past this bound is
/// forgotten, which only lets a silence be reported sooner.
const MAX_AWAITED_CLAUDE_TOOL_RESULTS: usize = 64;

fn claude_model_named(name: &str) -> Option<AgentModel> {
    AgentModel::DURABLE
        .into_iter()
        .find(|model| model.backend() == Some(Backend::Claude) && model.id() == name)
}

#[derive(Debug)]
struct ClaudeCall {
    id: String,
    model: Option<AgentModel>,
    usage: ClaudeCallUsage,
}

/// What a Claude process has streamed of the calls it has not reported the
/// cost of yet, which is all there is to charge when it never does.
#[derive(Debug, Default)]
struct ClaudeCallLedger {
    /// The model the process runs on, which prices a call whose report names
    /// no model with a rate here.
    process_model: Option<AgentModel>,
    /// Calls that may still be reported again, oldest first.
    open: VecDeque<ClaudeCall>,
    /// What the calls set aside from `open` priced to.
    settled_usd: f64,
    /// The call each stream of the process is receiving, keyed by the tool
    /// use that launched a subagent's stream or by nothing for the process's
    /// own, because a `message_delta` names no call.
    receiving: VecDeque<(Option<String>, String)>,
}

impl ClaudeCallLedger {
    /// Take up whatever usage one stream-json message reports. Cost evidence
    /// never breaks the stream: a message that carries none, or carries it in
    /// a shape this does not know, adds nothing.
    fn observe(&mut self, message: &Value) {
        let stream = message.get("parent_tool_use_id").and_then(Value::as_str);
        match message.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                if let (Some(id), Some(usage)) = (
                    message.pointer("/message/id").and_then(Value::as_str),
                    message.pointer("/message/usage"),
                ) {
                    let model = message.pointer("/message/model").and_then(Value::as_str);
                    self.record(id, model, usage);
                }
            }
            Some("stream_event") => match message.pointer("/event/type").and_then(Value::as_str) {
                Some("message_start") => {
                    let Some(id) = message.pointer("/event/message/id").and_then(Value::as_str)
                    else {
                        return;
                    };
                    self.receive(stream, id);
                    if let Some(usage) = message.pointer("/event/message/usage") {
                        let model = message
                            .pointer("/event/message/model")
                            .and_then(Value::as_str);
                        self.record(id, model, usage);
                    }
                }
                // The final output count arrives here, after every block's
                // `assistant` message has already gone out with a partial one.
                Some("message_delta") => {
                    let Some(usage) = message.pointer("/event/usage") else {
                        return;
                    };
                    let Some(id) = self
                        .receiving
                        .iter()
                        .find(|(owner, _)| owner.as_deref() == stream)
                        .map(|(_, id)| id.clone())
                    else {
                        return;
                    };
                    self.record(&id, None, usage);
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn receive(&mut self, stream: Option<&str>, id: &str) {
        self.receiving
            .retain(|(owner, _)| owner.as_deref() != stream);
        if self.receiving.len() >= MAX_RECEIVING_CLAUDE_STREAMS {
            self.receiving.pop_front();
        }
        self.receiving
            .push_back((stream.map(str::to_owned), id.to_owned()));
    }

    fn record(&mut self, id: &str, model: Option<&str>, usage: &Value) {
        let usage = ClaudeCallUsage::from_report(usage);
        let model = model.and_then(claude_model_named);
        if let Some(call) = self.open.iter_mut().find(|call| call.id == id) {
            call.usage.merge(usage);
            call.model = call.model.or(model);
            return;
        }
        if usage == ClaudeCallUsage::default() {
            return;
        }
        if self.open.len() >= MAX_OPEN_CLAUDE_CALLS {
            if let Some(oldest) = self.open.pop_front() {
                self.settled_usd += self.price(&oldest);
            }
        }
        self.open.push_back(ClaudeCall {
            id: id.to_owned(),
            model,
            usage,
        });
    }

    fn price(&self, call: &ClaudeCall) -> f64 {
        call.model
            .or(self.process_model)
            .and_then(|model| call.usage.priced(model))
            .unwrap_or(0.0)
    }

    fn usd(&self) -> f64 {
        self.open
            .iter()
            .map(|call| self.price(call))
            .fold(self.settled_usd, |total, call| total + call)
    }

    /// Forget the recorded calls, which a report or a charge has covered.
    /// Which call each stream is receiving stays known, so the later reports
    /// of a call still running when its process reported are still counted.
    fn clear(&mut self) {
        self.open.clear();
        self.settled_usd = 0.0;
    }
}

pub fn claude_message_is_subagent(message: &Value) -> bool {
    message
        .get("parent_tool_use_id")
        .is_some_and(|parent| !parent.is_null())
}

/// Synthetic error messages are provider reports, not generated answers.
/// For reports without an error field, recognize only the standalone limit
/// banner, never arbitrary assistant prose discussing limits.
pub fn claude_assistant_is_error(message: &Value) -> bool {
    if message.get("type").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    if message.get("error").is_some_and(|error| !error.is_null()) {
        return true;
    }
    let Some(blocks) = message
        .pointer("/message/content")
        .and_then(Value::as_array)
    else {
        return false;
    };
    blocks.len() == 1
        && blocks[0].get("type").and_then(Value::as_str) == Some("text")
        && blocks[0]
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| {
                let banner = text.trim();
                [
                    "You've hit your session limit",
                    "You've hit your weekly limit",
                    "You've hit your limit",
                ]
                .into_iter()
                .any(|prefix| {
                    banner
                        .strip_prefix(prefix)
                        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(" · resets "))
                })
            })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaudeUpdate {
    None,
    Ready,
    Delta {
        bytes: usize,
    },
    /// The agent produced something other than a delta of answer text: a
    /// completed message, or a progress line it wrote while working.
    Output,
    TurnCompleted,
    TurnFailed {
        detail: String,
        usage_limit: Option<UsageLimitWindowKind>,
    },
    UnsupportedRequest {
        request_id: String,
        subtype: String,
    },
    /// The agent reported the complete set of background tasks it is still
    /// running. A turn can complete while this set is non-empty, in which
    /// case the chat is busy, not ready.
    BackgroundTasks {
        pending: usize,
    },
    /// A finished background task is about to wake the agent: the CLI
    /// re-invokes the model with the task's outcome, so a new unprompted
    /// turn follows without any submission from this window.
    TaskNotification,
    /// The CLI finished replacing older model context with a summary. Its
    /// boundary identity makes the visible transcript notice idempotent.
    ContextCompacted {
        event_id: String,
    },
    /// Answer to a host stop_task request; success needs no action (the updated task set arrives
    /// separately), and an error is recorded rather than failing the stream or turn.
    BackgroundTaskStopAnswered {
        error: Option<String>,
    },
    /// The CLI named one input frame back to this window and said what became
    /// of it. Only the process knows which frame it is still waiting for, so
    /// the decoder reports both and judges neither.
    CommandLifecycle {
        command: String,
        state: String,
    },
    /// The CLI predicted what the person will write next, after a turn of
    /// theirs ended. It arrives on its own, after that turn's result.
    PromptSuggestion {
        suggestion: String,
    },
    /// Quarantine init reported a Claude Code version too old/unnamed or an unallowlisted tool.
    /// The caller must stop the process before any disallowed tool can run; detail explains why.
    QuarantineRefused {
        detail: String,
    },
}

/// Pure Claude stream-json decoder (no process or diagnostic I/O for testability).
/// Default assumes a fresh session with per-call pricing only; real processes use
/// ClaudeStream::for_process.
#[derive(Debug, Default)]
pub struct ClaudeStream {
    message_id: Option<String>,
    pending_text_items: VecDeque<String>,
    /// The thinking blocks of the current message that have started and not
    /// yet been reported complete, oldest first.
    pending_thinking: VecDeque<StreamedThinking>,
    unstreamed_items: u64,
    spend: ClaudeProcessSpend,
    /// The calls the process has streamed since it last reported its cost.
    calls: ClaudeCallLedger,
    /// The tool uses the process's own model asked for whose results it has
    /// not streamed back yet, oldest first. A subagent's are never here: the
    /// CLI does not stream their results, and the subagent runs inside the
    /// parent's tool use, which is.
    awaited_tool_results: VecDeque<String>,
    /// For a Quarantine process, the MCP server its launch declared: the only
    /// tools its `init` may offer besides the Quarantine reading tools.
    quarantine_mcp_server: Option<String>,
}

/// Claude streams private reasoning blocks (signature-only, hidden) and reader-facing paraphrase
/// blocks (Opus 5/5.5, Fable 5.1; ~19,800 sampled; complete Opus 5.5 ends in a blank line).
/// ~1 in 1,500 under Claude Code 2.1.287-2.1.289 truncates mid-word even in the completed signed
/// block, so never rely on these lines for legibility.
#[derive(Debug)]
struct StreamedThinking {
    item_id: String,
    text: String,
}

impl StreamedThinking {
    fn shown(&self) -> bool {
        !self.text.trim().is_empty()
    }
}

enum CompletedBlock {
    Text(String),
    Thinking(String),
}

impl ClaudeStream {
    pub fn for_process(model: AgentModel, resumed: bool) -> Self {
        Self {
            spend: ClaudeProcessSpend::new(resumed),
            calls: ClaudeCallLedger {
                process_model: Some(model),
                ..ClaudeCallLedger::default()
            },
            ..Self::default()
        }
    }

    /// Decode a Quarantine process whose launch declared `mcp_server`: an
    /// `init` whose Claude Code version is too old or unnamed, or that offers
    /// any other tool, is reported as [`ClaudeUpdate::QuarantineRefused`].
    #[must_use]
    pub fn quarantined(mut self, mcp_server: &str) -> Self {
        self.quarantine_mcp_server = Some(mcp_server.to_owned());
        self
    }

    pub fn apply(&mut self, message: &Value, chat: &mut ConversationCore) -> Result<ClaudeUpdate> {
        // What a call used reaches the stream long before any result reports
        // its cost, and a subagent's calls are part of that cost as well.
        self.calls.observe(message);
        // Activity has already retained the child's work. Its stream must
        // never consume the parent's pending text blocks, finish its turn,
        // or clear its usage wait. Running children remain untouched.
        if claude_message_is_subagent(message) || claude_assistant_is_error(message) {
            return Ok(ClaudeUpdate::None);
        }
        self.track_tool_results(message);
        match message.get("type").and_then(Value::as_str) {
            Some("control_response") => {
                let request_id = required_json_string(message, "/response/request_id")?;
                if request_id.starts_with(CLAUDE_STOP_TASK_REQUEST_PREFIX) {
                    // Success needs no act of its own — the CLI reports the
                    // shrunken task set as its ordinary next message — and a
                    // refusal is news to record rather than a broken stream.
                    let error = (message.pointer("/response/subtype").and_then(Value::as_str)
                        != Some("success"))
                    .then(|| {
                        message
                            .pointer("/response/error")
                            .and_then(Value::as_str)
                            .unwrap_or("the CLI refused to stop the task")
                            .to_owned()
                    });
                    return Ok(ClaudeUpdate::BackgroundTaskStopAnswered { error });
                }
                if request_id != CLAUDE_INITIALIZE_REQUEST_ID {
                    bail!("Claude answered unknown control request {request_id}");
                }
                if message.pointer("/response/subtype").and_then(Value::as_str) != Some("success") {
                    let detail = message
                        .pointer("/response/error")
                        .and_then(Value::as_str)
                        .unwrap_or("Claude rejected the Mutator handshake");
                    bail!("Claude initialize failed: {detail}");
                }
                Ok(ClaudeUpdate::Ready)
            }
            Some("control_request") => Ok(ClaudeUpdate::UnsupportedRequest {
                request_id: required_json_string(message, "/request_id")?.to_owned(),
                subtype: required_json_string(message, "/request/subtype")?.to_owned(),
            }),
            Some("system") => match message.get("subtype").and_then(Value::as_str) {
                Some("background_tasks_changed") => {
                    let tasks = message
                        .get("tasks")
                        .and_then(Value::as_array)
                        .context("Claude background_tasks_changed omitted tasks")?;
                    let pending = tasks.len();
                    // background_tasks_changed uses replace semantics for the full live task set;
                    // retain tasks even with incomplete fields using empty defaults.
                    let tasks = tasks
                        .iter()
                        .map(|task| RetainedBackgroundTask {
                            task_id: task
                                .get("task_id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            task_type: task
                                .get("task_type")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            description: bounded_task_description(
                                task.get("description")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default(),
                            ),
                            first_observed_unix_ms: 0,
                        })
                        .collect();
                    chat.adopt_background_tasks(tasks, now_unix_ms());
                    Ok(ClaudeUpdate::BackgroundTasks { pending })
                }
                Some("init") => Ok(self
                    .quarantine_mcp_server
                    .as_deref()
                    .and_then(|server| {
                        super::protocol::quarantine_version_refusal(message).or_else(|| {
                            seeddesk_workflow::claude_quarantine_tools::init_tools_refusal(
                                message,
                                Some(server),
                            )
                        })
                    })
                    .map_or(ClaudeUpdate::None, |detail| {
                        ClaudeUpdate::QuarantineRefused { detail }
                    })),
                Some("task_notification") => Ok(ClaudeUpdate::TaskNotification),
                Some("compact_boundary") => {
                    let event_id = required_json_string(message, "/uuid")?;
                    ensure!(
                        !event_id.is_empty(),
                        "Claude context compaction omitted its identity"
                    );
                    Ok(ClaudeUpdate::ContextCompacted {
                        event_id: event_id.to_owned(),
                    })
                }
                _ => Ok(ClaudeUpdate::None),
            },
            Some("command_lifecycle") => Ok(match claude_command_lifecycle(message) {
                Some(lifecycle) => ClaudeUpdate::CommandLifecycle {
                    command: lifecycle.command.to_owned(),
                    state: lifecycle.state.to_owned(),
                },
                None => ClaudeUpdate::None,
            }),
            Some("prompt_suggestion") => {
                // A suggestion is an offer, never part of the conversation,
                // so one in a shape this does not know is simply not made.
                Ok(
                    match message
                        .get("suggestion")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|suggestion| {
                            !suggestion.is_empty()
                                && suggestion.len() <= MAX_PROMPT_SUGGESTION_BYTES
                        }) {
                        Some(suggestion) => ClaudeUpdate::PromptSuggestion {
                            suggestion: suggestion.to_owned(),
                        },
                        None => ClaudeUpdate::None,
                    },
                )
            }
            Some("stream_event") => self.apply_stream_event(message, chat),
            Some("assistant") => {
                if self.apply_assistant(message, chat)? {
                    Ok(ClaudeUpdate::Output)
                } else {
                    Ok(ClaudeUpdate::None)
                }
            }
            Some("result") => {
                let subtype = required_json_string(message, "/subtype")?;
                let is_error = message
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.message_id = None;
                self.pending_text_items.clear();
                self.pending_thinking.clear();
                // A turn costs what it cost whether or not it ended well, so
                // the money is taken before the outcome is read.
                self.charge_reported_cost(message, chat)?;
                if subtype == "success" && !is_error {
                    return Ok(ClaudeUpdate::TurnCompleted);
                }
                let detail = message
                    .get("result")
                    .and_then(Value::as_str)
                    .or_else(|| message.get("error").and_then(Value::as_str))
                    .unwrap_or("Claude turn did not complete");
                // A usage limit arrives as subtype "success" with is_error
                // set; the subtype carries no information there.
                let detail = if subtype == "success" {
                    detail.to_owned()
                } else {
                    format!("{detail} (status {subtype})")
                };
                // An account limit outranks the login markers: an exhaustion
                // message is the CLI authenticating fine and being refused
                // for usage, whatever words it chooses.
                let usage_limit = claude_usage_limit_window(message, &detail).or_else(|| {
                    claude_credential_refusal(&detail).then_some(UsageLimitWindowKind::Credential)
                });
                Ok(ClaudeUpdate::TurnFailed {
                    usage_limit,
                    detail,
                })
            }
            _ => Ok(ClaudeUpdate::None),
        }
    }

    /// True while tools requested by the parent model are still running; explains multi-minute
    /// stream silence during shell commands, gates, or subagents.
    pub fn awaits_tool_results(&self) -> bool {
        !self.awaited_tool_results.is_empty()
    }

    /// Forget every awaited result, as a turn the window ended without its
    /// `result` must.
    pub fn forget_tool_results(&mut self) {
        self.awaited_tool_results.clear();
    }

    fn track_tool_results(&mut self, message: &Value) {
        let blocks = |kind: &'static str| {
            message
                .pointer("/message/content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(move |block| block.get("type").and_then(Value::as_str) == Some(kind))
        };
        match message.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                for id in blocks("tool_use").filter_map(|block| block.get("id")?.as_str()) {
                    if self
                        .awaited_tool_results
                        .iter()
                        .any(|awaited| awaited == id)
                    {
                        continue;
                    }
                    if self.awaited_tool_results.len() >= MAX_AWAITED_CLAUDE_TOOL_RESULTS {
                        self.awaited_tool_results.pop_front();
                    }
                    self.awaited_tool_results.push_back(id.to_owned());
                }
            }
            Some("user") => {
                for id in
                    blocks("tool_result").filter_map(|block| block.get("tool_use_id")?.as_str())
                {
                    self.awaited_tool_results.retain(|awaited| awaited != id);
                }
            }
            // The model is asked again only once every tool use of its last
            // answer has a result, so a new call proves none is awaited —
            // even one whose result never reached this decoder.
            Some("stream_event")
                if message.pointer("/event/type").and_then(Value::as_str)
                    == Some("message_start") =>
            {
                self.awaited_tool_results.clear();
            }
            Some("result") => self.awaited_tool_results.clear(),
            _ => {}
        }
    }

    fn apply_stream_event(
        &mut self,
        message: &Value,
        chat: &mut ConversationCore,
    ) -> Result<ClaudeUpdate> {
        let event = message
            .pointer("/event")
            .context("Claude stream_event omitted event")?;
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                self.message_id = Some(required_json_string(event, "/message/id")?.to_owned());
                self.pending_text_items.clear();
                self.pending_thinking.clear();
                Ok(ClaudeUpdate::None)
            }
            Some("content_block_start")
                if event.pointer("/content_block/type").and_then(Value::as_str) == Some("text") =>
            {
                let item_id = self.item_id(required_json_index(event, "/index")?)?;
                self.pending_text_items.push_back(item_id);
                Ok(ClaudeUpdate::None)
            }
            Some("content_block_start")
                if event.pointer("/content_block/type").and_then(Value::as_str)
                    == Some("thinking") =>
            {
                let item_id = self.item_id(required_json_index(event, "/index")?)?;
                self.pending_thinking.push_back(StreamedThinking {
                    item_id,
                    text: String::new(),
                });
                Ok(ClaudeUpdate::None)
            }
            Some("content_block_delta")
                if event.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta") =>
            {
                let item_id = self.item_id(required_json_index(event, "/index")?)?;
                let delta = required_json_string(event, "/delta/text")?;
                ensure!(
                    chat.append_assistant_delta(&item_id, delta),
                    "Claude output could not be committed to the durable transcript"
                );
                Ok(ClaudeUpdate::Delta { bytes: delta.len() })
            }
            Some("content_block_delta")
                if event.pointer("/delta/type").and_then(Value::as_str)
                    == Some("thinking_delta") =>
            {
                self.apply_thinking_delta(event, chat)
            }
            _ => Ok(ClaudeUpdate::None),
        }
    }

    /// Grow the progress line one thinking block is streaming. A block of
    /// hidden reasoning streams only empty deltas and never shows anything.
    fn apply_thinking_delta(
        &mut self,
        event: &Value,
        chat: &mut ConversationCore,
    ) -> Result<ClaudeUpdate> {
        let delta = event
            .pointer("/delta/thinking")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if delta.is_empty() {
            return Ok(ClaudeUpdate::None);
        }
        let item_id = self.item_id(required_json_index(event, "/index")?)?;
        let position = match self
            .pending_thinking
            .iter()
            .position(|block| block.item_id == item_id)
        {
            Some(position) => position,
            None => {
                self.pending_thinking.push_back(StreamedThinking {
                    item_id,
                    text: String::new(),
                });
                self.pending_thinking.len() - 1
            }
        };
        let block = &mut self.pending_thinking[position];
        block.text.push_str(delta);
        let shown = block.text.trim();
        if shown.is_empty() {
            return Ok(ClaudeUpdate::None);
        }
        ensure!(
            chat.show_progress_line(&block.item_id, shown),
            "Claude output could not be committed to the durable transcript"
        );
        Ok(ClaudeUpdate::Output)
    }

    /// Reconciles streamed blocks with the final assistant message; text blocks match
    /// pending_text_items in FIFO arrival order.
    fn apply_assistant(&mut self, message: &Value, chat: &mut ConversationCore) -> Result<bool> {
        let message_id = required_json_string(message, "/message/id")?.to_owned();
        let content = message
            .pointer("/message/content")
            .and_then(Value::as_array)
            .context("Claude assistant message omitted message.content")?;
        let has_output = !content.is_empty();
        let blocks = content
            .iter()
            .filter_map(|block| match block.get("type").and_then(Value::as_str) {
                Some("text") => Some(
                    required_json_string(block, "/text")
                        .map(|text| CompletedBlock::Text(text.to_owned())),
                ),
                Some("thinking") => Some(Ok(CompletedBlock::Thinking(
                    block
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                ))),
                _ => None,
            })
            .collect::<Result<Vec<_>>>()?;
        for block in blocks {
            match block {
                CompletedBlock::Text(text) => {
                    let item_id = match self.pending_text_items.pop_front() {
                        Some(item_id) => item_id,
                        None => self.unstreamed_item_id(&message_id),
                    };
                    ensure!(
                        chat.complete_assistant_item(&item_id, &text),
                        "Claude output could not be committed to the durable transcript"
                    );
                }
                CompletedBlock::Thinking(text) => {
                    let text = text.trim();
                    let streamed = self.take_streamed_thinking(!text.is_empty());
                    if text.is_empty() {
                        // A completed block with no text is reasoning kept
                        // private. It never erases a line already shown.
                        continue;
                    }
                    let item_id = match streamed {
                        Some(block) => block.item_id,
                        None => self.unstreamed_item_id(&message_id),
                    };
                    ensure!(
                        chat.show_progress_line(&item_id, text),
                        "Claude output could not be committed to the durable transcript"
                    );
                }
            }
        }
        Ok(has_output)
    }

    /// Matches a completed thinking block to the oldest pending_thinking entry that showed text, or
    /// failing that (and for private blocks) to the oldest unshown entry.
    /// Prevents showing an update twice while still displaying blocks that streamed no deltas.
    fn take_streamed_thinking(&mut self, shown: bool) -> Option<StreamedThinking> {
        let position = shown
            .then(|| {
                self.pending_thinking
                    .iter()
                    .position(StreamedThinking::shown)
            })
            .flatten()
            .or_else(|| {
                self.pending_thinking
                    .iter()
                    .position(|block| !block.shown())
            })?;
        self.pending_thinking.remove(position)
    }

    fn unstreamed_item_id(&mut self, message_id: &str) -> String {
        self.unstreamed_items = self.unstreamed_items.saturating_add(1);
        format!("{message_id}#complete{}", self.unstreamed_items)
    }

    /// Applies the CLI's cumulative per-process total from a result message, replacing streamed
    /// calls ledger estimates (returns whether chat spend changed).
    /// See ClaudeProcessSpend for the per-turn growth rule and resumed-process first-result bound.
    fn charge_reported_cost(
        &mut self,
        message: &Value,
        chat: &mut ConversationCore,
    ) -> Result<bool> {
        let total = message
            .get("total_cost_usd")
            .and_then(Value::as_f64)
            .context("Claude result omitted its finite total_cost_usd")?;
        ensure!(
            total.is_finite() && total >= 0.0,
            "Claude result reported an invalid total_cost_usd"
        );
        let Some(spent) = self.spend.report(total, self.calls.usd()) else {
            return Ok(false);
        };
        self.calls.clear();
        Ok(chat.spend.add_claude_usd(spent))
    }

    /// Charges streamed calls since the last result when a process stops or dies mid-turn; clears
    /// the ledger so repeat calls are idempotent (returns whether chat spend changed).
    pub fn charge_unreported(&mut self, chat: &mut ConversationCore) -> bool {
        let spent = self.calls.usd();
        self.calls.clear();
        chat.spend.add_claude_usd(spent)
    }

    fn item_id(&self, index: u64) -> Result<String> {
        let message_id = self
            .message_id
            .as_deref()
            .context("Claude streamed content before announcing its message")?;
        Ok(format!("{message_id}#{index}"))
    }
}

//! Drives one Pi RPC process for one chat. Pi is the agent harness here: it
//! owns the model loop, its own file and shell tools, and the session's
//! streaming, while SeedDesk supplies the endpoint configuration, the durable
//! transcript and the turn lifecycle.

use super::{
    protocol::{PiCommand, PiResponse},
    stream::{PiStream, PiUpdate},
};
use crate::agents::{
    launch::{AgentLaunch, ProviderProcessLaunch},
    model::{AgentModel, Backend},
    process::AgentProcess,
};
use crate::workspace::ProviderFile;
use crate::{
    diagnostic_chat_ready, diagnostic_stream_delta, diagnostic_turn_completed,
    diagnostic_turn_failed, vm_bridge, ConversationCore, TurnOutcome,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{fs, os::fd::AsRawFd, path::Path};

pub struct PiClient {
    pub process: AgentProcess,
    pub stream: PiStream,
    pub model: AgentModel,
    /// The persistent Pi session identity. It is chosen from the chat identity
    /// (or the recorded session on resume), so restarts reopen the same Pi
    /// session instead of creating an unrelated one.
    pub session_id: String,
    pub ready: bool,
    pub turn_active: bool,
    /// Set when this window asked for the abort, so the settled run that
    /// follows is recorded as stopped rather than failed.
    aborted_by_mutator: bool,
    next_request_id: u64,
    pub(in crate::agents) prompt_request_id: Option<String>,
    pub(in crate::agents) pending_steer_request_id: Option<String>,
}

impl PiClient {
    pub(in crate::agents) fn start(
        executable: &Path,
        workspace: &crate::ChatWorkspace,
        chat_id: u64,
        build_access: &crate::BuildBrokerAccess,
        model: AgentModel,
        provider: ProviderProcessLaunch<'_>,
    ) -> Result<Self> {
        let ProviderProcessLaunch {
            lease: provider_lease,
            conversation: launch,
            native_questions: _,
            subagent_limit: _,
            tool_roles,
            coordinator_models,
            egress_socket,
        } = provider;
        if tool_roles.quarantine.is_some() {
            bail!("a Pi chat cannot run the Quarantine reviewer");
        }
        // The person configures their endpoint in Pi's own agent directory,
        // the way Pi does natively; SeedDesk only points the sandboxed Pi at
        // it and never re-states its address or key.
        let pi_dir = crate::agent_home_directory()?.join(".pi");
        let sessions_dir = pi_dir.join("sessions");
        fs::create_dir_all(&sessions_dir).with_context(|| {
            format!("create the Pi session directory {}", sessions_dir.display())
        })?;
        let session_id = match launch {
            AgentLaunch::Resume(session) => session.id.clone(),
            AgentLaunch::Start => workspace.identity.to_string(),
        };
        let state = crate::agents::ProviderState::prepare_at(workspace, model, &pi_dir, &pi_dir)?;
        // ProviderState mounts a fresh private directory at `pi_dir`; Pi's
        // endpoint, credentials and default model must be seeded there too.
        for name in ["models.json", "auth.json", "settings.json"] {
            let source = pi_dir.join(name);
            if source.exists() {
                fs::copy(&source, state.root.join(name)).with_context(|| {
                    format!("copy Pi {} into the chat's private provider state", name)
                })?;
            }
        }
        ensure!(
            state.root.join("models.json").is_file(),
            "Pi models.json not found at {}",
            pi_dir.join("models.json").display()
        );
        state.clear_parked_turn_files();
        let bridge = build_access.mcp_bridge(model, tool_roles, &coordinator_models);
        let mcp_config = serde_json::json!({
            "mcpServers": {
                vm_bridge::VM_MCP_SERVER_NAME: {
                    "command": bridge.command.clone(),
                    "args": bridge.arguments.clone(),
                    "env": bridge.environment.clone(),
                }
            }
        });
        seeddesk_atomic_file::write(
            state.root.join("mcp.json"),
            serde_json::to_vec_pretty(&mcp_config)?,
        )
        .with_context(|| "write Pi's MCP bridge configuration")?;
        let arguments = vec![
            "--mode".to_owned(),
            "rpc".to_owned(),
            "--session-dir".to_owned(),
            sessions_dir.to_string_lossy().into_owned(),
            "--session-id".to_owned(),
            session_id.clone(),
        ];
        let mut command = workspace.sandboxed_agent_command_with_provider_state_and_egress(
            executable,
            &arguments,
            chat_id,
            model,
            build_access,
            Some(provider_lease.file.as_raw_fd()),
            Some(&state),
            egress_socket
                .as_ref()
                .map(|handle| handle.socket_path.as_path()),
            &[ProviderFile {
                path: vm_bridge::BRIDGE_SECRETS_PATH,
                contents: &bridge.secrets_file(),
            }],
        )?;
        command.env("PI_CODING_AGENT_DIR", &pi_dir);
        let mut process =
            AgentProcess::start_with_provider_lease(command, Backend::Pi, provider_lease)
                .with_context(|| format!("start Pi {}", executable.display()))?;
        process.provider_state = Some(state);
        let mut client = Self {
            process,
            stream: PiStream::default(),
            model,
            session_id,
            ready: false,
            turn_active: false,
            aborted_by_mutator: false,
            next_request_id: 1,
            prompt_request_id: None,
            pending_steer_request_id: None,
        };
        let id = client.request_id();
        client
            .process
            .send(&serde_json::to_value(PiCommand::GetState { id })?)?;
        Ok(client)
    }

    pub fn submit(&mut self, text: &str, turn_epoch: u64) -> Result<u64> {
        if !self.ready {
            bail!("the Pi session is not ready");
        }
        if self.turn_active {
            bail!("Pi is already answering a message");
        }
        self.process.begin_turn(turn_epoch)?;
        let id = self.request_id();
        self.prompt_request_id = Some(id.clone());
        let command = serde_json::to_value(PiCommand::Prompt {
            id,
            message: text.to_owned(),
            streaming_behavior: None,
        })?;
        let delivery_id = match self.process.send_tracked(&command) {
            Ok(delivery_id) => delivery_id,
            Err(error) => {
                self.prompt_request_id = None;
                return Err(error);
            }
        };
        self.turn_active = true;
        Ok(delivery_id)
    }

    pub fn can_steer(&self) -> bool {
        self.ready && self.turn_active
    }

    /// Joins the message to the turn already running, delivered after the
    /// current assistant turn finishes its tool calls.
    pub fn steer(&mut self, text: &str) -> Result<u64> {
        if !self.ready {
            bail!("the Pi session is not ready");
        }
        if !self.turn_active {
            bail!("Pi is not answering a message");
        }
        let id = self.request_id();
        self.pending_steer_request_id = Some(id.clone());
        let command = serde_json::to_value(PiCommand::Prompt {
            id,
            message: text.to_owned(),
            streaming_behavior: Some("steer".to_owned()),
        })?;
        match self.process.send_tracked(&command) {
            Ok(delivery_id) => Ok(delivery_id),
            Err(error) => {
                self.pending_steer_request_id = None;
                Err(error)
            }
        }
    }

    /// Ends the run under way. The settled run that follows is recorded as
    /// stopped, not failed.
    pub fn cancel(&mut self) {
        self.aborted_by_mutator = true;
        let id = self.request_id();
        if let Ok(command) = serde_json::to_value(PiCommand::Abort { id }) {
            let _ = self.process.send(&command);
        }
    }

    pub fn handle_message(
        &mut self,
        message: Value,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
    ) -> Result<()> {
        chat.record_provider_activity(self.model, turn_epoch, &message)?;
        if message.get("type").and_then(Value::as_str) == Some("response") {
            let response: PiResponse =
                serde_json::from_value(message.clone()).context("read the Pi command response")?;
            if response.command_is("get_state") && response.success {
                let reported = response
                    .data
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                ensure!(
                    reported == self.session_id,
                    "Pi opened session {reported}, but this chat recorded {}",
                    self.session_id
                );
                if let Some(name) = response
                    .data
                    .get("model")
                    .and_then(|model| model.get("name"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        response
                            .data
                            .get("model")
                            .and_then(|model| model.get("id"))
                            .and_then(Value::as_str)
                    })
                    .filter(|name| !name.is_empty() && *name != "unknown")
                {
                    chat.show_progress_line("pi-model", &format!("Pi model: {name}"));
                }
                self.mark_ready(chat, chat_id)?;
                return Ok(());
            }
            if response.command_is("prompt") {
                let response_id = response.id.as_str();
                let is_steer = self.pending_steer_request_id.as_deref() == Some(response_id);
                let is_prompt = self.prompt_request_id.as_deref() == Some(response_id);
                if is_steer {
                    self.pending_steer_request_id = None;
                } else if is_prompt {
                    self.prompt_request_id = None;
                } else {
                    return Ok(());
                }
                if !response.success && !is_steer && self.turn_active {
                    let detail = response
                        .data
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Pi refused the message before accepting it")
                        .to_owned();
                    return self.fail_turn(chat, turn_epoch, chat_id, detail);
                }
                return Ok(());
            }
            return Ok(());
        }
        let update = self.stream.apply(&message, chat, turn_epoch)?;
        match update {
            PiUpdate::None => {}
            PiUpdate::Ready => self.mark_ready(chat, chat_id)?,
            PiUpdate::Delta { bytes } => {
                self.turn_active = true;
                if chat.resolve_usage_limit() {
                    chat.status = crate::ChatStatus::Streaming;
                }
                diagnostic_stream_delta(bytes, chat_id, Backend::Pi)?;
            }
            PiUpdate::Output => {
                self.turn_active = true;
                if chat.resolve_usage_limit() {
                    chat.status = crate::ChatStatus::Streaming;
                }
            }
            PiUpdate::TurnCompleted => {
                if !self.turn_active {
                    return Ok(());
                }
                chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                self.turn_active = false;
                self.aborted_by_mutator = false;
                chat.finish_turn_notices(turn_epoch, TurnOutcome::Completed);
                chat.completed_turns = chat.completed_turns.saturating_add(1);
                chat.status = match chat.usage_limit {
                    Some(wait) => wait.status(),
                    None => crate::ChatStatus::Ready,
                };
                diagnostic_turn_completed(chat.completed_turns, chat_id, Backend::Pi)?;
            }
            PiUpdate::TurnFailed { detail } => {
                if !self.turn_active {
                    return Ok(());
                }
                if self.aborted_by_mutator {
                    self.aborted_by_mutator = false;
                    self.turn_active = false;
                    chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                    chat.finish_turn_notices(turn_epoch, TurnOutcome::Stopped);
                    chat.status = crate::ChatStatus::Ready;
                    return Ok(());
                }
                self.fail_turn(chat, turn_epoch, chat_id, detail)?;
            }
        }
        Ok(())
    }

    fn mark_ready(&mut self, chat: &mut ConversationCore, chat_id: u64) -> Result<()> {
        if self.ready {
            return Ok(());
        }
        self.ready = true;
        chat.status = crate::ChatStatus::Ready;
        diagnostic_chat_ready(chat_id, Backend::Pi)
    }

    fn fail_turn(
        &mut self,
        chat: &mut ConversationCore,
        turn_epoch: u64,
        chat_id: u64,
        detail: String,
    ) -> Result<()> {
        self.turn_active = false;
        diagnostic_turn_failed(chat_id, Backend::Pi, &detail)?;
        chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
        chat.finish_turn_notices(turn_epoch, TurnOutcome::Failed);
        chat.status = match chat.usage_limit {
            Some(wait) => wait.status(),
            None => crate::ChatStatus::Ready,
        };
        Ok(())
    }

    fn request_id(&mut self) -> String {
        self.next_request_id += 1;
        format!("seeddesk-{}", self.next_request_id)
    }
}

impl PiResponse {
    fn command_is(&self, command: &str) -> bool {
        self.command == command
    }
}

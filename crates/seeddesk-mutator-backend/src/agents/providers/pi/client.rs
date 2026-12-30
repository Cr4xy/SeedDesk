//! Drives one Pi RPC process for one chat. Pi is the agent harness here: it
//! owns the model loop, its own file and shell tools, and the session's
//! streaming, while SeedDesk supplies the endpoint configuration, the durable
//! transcript and the turn lifecycle.

use super::{
    protocol::{pi_available_models, PiCommand, PiModel, PiResponse},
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
    diagnostic_turn_failed, is_progress_line, vm_bridge, ConversationCore, TurnOutcome,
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
    /// The model Pi currently uses, and the chat models it offers. Both come
    /// from Pi's own RPC so the Mutator shows what Pi itself can switch to.
    pub(in crate::agents) current_model: Option<PiModel>,
    pub(in crate::agents) available_models: Vec<PiModel>,
    /// The latest model switch this client asked Pi for. A refusal is shown
    /// only while that exact request is still the latest one.
    pending_model_request_id: Option<String>,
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
            initial_pi_model,
        } = provider;
        if tool_roles.quarantine.is_some() {
            bail!("a Pi chat cannot run the Quarantine reviewer");
        }
        // The person configures Pi natively in `~/.pi/agent`, so SeedDesk
        // mounts a private copy of that agent directory and points Pi at it.
        // `models.json`, `auth.json` and `settings.json` are independent Pi
        // choices: any may be absent, and a new session picks its default
        // model from `settings.json` itself.
        let pi_dir = crate::agent_home_directory()?.join(".pi").join("agent");
        let session_id = match launch {
            AgentLaunch::Resume(session) => session.id.clone(),
            AgentLaunch::Start => workspace.identity.to_string(),
        };
        let state = crate::agents::ProviderState::prepare_at(workspace, model, &pi_dir, &pi_dir)?;
        seed_pi_agent_state(&pi_dir, &state.root)?;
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
        let mut arguments = vec![
            "--mode".to_owned(),
            "rpc".to_owned(),
            "--session-dir".to_owned(),
            pi_dir.join("sessions").to_string_lossy().into_owned(),
            "--session-id".to_owned(),
            session_id.clone(),
        ];
        // A model chosen for a new chat in the New Chat or New App picker
        // overrides Pi's configured default for this first session only.
        if let Some(model) = initial_pi_model {
            arguments.push("--provider".to_owned());
            arguments.push(model.provider);
            arguments.push("--model".to_owned());
            arguments.push(model.id);
        }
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
            current_model: None,
            available_models: Vec::new(),
            pending_model_request_id: None,
            aborted_by_mutator: false,
            next_request_id: 1,
            prompt_request_id: None,
            pending_steer_request_id: None,
        };
        let id = client.request_id();
        client
            .process
            .send(&serde_json::to_value(PiCommand::GetState { id })?)?;
        let id = client.request_id();
        client
            .process
            .send(&serde_json::to_value(PiCommand::GetAvailableModels { id })?)?;
        Ok(client)
    }

    /// Ask Pi to switch the running conversation to one model it offers.
    pub fn request_model_switch(&mut self, provider: &str, model_id: &str) -> Result<()> {
        ensure!(self.ready, "the Pi session is not ready");
        ensure!(
            self.available_models
                .iter()
                .any(|model| model.provider == provider && model.id == model_id),
            "Pi does not offer {provider}/{model_id} in this chat"
        );
        let id = self.request_id();
        let command = serde_json::to_value(PiCommand::SetModel {
            id: id.clone(),
            provider: provider.to_owned(),
            model_id: model_id.to_owned(),
        })?;
        self.process.send(&command)?;
        self.pending_model_request_id = Some(id);
        Ok(())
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
                if let Some(model) = response.data.get("model").and_then(PiModel::from_value) {
                    self.current_model = Some(model.clone());
                    Self::show_pi_model_line(chat, format!("Pi model: {}", model.name), "state");
                } else if let Some(name) = response
                    .data
                    .get("model")
                    .and_then(|model| model.get("name"))
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty() && *name != "unknown")
                {
                    Self::show_pi_model_line(chat, format!("Pi model: {name}"), "state");
                }
                self.mark_ready(chat, chat_id)?;
                return Ok(());
            }
            if response.command_is("get_available_models") {
                if response.success {
                    self.available_models = pi_available_models(&response.data);
                }
                return Ok(());
            }
            if response.command_is("set_model") {
                let latest = self.pending_model_request_id.as_deref() == Some(response.id.as_str());
                if response.success {
                    if let Some(model) = PiModel::from_value(&response.data) {
                        self.current_model = Some(model.clone());
                        if latest {
                            let event = format!("switch-{}", response.id);
                            Self::show_pi_model_line(
                                chat,
                                format!("Pi model: {}", model.name),
                                &event,
                            );
                        }
                    }
                } else if latest {
                    let detail = response
                        .error
                        .as_deref()
                        .or_else(|| response.data.get("message").and_then(Value::as_str))
                        .unwrap_or("Pi refused the model change");
                    let event = format!("refused-{}", response.id);
                    Self::show_pi_model_line(
                        chat,
                        format!("Could not change Pi model: {detail}"),
                        &event,
                    );
                }
                if latest {
                    self.pending_model_request_id = None;
                }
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

    /// Records Pi's model line. Before the first message the conversation's
    /// starting line is updated in place; after it, every change appends a
    /// new line so earlier model choices remain in the transcript.
    fn show_pi_model_line(chat: &mut ConversationCore, text: String, event: &str) {
        if !chat.has_agent_input_ever {
            chat.show_progress_line("pi-model", &text);
            return;
        }
        if event == "state"
            && chat
                .messages
                .iter()
                .any(|message| is_progress_line(message) && message.text == text)
        {
            return;
        }
        let item = format!("pi-model:{event}:{}", chat.transcript_messages_total);
        chat.show_progress_line(&item, &text);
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

    #[cfg(test)]
    pub(crate) fn test_pi_client_with_models(
        model: AgentModel,
        current: PiModel,
        available: Vec<PiModel>,
    ) -> Self {
        let mut command = std::process::Command::new("/bin/sleep");
        command.arg("infinity");
        let process = AgentProcess::start(command, Backend::Pi).unwrap();
        Self {
            process,
            stream: PiStream::default(),
            model,
            session_id: "00000000-0000-0000-0000-000000000001".to_owned(),
            ready: true,
            turn_active: false,
            current_model: Some(current),
            available_models: available,
            pending_model_request_id: None,
            aborted_by_mutator: false,
            next_request_id: 1,
            prompt_request_id: None,
            pending_steer_request_id: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_set_current_model(&mut self, model: PiModel) {
        self.current_model = Some(model);
    }
}

impl PiResponse {
    fn command_is(&self, command: &str) -> bool {
        self.command == command
    }
}

/// Copies Pi's optional native agent configuration into this chat's private
/// agent directory and prepares its session directory. None of the config
/// files is required.
fn seed_pi_agent_state(source: &Path, root: &Path) -> Result<()> {
    for name in ["models.json", "auth.json", "settings.json"] {
        let destination = root.join(name);
        match fs::symlink_metadata(&destination) {
            Ok(metadata) if metadata.file_type().is_file() || metadata.file_type().is_symlink() => {
                fs::remove_file(&destination).with_context(|| {
                    format!("replace Pi {} in the chat's private agent state", name)
                })?;
            }
            Ok(_) => bail!("Pi {name} in the chat's private agent state is not a regular file"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect Pi {name} in the chat's private agent state")
                });
            }
        }
        let source = source.join(name);
        if source.is_file() {
            fs::copy(&source, &destination)
                .with_context(|| format!("copy Pi {} into the chat's private agent state", name))?;
        }
    }
    let sessions = root.join("sessions");
    fs::create_dir_all(&sessions)
        .with_context(|| format!("create the Pi session directory {}", sessions.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::model::ChatAgent;

    fn test_client() -> (PiClient, ConversationCore) {
        let model = AgentModel::ALL
            .into_iter()
            .find(|model| model.context_key() == "pi:seeddesk-local")
            .expect("Pi model is catalogued");
        let process =
            AgentProcess::start(std::process::Command::new("/bin/cat"), Backend::Pi).unwrap();
        let client = PiClient {
            process,
            stream: PiStream::default(),
            model,
            session_id: "00000000-0000-0000-0000-000000000001".to_owned(),
            ready: true,
            turn_active: false,
            current_model: None,
            available_models: Vec::new(),
            pending_model_request_id: None,
            aborted_by_mutator: false,
            next_request_id: 1,
            prompt_request_id: None,
            pending_steer_request_id: None,
        };
        let chat = ConversationCore::new(ChatAgent::chosen(model));
        (client, chat)
    }

    #[test]
    fn pi_model_list_and_switch_responses_update_the_snapshot_state() {
        let (mut client, mut chat) = test_client();
        let first = serde_json::json!({
            "id": "seeddesk-local-model",
            "provider": "seeddesk-local",
            "name": "First"
        });
        let second = serde_json::json!({
            "id": "seeddesk-local-model-two",
            "provider": "seeddesk-local",
            "name": "Second"
        });
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-1",
                    "type": "response",
                    "command": "get_available_models",
                    "success": true,
                    "data": {"models": [first, second]}
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(client.available_models.len(), 2);
        client.pending_model_request_id = Some("seeddesk-2".to_owned());
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-2",
                    "type": "response",
                    "command": "set_model",
                    "success": true,
                    "data": second
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(
            client.current_model.as_ref().unwrap().id,
            "seeddesk-local-model-two"
        );
        assert!(client.pending_model_request_id.is_none());
        assert!(chat
            .messages
            .iter()
            .any(|message| message.text.contains("Pi model: Second")));
    }

    #[test]
    fn a_refused_pi_model_switch_keeps_the_current_model_and_reports_why() {
        let (mut client, mut chat) = test_client();
        client.current_model = Some(PiModel {
            provider: "seeddesk-local".to_owned(),
            id: "seeddesk-local-model".to_owned(),
            name: "First".to_owned(),
        });
        client.pending_model_request_id = Some("seeddesk-3".to_owned());
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-3",
                    "type": "response",
                    "command": "set_model",
                    "success": false,
                    "error": "No API key for other/model"
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(client.current_model.as_ref().unwrap().name, "First");
        assert!(client.pending_model_request_id.is_none());
        assert!(chat.messages.iter().any(|message| message
            .text
            .contains("Could not change Pi model: No API key for other/model")));
    }

    #[test]
    fn a_pi_model_change_before_the_first_message_updates_the_starting_line_and_later_changes_append(
    ) {
        let (mut client, mut chat) = test_client();
        let first = serde_json::json!({
            "id": "seeddesk-local-model",
            "provider": "seeddesk-local",
            "name": "First"
        });
        let second = serde_json::json!({
            "id": "seeddesk-local-model-two",
            "provider": "seeddesk-local",
            "name": "Second"
        });
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-1",
                    "type": "response",
                    "command": "get_state",
                    "success": true,
                    "data": {
                        "sessionId": "00000000-0000-0000-0000-000000000001",
                        "model": first
                    }
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(
            chat.messages
                .iter()
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            ["Pi model: First"]
        );

        // Selecting a model before the first message changes the conversation's starting line.
        client.pending_model_request_id = Some("seeddesk-2".to_owned());
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-2",
                    "type": "response",
                    "command": "set_model",
                    "success": true,
                    "data": second
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(
            chat.messages
                .iter()
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            ["Pi model: Second"]
        );

        // Once the conversation has started, each later change adds its own model line and
        // leaves the earlier one untouched.
        chat.push_user_message("Hello");
        client.pending_model_request_id = Some("seeddesk-3".to_owned());
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-3",
                    "type": "response",
                    "command": "set_model",
                    "success": true,
                    "data": first
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(
            chat.messages
                .iter()
                .filter_map(|message| {
                    (is_progress_line(message) && message.text.starts_with("Pi model:"))
                        .then_some(message.text.as_str())
                })
                .collect::<Vec<_>>(),
            ["Pi model: Second", "Pi model: First"]
        );

        // A restart reporting the same current model does not duplicate or rewrite its line.
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-1",
                    "type": "response",
                    "command": "get_state",
                    "success": true,
                    "data": {
                        "sessionId": "00000000-0000-0000-0000-000000000001",
                        "model": first
                    }
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(
            chat.messages
                .iter()
                .filter(|message| is_progress_line(message))
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            ["Pi model: Second", "Pi model: First"]
        );
    }

    #[test]
    fn pi_config_files_are_optional_and_sessions_are_always_ready() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("agent");
        let root = temporary.path().join("private-agent");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&root).unwrap();

        seed_pi_agent_state(&source, &root).unwrap();
        assert!(root.join("sessions").is_dir());
        assert!(!root.join("models.json").exists());

        seeddesk_atomic_file::write(source.join("models.json"), b"{}\n").unwrap();
        seeddesk_atomic_file::write(source.join("settings.json"), b"{\"defaultModel\":\"m\"}\n")
            .unwrap();
        seed_pi_agent_state(&source, &root).unwrap();
        assert_eq!(fs::read(root.join("models.json")).unwrap(), b"{}\n");
        assert!(root.join("settings.json").is_file());
        assert!(!root.join("auth.json").exists());
    }
}

//! Shared fixtures, fake-client builders, and protocol frame helpers for
//! `agents/tests/*`.

use super::*;

pub(super) const TEST_CODEX_IDENTITY: &str = "44444444444444444444444444444444";

pub(super) fn chosen_chat(model: AgentModel) -> ConversationCore {
    ConversationCore::new(ChatAgent::chosen(model))
}

pub(super) fn codex_client(
    process: AgentProcess,
    thread_id: Option<&str>,
    turn_id: Option<&str>,
) -> CodexClient {
    let mut collaboration = CodexCollaborationState::default();
    if let Some(thread) = thread_id {
        collaboration.set_root_thread(thread);
    }
    CodexClient {
        quarantine: false,
        account: None,
        process,
        questions: Default::default(),
        thread_id: thread_id.map(str::to_owned),
        resumed_thread_id: None,
        turn_id: turn_id.map(str::to_owned),
        turn_request_id: None,
        outstanding_steers: BTreeMap::new(),
        next_request_id: 20,
        turn_active: turn_id.is_some(),
        collaboration,
        project_root: PathBuf::from("/tmp"),
        instructions: crate::agents::MUTATOR_DEVELOPER_INSTRUCTIONS.to_owned(),
        model: AgentModel::CodexSol,
    }
}

#[track_caller]
pub(super) fn codex_cat_client(thread_id: Option<&str>, turn_id: Option<&str>) -> CodexClient {
    let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Codex).unwrap();
    codex_client(process, thread_id, turn_id)
}

#[track_caller]
pub(super) fn codex_handle(client: &mut CodexClient, chat: &mut ConversationCore, value: Value) {
    client.handle_message(value, chat, 1, 1).unwrap();
}

pub(super) fn codex_init_ok() -> Value {
    json!({"id": INITIALIZE_REQUEST_ID, "result": {}})
}

pub(super) fn codex_resumed(thread: &str) -> Value {
    json!({"id": THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": thread}}})
}

pub(super) fn codex_turn_started(thread: &str, turn_id: &str) -> Value {
    json!({
        "method": "turn/started",
        "params": {"threadId": thread, "turn": {"id": turn_id}}
    })
}

pub(super) fn codex_turn_completed(
    thread: &str,
    turn_id: Option<&str>,
    status: &str,
    error: Option<&str>,
) -> Value {
    let mut turn = serde_json::Map::new();
    if let Some(id) = turn_id {
        turn.insert("id".to_owned(), json!(id));
    }
    turn.insert("status".to_owned(), json!(status));
    if let Some(message) = error {
        turn.insert("error".to_owned(), json!({"message": message}));
    }
    json!({
        "method": "turn/completed",
        "params": {"threadId": thread, "turn": Value::Object(turn)}
    })
}

pub(super) fn codex_token_usage(
    thread: &str,
    input: u64,
    output: u64,
    last_input: Option<u64>,
) -> Value {
    let mut usage = serde_json::Map::new();
    usage.insert(
        "total".to_owned(),
        json!({"inputTokens": input, "cachedInputTokens": 0, "outputTokens": output}),
    );
    if let Some(last) = last_input {
        usage.insert(
            "last".to_owned(),
            json!({"inputTokens": last, "cachedInputTokens": 0, "outputTokens": 0}),
        );
    }
    json!({
        "method": "thread/tokenUsage/updated",
        "params": {"threadId": thread, "tokenUsage": Value::Object(usage)}
    })
}

#[track_caller]
pub(super) fn codex_next_frame(client: &CodexClient) -> Value {
    let deadline = test_deadline(Duration::from_secs(5));
    loop {
        match client
            .process
            .events
            .recv_timeout(deadline.saturating_duration_since(seeddesk_test_seal::hang_guard::now()))
            .unwrap()
        {
            AgentEvent::Message { bytes, .. } => return serde_json::from_slice(&bytes).unwrap(),
            AgentEvent::InputWritten { .. } => {}
            _ => panic!("the account test expected an app-server frame"),
        }
    }
}

#[track_caller]
pub(super) fn codex_init_and_next_frame(
    client: &mut CodexClient,
    chat: &mut ConversationCore,
) -> Value {
    codex_handle(client, chat, codex_init_ok());
    assert_eq!(codex_next_frame(client)["method"], "initialized");
    codex_next_frame(client)
}

pub(super) struct CodexAccountRig {
    pub temporary: tempfile::TempDir,
    pub store: ChatStore,
    pub accounts: crate::AccountsStore,
    pub selected: crate::ProviderAccount,
    pub identity: String,
}

impl CodexAccountRig {
    #[track_caller]
    pub fn new() -> Self {
        let (temporary, store) = test_chat_store();
        let accounts = crate::AccountsStore::at(
            crate::AccountProvider::Codex,
            temporary.path().join("codex"),
        );
        let selected = accounts.read().unwrap().accounts.remove(0);
        Self {
            temporary,
            store,
            accounts,
            selected,
            identity: TEST_CODEX_IDENTITY.to_owned(),
        }
    }

    pub fn default_binding(&self, thread: &str) -> crate::CodexSessionBinding {
        crate::CodexSessionBinding {
            account: "default".into(),
            thread: thread.into(),
            ..Default::default()
        }
    }

    pub fn rollout_path(&self, name: &str) -> PathBuf {
        self.accounts.default_home.join("sessions").join(name)
    }

    pub fn binding_path(&self) -> PathBuf {
        crate::CodexSessionContext::path(&self.store, &self.identity, AgentModel::CodexSol)
    }

    pub fn context(&self, binding: crate::CodexSessionBinding) -> crate::CodexSessionContext {
        crate::CodexSessionContext::for_test(
            self.store.clone(),
            self.identity.clone(),
            self.accounts.clone(),
            self.selected.clone(),
            binding,
        )
    }

    pub fn managed_context(
        &self,
        binding: crate::CodexSessionBinding,
    ) -> crate::CodexSessionContext {
        let mut context = self.context(binding);
        context.managed_accounts = true;
        context
    }
}

#[track_caller]
pub(super) fn install_codex_runner(
    runtime: &mut ChatHostRuntime,
    thread: &str,
    turn_id: Option<&str>,
    origin: Instant,
) -> super::super::events::AgentEventSender {
    let identity = runtime.host.session.workspace.identity.clone();
    let mut process = AgentProcess::start(Command::new("/bin/cat"), Backend::Codex).unwrap();
    let (events, receiver) = agent_event_channel();
    process.events = receiver;
    let mut client = codex_client(process, Some(thread), turn_id);
    client.project_root = runtime.host.session.workspace.path.clone();
    runtime.host.session.runner = Some(AgentRunner {
        egress_proxy: None,
        identity: AgentIdentity::of_chat(runtime.core.agent, &identity)
            .unwrap()
            .unwrap(),
        client: AgentClient::Codex(client),
        stream_ended: false,
        session_recorded: true,
        session_problem_reported: false,
        pending: VecDeque::new(),
        pending_event: None,
        delivery_in_flight: None,
        turn_epoch: 7,
        last_turn_activity_at: Some(origin),
        last_protocol_evidence_at: None,
        latest_status_evidence_at: None,
    });
    events
}

#[track_caller]
pub(super) fn claude_client() -> ClaudeClient {
    ClaudeClient {
        account: None,
        process: AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap(),
        stream: ClaudeStream::default(),
        session_id: "conversation".to_owned(),
        model: AgentModel::ClaudeOpus,
        resumed: false,
        ready: true,
        turn_active: true,
        awaiting_command: None,
        lifecycle_correlated: false,
        stop_task_serial: 0,
    }
}

#[track_caller]
pub(super) fn claude_handle(client: &mut ClaudeClient, chat: &mut ConversationCore, value: Value) {
    client.handle_message(value, chat, 7, 1).unwrap();
}

pub(super) fn test_agent_input(capacity: usize) -> (AgentInput, mpsc::Receiver<AgentWrite>) {
    let (sender, receiver) = mpsc::sync_channel(capacity);
    (
        AgentInput {
            writes: sender,
            pending_fence: None,
            next_delivery_id: 1,
        },
        receiver,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn created_record_for(
    uuid: &str,
    chat: u64,
    agent: ChatAgent,
    branch: &str,
    worktree: PathBuf,
    base_branch: &str,
    base_oid: &str,
    workspace_deferred: bool,
    created_unix_ms: u64,
) -> TranscriptRecord {
    TranscriptRecord::Created {
        schema: CHAT_LOG_SCHEMA,
        uuid: uuid.to_owned(),
        chat,
        agent: Some(agent),
        backend: None,
        model: None,
        branch: branch.to_owned(),
        worktree,
        base_branch: base_branch.to_owned(),
        base_oid: base_oid.to_owned(),
        workspace_deferred,
        worktrees_on_demand: false,
        created_unix_ms,
        repair: None,
        duplicated_from: None,
        duplicated_messages: None,
        duplicate_request_id: None,
    }
}

pub(super) fn sh_command(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    command
}

#[track_caller]
pub(super) fn spawn_sh_group(script: &str) -> std::process::Child {
    let mut command = sh_command(script);
    command.process_group(0).spawn().unwrap()
}

use super::claude_session::{
    account_switch_history_prompt, replace_recovered_session, review_account,
};
use super::*;
use crate::{AgentLaunch, AgentSession, ChatStore, ChatWorkspace, ConversationCore};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CodexSessionBinding {
    /// Distinguishes a first-start retry from a fresh chat; native import never falls back to the
    /// public Mutator transcript.
    #[serde(default)]
    pub terminal_fork: Option<crate::agents::codex_fork::Fork>,
    pub account: String,
    /// Profile where private native state is mounted; Codex paginated history embeds absolute
    /// paths, so this must stay fixed across login switches.
    #[serde(default)]
    pub history_account: Option<String>,
    pub thread: String,
    pub rollout: Option<PathBuf>,
    /// Fallback to Codex's thread index after it relocates a paginated rollout file and refuses the
    /// recorded path.
    #[serde(default)]
    pub resume_by_thread_id: bool,
    /// Retained until the first successful turn under the destination login.
    pub native_from_account: Option<String>,
    pub fallback_requested: bool,
    #[serde(default)]
    pub automatic_fallback_cancelled: bool,
    pub fallback_from_thread: Option<String>,
    pub needs_history: bool,
    pub prior_spend: f64,
    #[serde(default)]
    pub quota_failure: Option<(String, u64)>,
    /// Bounds automatic login-reload retries to one per user turn across host restarts and account
    /// switches.
    #[serde(default)]
    pub login_recovery: Option<String>,
    #[serde(default)]
    pub login_recovery_user_item: Option<String>,
    /// Bounds automatic hardware-key refusal continuations to one per refusal run and prevents
    /// replay double-queuing.
    #[serde(default)]
    pub hardware_key_continuation: Option<String>,
    #[serde(default)]
    pub hardware_key_user_item: Option<String>,
}

pub const CODEX_LOGIN_CHANGED_ERROR: &str = "Your access token could not be refreshed because you have since logged out or signed in to another account. Please sign in again.";

/// Codex's Daybreak Blue refusal when the session lacks hardware-key authentication; tests send the
/// full text while [`is_codex_hardware_key_refusal`] matches only its distinctive clause.
#[cfg(any(test, feature = "test-support"))]
pub const CODEX_HARDWARE_KEY_REFUSAL: &str = "You’re approved for Daybreak Blue, but this response cannot be shown as this session was not authenticated with one of your authorized hardware keys. Please re-authenticate with your hardware key and try your request again.";

/// Whether `detail` is Daybreak Blue's hardware-key refusal. Only its
/// distinctive clause is compared, so a reworded greeting or closing
/// sentence still counts.
pub fn is_codex_hardware_key_refusal(detail: &str) -> bool {
    detail.contains("not authenticated with one of your authorized hardware keys")
}

fn last_user_item(core: &ConversationCore) -> Option<&String> {
    core.messages
        .iter()
        .rev()
        .find(|message| message.speaker == crate::Speaker::User)
        .and_then(|message| message.item_id.as_ref())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodexAccountRecovery {
    ReloadLogin,
    RebuildHistory,
    /// Refusal ends only that turn while the process and its subagents keep running, so continue in
    /// place.
    ContinueAfterHardwareKey,
}

impl CodexAccountRecovery {
    pub fn replaces_process(self) -> bool {
        !matches!(self, Self::ContinueAfterHardwareKey)
    }
}

impl CodexSessionBinding {
    fn history_account<'a>(&'a self, selected: &'a ProviderAccount) -> &'a str {
        self.history_account.as_deref().unwrap_or(
            if self.thread.is_empty() || self.account.is_empty() {
                &selected.id
            } else {
                &self.account
            },
        )
    }

    fn for_launch(path: &Path, legacy_path: &Path, launch: AgentLaunch<'_>) -> Result<Self> {
        let read = || -> Result<Self> {
            if let Some(saved) = read_private_json(path)? {
                return Ok(saved);
            }
            Ok(read_private_json(legacy_path)?.unwrap_or_default())
        };
        match launch {
            AgentLaunch::Start => {
                let saved = read()?;
                Ok(if saved.terminal_fork.is_some() {
                    saved
                } else {
                    Self::default()
                })
            }
            AgentLaunch::Resume(_) => read(),
        }
    }
}

pub struct CodexSessionContext {
    /// Process-local handshake. A restart recovers by native child identity.
    pub(crate) pending_goal_check: Option<serde_json::Value>,
    pub(crate) fork_request_sent: bool,
    /// Read only from this chat's private native manifest.
    pub terminal_goal: Option<crate::agents::codex_fork::NativeGoal>,
    /// Per-process bounded pagination while rebuilding only staged history.
    pub fork_index_cursors: std::collections::BTreeSet<String>,
    pub accounts: AccountsStore,
    pub selected: ProviderAccount,
    /// The selected login and configuration, independent of native history.
    pub home: PathBuf,
    pub history_home: PathBuf,
    private_home: Option<PathBuf>,
    pub binding: CodexSessionBinding,
    pub managed_accounts: bool,
    review: bool,
    /// In-memory per-process flag; a replacement host loading the durable binding must be allowed
    /// to retry the login.
    pub recovery_requested: Option<CodexAccountRecovery>,
    store: ChatStore,
    path: PathBuf,
    identity: String,
    model: AgentModel,
}

impl CodexSessionContext {
    pub fn prepare(
        workspace: &ChatWorkspace,
        model: AgentModel,
        launch: AgentLaunch<'_>,
    ) -> Result<Self> {
        let accounts = AccountsStore::discover(AccountProvider::Codex)?;
        let store = ChatStore::open(&workspace.canonical_root)?;
        Self::prepare_in(accounts, store, &workspace.identity, model, launch)
    }

    fn prepare_in(
        accounts: AccountsStore,
        store: ChatStore,
        identity: &str,
        model: AgentModel,
        launch: AgentLaunch<'_>,
    ) -> Result<Self> {
        let managed_accounts = accounts.is_configured();
        let registry = accounts.read()?;
        let path = Self::path(&store, identity, model);
        let legacy_path = Self::legacy_path(&store, identity, model);
        let mut binding = CodexSessionBinding::for_launch(&path, &legacy_path, launch)?;
        ensure!(
            binding.prior_spend.is_finite() && binding.prior_spend >= 0.0,
            "The saved Codex conversation has an invalid usage total"
        );
        ensure!(
            binding
                .login_recovery
                .as_deref()
                .is_none_or(|id| uuid::Uuid::parse_str(id).is_ok())
                && binding
                    .login_recovery_user_item
                    .as_ref()
                    .is_none_or(|item| item.len() <= 1024),
            "The saved Codex login recovery is invalid"
        );
        let recovered = binding
            .terminal_fork
            .as_ref()
            .and_then(|_| (!binding.thread.is_empty()).then(|| binding.thread.clone()));
        let recorded = match launch {
            AgentLaunch::Start => recovered.as_ref(),
            AgentLaunch::Resume(session) => Some(&session.id),
        };
        if let Some(recorded) = recorded {
            if binding.thread.is_empty() {
                binding.thread = recorded.clone();
                binding.account = DEFAULT_ACCOUNT.into();
            }
            ensure!(
                &binding.thread == recorded
                    || binding.fallback_from_thread.as_ref() == Some(recorded),
                "The Codex account record does not match this conversation"
            );
        }
        let now = now_unix_ms();
        let review = store.is_quarantined_or_unreadable(identity);
        let selected = if review && recorded.is_some() {
            review_account("Codex", &registry, &binding.account, model, now)?.clone()
        } else {
            // On login-replaced recovery, reload the same account slot even if old quota readings
            // favor another profile; if that slot was since removed, place the chat normally.
            let reload_slot = recorded.is_some()
                && binding.login_recovery.is_some()
                && binding.quota_failure.is_none();
            // A conversation started afresh begins on the account its opening
            // chose for this model, as a resumed one stays on its own.
            let chosen = start_account_choice(&store, identity, model, launch);
            let previous = recorded
                .map(|_| binding.account.as_str())
                .or(chosen.as_deref());
            match registry.account(&binding.account) {
                Some(account) if reload_slot && account.enabled && account.admits_model(model, now) => Some(account),
                _ => registry.for_conversation(previous, model, now),
            }
            .with_context(|| if model.codex_access_program().is_some() {
                format!("This chat needs a Codex account with confirmed Daybreak Blue access to {}. Check the account's access in Settings and try again; this chat will keep its model and Daybreak Blue requirement.", model.id())
            } else {
                format!("Add or enable a Codex account with access to {} in Settings before starting a chat", model.label())
            })?
            .clone()
        };
        if recorded.is_some() && binding.account != selected.id && !binding.fallback_requested {
            binding.native_from_account = Some(binding.account.clone());
        }
        if recorded.is_some()
            && binding.rollout.is_none()
            && !binding.fallback_requested
            && (managed_accounts || binding.native_from_account.is_some())
        {
            binding.rollout =
                find_codex_rollout(&accounts.profile(&binding.account)?, &binding.thread)?;
        }
        let home = accounts.profile(&selected.id)?;
        let history_account = binding.history_account(&selected).to_owned();
        let history_home = accounts.profile(&history_account)?;
        binding.history_account = Some(history_account);
        Ok(Self {
            pending_goal_check: None,
            fork_request_sent: false,
            terminal_goal: None,
            fork_index_cursors: Default::default(),
            accounts,
            selected,
            home,
            history_home,
            private_home: None,
            binding,
            managed_accounts,
            review,
            recovery_requested: None,
            store,
            path,
            identity: identity.into(),
            model,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(
        store: ChatStore,
        identity: String,
        accounts: AccountsStore,
        selected: ProviderAccount,
        mut binding: CodexSessionBinding,
    ) -> Self {
        let model = AgentModel::CodexSol;
        let review = store.is_quarantined_or_unreadable(&identity);
        let history_account = binding.history_account(&selected).to_owned();
        let history_home = accounts.profile(&history_account).unwrap();
        binding.history_account = Some(history_account);
        Self {
            pending_goal_check: None,
            fork_request_sent: false,
            terminal_goal: None,
            fork_index_cursors: Default::default(),
            path: Self::path(&store, &identity, model),
            home: accounts.profile(&selected.id).unwrap(),
            history_home,
            private_home: None,
            managed_accounts: accounts.is_configured(),
            review,
            accounts,
            selected,
            binding,
            recovery_requested: None,
            store,
            identity,
            model,
        }
    }

    pub fn path(store: &ChatStore, identity: &str, model: AgentModel) -> PathBuf {
        store.directory.join(format!(
            "{identity}.codex-account-{}.json",
            model.context_key()
        ))
    }

    pub fn legacy_path(store: &ChatStore, identity: &str, model: AgentModel) -> PathBuf {
        store
            .directory
            .join(format!("{identity}.codex-account-{}.json", model.id()))
    }

    pub fn isolate_native_state(&mut self, state: &crate::agents::ProviderState) -> Result<()> {
        if self.binding.terminal_fork.is_none() && self.binding.thread.is_empty() {
            self.binding.terminal_fork = crate::agents::codex_fork::staged(&state.root)?;
        }
        if let Some(fork) = self.pending_terminal_fork() {
            ensure!(crate::agents::codex_fork::staged(&state.root)?.as_ref() == Some(fork),
                "This chat's staged Codex history is missing or changed; refusing to start without its native conversation");
            let created = crate::agents::codex_fork::recover_created(&state.root, fork)?;
            self.terminal_goal = crate::agents::codex_fork::staged_goal(&state.root)?;
            self.binding.account = self.selected.id.clone();
            // Persist the mount before adopting a recovered child so an intervening restart
            // rediscovers and re-verifies it.
            self.persist()?;
            if let Some((thread, path)) = created {
                self.binding.thread = thread;
                self.binding.rollout = Some(path);
            }
        }
        if !self.binding.thread.is_empty() && self.binding.rollout.is_none() {
            self.binding.rollout = find_codex_rollout(
                &self.accounts.profile(&self.binding.account)?,
                &self.binding.thread,
            )?;
        }
        if let Some(source) = &self.binding.rollout {
            if !source.starts_with(&state.root) {
                let original = self.accounts.profile(&self.binding.account)?;
                let relative = source
                    .strip_prefix(&original)
                    .context("native Codex conversation lies outside its recorded account")?;
                self.binding.rollout = Some(state.import_file(source, relative)?);
            }
        }
        self.private_home = Some(state.root.clone());
        Ok(())
    }

    pub fn stage_terminal_fork(
        store: &ChatStore,
        identity: &str,
        model: AgentModel,
        fork: &crate::agents::codex_fork::Fork,
    ) -> Result<()> {
        let path = Self::path(store, identity, model);
        let binding = CodexSessionBinding {
            terminal_fork: Some(fork.clone()),
            ..Default::default()
        };
        store.replace_sidecar(&path, &serde_json::to_vec(&binding)?)
    }

    pub fn pending_terminal_fork(&self) -> Option<&crate::agents::codex_fork::Fork> {
        self.binding
            .terminal_fork
            .as_ref()
            .filter(|_| self.binding.thread.is_empty())
    }

    pub fn sandbox_fork_path(&self) -> Option<PathBuf> {
        self.pending_terminal_fork()
            .map(|fork| self.history_home.join(&fork.path))
    }

    /// The recorded conversation file as the sandboxed Codex names it. The
    /// record keeps the private store's host path, which the sandbox hides;
    /// that store is mounted at the account's profile, where Codex reads it.
    pub fn sandbox_rollout(&self) -> Option<PathBuf> {
        let rollout = self.binding.rollout.as_ref()?;
        Some(
            self.private_home
                .as_ref()
                .and_then(|private| rollout.strip_prefix(private).ok())
                .map_or_else(
                    || rollout.clone(),
                    |relative| self.history_home.join(relative),
                ),
        )
    }

    pub fn resume_thread(&self) -> Option<String> {
        (!self.binding.fallback_requested && !self.binding.thread.is_empty())
            .then(|| self.binding.thread.clone())
    }

    /// Recheck before every new turn and question reply. A saved native
    /// session or refreshed login never bypasses the account/program fence.
    pub fn require_access(&self) -> Result<()> {
        if self.model.codex_access_program().is_none() {
            return Ok(());
        }
        let accounts = self.accounts.read()?;
        let account = if self.review {
            review_account(
                "Codex",
                &accounts,
                &self.selected.id,
                self.model,
                now_unix_ms(),
            )?
        } else {
            let Some(account) = accounts.account(&self.selected.id) else {
                bail!(
                    "This chat's Codex account is no longer listed, for example because it now uses the CLI login. Press Stop on this chat and write to it: it starts again on a listed account with Daybreak Blue access to {}, keeping its model and conversation.",
                    self.model.id()
                );
            };
            ensure!(
                account.enabled && account.admits_model(self.model, now_unix_ms()),
                "This chat is paused because Daybreak Blue access to {} could not be confirmed for its Codex account. Check the account in Settings and try again. The chat will keep its model and Daybreak Blue requirement.",
                self.model.id()
            );
            account
        };
        ensure!(
            account.identity == self.selected.identity,
            "This chat is paused because Daybreak Blue access to {} could not be confirmed for its Codex account. Check the account in Settings and try again. The chat will keep its model and Daybreak Blue requirement.",
            self.model.id()
        );
        Ok(())
    }

    pub fn uses_native_path(&self) -> bool {
        self.private_home.is_some()
            || self.managed_accounts
            || self.binding.native_from_account.is_some()
    }

    pub fn retry_stale_resume_path(&mut self, detail: &str) -> Result<bool> {
        if self.binding.resume_by_thread_id
            || self.sandbox_rollout().is_none()
            || !detail.starts_with(&format!(
                "cannot resume paginated thread {} with stale path: ",
                self.binding.thread
            ))
            || !detail.ends_with("; omit path and resume by thread id")
        {
            return Ok(false);
        }
        // This is a refusal before any turn starts. Retry the same native
        // conversation once, without reconstructing or replaying its history.
        self.binding.resume_by_thread_id = true;
        self.persist()?;
        Ok(true)
    }

    pub fn persist(&self) -> Result<()> {
        self.store
            .replace_sidecar(&self.path, &serde_json::to_vec(&self.binding)?)
    }

    pub fn ready(&mut self, thread: &str, rollout: Option<&str>) -> Result<()> {
        if self.binding.fallback_requested {
            self.binding.fallback_from_thread = Some(self.binding.thread.clone());
            self.binding.fallback_requested = false;
            self.binding.needs_history = true;
            self.binding.rollout = None;
            self.binding.resume_by_thread_id = false;
            self.binding.native_from_account = None;
        }
        self.binding.thread = thread.into();
        self.binding.account = self.selected.id.clone();
        if let Some(rollout) = rollout {
            let mut path = PathBuf::from(rollout);
            if self.binding.terminal_fork.is_some() {
                let relative = path
                    .strip_prefix(&self.history_home)
                    .context("Codex returned a fork outside this chat's private history mount")?;
                crate::agents::codex_fork::relative_path(relative)?;
                ensure!(
                    relative
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(&format!("{thread}.jsonl"))),
                    "Codex returned a history file for a different fork identity"
                );
            }
            if let Some(private) = &self.private_home {
                if let Ok(relative) = path.strip_prefix(&self.history_home) {
                    path = private.join(relative);
                }
            }
            ensure!(
                path.is_absolute()
                    && path.components().all(|part| !matches!(
                        part,
                        std::path::Component::ParentDir | std::path::Component::CurDir
                    ))
                    && (path.starts_with(&self.accounts.default_home)
                        || self
                            .private_home
                            .as_ref()
                            .is_some_and(|home| path.starts_with(home))),
                "Codex returned a conversation file outside its state directory"
            );
            self.binding.rollout = Some(path);
        }
        self.persist()
    }

    pub fn request_recovery(&mut self, detail: &str, core: &ConversationCore) -> Result<bool> {
        if is_codex_hardware_key_refusal(detail) {
            return self.request_hardware_key_continuation(core);
        }
        if detail != CODEX_LOGIN_CHANGED_ERROR || core.quarantine_review {
            return self.request_fallback(detail, core);
        }
        let user_item = last_user_item(core);
        // A deliberate later message can retry after another sign-in. System
        // continuations and a missing/truncated user prefix cannot rearm this
        // budget, including after a host restart.
        let new_user_message =
            user_item.is_some() && user_item != self.binding.login_recovery_user_item.as_ref();
        if self.binding.login_recovery.is_some()
            && (self.recovery_requested.is_some() || !new_user_message)
        {
            return Ok(self.recovery_requested == Some(CodexAccountRecovery::ReloadLogin));
        }
        self.binding.login_recovery = Some(uuid::Uuid::new_v4().to_string());
        self.binding.login_recovery_user_item = user_item.cloned();
        // Only a subsequent quota failure belongs to the reloaded login.
        self.binding.quota_failure = None;
        self.binding.account = self.selected.id.clone();
        self.binding.native_from_account = Some(self.selected.id.clone());
        self.binding.automatic_fallback_cancelled = false;
        self.persist()?;
        self.recovery_requested = Some(CodexAccountRecovery::ReloadLogin);
        Ok(true)
    }

    /// Requests one in-place continuation per run of Daybreak Blue hardware-key refusals; a refused
    /// continuation halts until a turn succeeds or the user sends a new message so unauthenticated
    /// sessions cannot loop.
    fn request_hardware_key_continuation(&mut self, core: &ConversationCore) -> Result<bool> {
        if let Some(requested) = self.recovery_requested {
            return Ok(requested == CodexAccountRecovery::ContinueAfterHardwareKey);
        }
        let user_item = last_user_item(core);
        if self.binding.hardware_key_continuation.is_some()
            && self.binding.hardware_key_user_item.as_ref() == user_item
        {
            return Ok(false);
        }
        self.binding.hardware_key_continuation = Some(uuid::Uuid::new_v4().to_string());
        self.binding.hardware_key_user_item = user_item.cloned();
        self.persist()?;
        self.recovery_requested = Some(CodexAccountRecovery::ContinueAfterHardwareKey);
        Ok(true)
    }

    /// Formats transcript text for a failed turn after [`Self::request_recovery`] has run: for
    /// Daybreak Blue hardware-key refusals, explains the automatic retry or, if that was also
    /// refused, how to re-sign in.
    pub fn turn_failure_text(&self, detail: &str) -> Option<String> {
        if !is_codex_hardware_key_refusal(detail) {
            return None;
        }
        if self.recovery_requested == Some(CodexAccountRecovery::ContinueAfterHardwareKey) {
            return Some("Daybreak Blue held back this reply because this chat's Codex sign-in was not made with the security key you set up for Daybreak. It does this mostly for security-related answers, so Mutator asked the agent to continue; anything it started in the background keeps running.".to_owned());
        }
        let sign_in = if self.selected.id == DEFAULT_ACCOUNT {
            "In a terminal, run codex login and open the address it shows in a private browser window.".to_owned()
        } else {
            format!(
                "Press Sign in again on {} under Settings → Codex accounts and open the sign-in page in a private browser window.",
                self.selected.display_name()
            )
        };
        Some(format!("Daybreak Blue held back this reply again because this chat's Codex sign-in was not made with the security key you set up for Daybreak. A passkey does not count. {sign_in} When the page offers a passkey, choose Try another way, then Security key, and use the key you set up for Daybreak. Then press Stop on this chat and write to it: the agent starts again with the new sign-in and takes up the conversation."))
    }

    pub fn request_fallback(&mut self, detail: &str, core: &ConversationCore) -> Result<bool> {
        if self.binding.terminal_fork.is_some() {
            return Ok(false);
        }
        if self.binding.native_from_account.is_none() || !native_codex_resume_rejection(detail) {
            return Ok(false);
        }
        if !self.binding.fallback_requested {
            self.binding.account = self.selected.id.clone();
            self.binding.fallback_requested = true;
            self.binding.automatic_fallback_cancelled = false;
            self.binding.prior_spend = core
                .spend
                .codex_usd
                .get(self.model.context_key())
                .copied()
                .unwrap_or(0.0);
            self.persist()?;
        }
        self.recovery_requested = Some(CodexAccountRecovery::RebuildHistory);
        Ok(true)
    }

    pub fn note_quota_failure(&mut self, observed: u64) -> Result<()> {
        self.binding.quota_failure = Some((self.selected.id.clone(), observed));
        self.persist()?;
        if self.managed_accounts {
            self.accounts
                .note_exhausted(&self.selected.id, self.model, observed)?;
        }
        Ok(())
    }

    pub fn cancel_automatic_fallback(&mut self) -> Result<()> {
        if (self.binding.fallback_requested || self.binding.login_recovery.is_some())
            && !self.binding.automatic_fallback_cancelled
        {
            self.binding.automatic_fallback_cancelled = true;
            self.persist()?;
        }
        Ok(())
    }

    pub fn confirmed_turn(&mut self) -> Result<()> {
        let login_recovered = self.binding.login_recovery.take().is_some();
        let hardware_key_continued = self.binding.hardware_key_continuation.take().is_some();
        self.binding.hardware_key_user_item = None;
        if self.binding.native_from_account.take().is_some()
            || self.binding.needs_history
            || login_recovered
            || hardware_key_continued
        {
            self.binding.needs_history = false;
            self.binding.login_recovery_user_item = None;
            self.binding.automatic_fallback_cancelled = false;
            self.persist()?;
        }
        Ok(())
    }

    pub fn history_instructions(&self) -> Result<Option<String>> {
        if !self.binding.needs_history && !self.binding.fallback_requested {
            return Ok(None);
        }
        account_switch_history_prompt("Codex", &self.store, &self.identity).map(Some)
    }

    pub fn permits_replacement(&self, previous: &str, current: &str) -> bool {
        self.binding.fallback_from_thread.as_deref() == Some(previous)
            && self.binding.thread == current
            && !self.binding.fallback_requested
    }

    pub fn replace_session(&self, previous: &AgentSession, current: &AgentSession) -> Result<()> {
        replace_recovered_session(
            AccountProvider::Codex,
            &self.store,
            &self.identity,
            previous,
            current,
            self.permits_replacement(&previous.id, &current.id),
        )
    }
}

/// Local missing-history errors and the service's specific encrypted-history
/// rejection allow reconstruction. Authentication, quota, and network errors
/// do not prove an incompatible conversation and must keep native recovery.
pub fn native_codex_resume_rejection(detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    detail.contains("invalid_encrypted_content")
        || detail.contains("encrypted content") && detail.contains("could not be verified")
        || (detail.contains("failed to resolve rollout path")
            && detail.contains("file does not exist"))
        || detail.contains("no rollout found")
        || detail.contains("thread not found")
        || detail.contains("session not found")
}

fn find_codex_rollout(home: &Path, thread: &str) -> Result<Option<PathBuf>> {
    ensure!(
        !thread.is_empty() && thread.len() <= 1024 && !thread.contains('/'),
        "The saved Codex thread identity is invalid"
    );
    let suffix = format!("{thread}.jsonl");
    let mut pending = vec![
        (home.join("sessions"), 0),
        (home.join("archived_sessions"), 0),
    ];
    let mut visited = 0;
    while let Some((directory, depth)) = pending.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("Find the saved Codex conversation"),
        };
        for entry in entries {
            visited += 1;
            ensure!(
                visited <= 100_000,
                "Codex conversation discovery exceeded its file limit"
            );
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() && depth < 4 {
                pending.push((entry.path(), depth + 1));
            } else if kind.is_file() && entry.file_name().to_string_lossy().ends_with(&suffix) {
                return Ok(Some(entry.path()));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn model_refusal_overrides_login_recovery_but_preserves_the_native_thread() {
        let (temporary, store) = test_chat_store();
        let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
        let identity = "55555555555555555555555555555555";
        let other = "66666666666666666666666666666666";
        let mut second = ProviderAccount::default_account("Other");
        second.id = other.into();
        accounts.register(second).unwrap();
        let model = AgentModel::CodexAstra63;
        let prepare = |launch| {
            CodexSessionContext::prepare_in(
                accounts.clone(),
                store.clone(),
                identity,
                model,
                launch,
            )
            .unwrap()
        };
        let session = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Codex,
            id: "original".into(),
        };
        let mut initial = prepare(AgentLaunch::Start);
        assert_eq!(initial.selected.id, DEFAULT_ACCOUNT);
        initial.ready(&session.id, None).unwrap();
        let core = ConversationCore::new(crate::ChatAgent::chosen(model));
        assert!(initial
            .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
            .unwrap());
        accounts
            .note_model_refusal(&initial.selected, model, now_unix_ms())
            .unwrap();

        let mut replacement = prepare(AgentLaunch::Resume(&session));
        assert_eq!(replacement.selected.id, other);
        assert_ne!(replacement.home, initial.home);
        assert_eq!(replacement.history_home, initial.history_home);
        assert_eq!(replacement.resume_thread().as_deref(), Some("original"));
        assert!(!replacement.binding.needs_history);
        replacement.ready(&session.id, None).unwrap();
        let restarted = prepare(AgentLaunch::Resume(&session));
        assert_eq!(restarted.selected.id, other);
        assert_eq!(restarted.history_home, initial.history_home);
        assert_eq!(restarted.resume_thread().as_deref(), Some("original"));
    }

    #[test]
    fn daybreak_start_resume_and_live_turns_require_the_exact_account_access() {
        let (temporary, store) = test_chat_store();
        let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
        let identity = "55555555555555555555555555555555";
        let blue_id = "66666666666666666666666666666666";
        let model = AgentModel::CodexSol6Blue;
        let mut blue = ProviderAccount::default_account("Codex");
        blue.id = blue_id.into();
        blue.model_access = Some(seeddesk_workflow::provider_accounts::ModelAccess {
            read_unix_ms: now_unix_ms(),
            models: [(model.id().into(), Some(vec!["daybreakBlue".into()]))].into(),
            error: None,
        });
        accounts.register(blue).unwrap();
        let mut context = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            identity,
            model,
            AgentLaunch::Start,
        )
        .unwrap();
        assert_eq!(context.selected.id, blue_id);
        context.require_access().unwrap();
        context.ready("blue-thread", None).unwrap();
        let session = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Codex,
            id: "blue-thread".into(),
        };
        let resumed = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            identity,
            model,
            AgentLaunch::Resume(&session),
        )
        .unwrap();
        assert_eq!(resumed.selected.id, blue_id);
        accounts
            .update_account(blue_id, |account| account.model_access = None)
            .unwrap();
        assert!(context
            .require_access()
            .unwrap_err()
            .to_string()
            .contains("Daybreak Blue"));
        for launch in [AgentLaunch::Start, AgentLaunch::Resume(&session)] {
            let refused = CodexSessionContext::prepare_in(
                accounts.clone(),
                store.clone(),
                identity,
                model,
                launch,
            )
            .err()
            .unwrap();
            assert!(refused.to_string().contains("Daybreak Blue"), "{refused}");
        }
        accounts.remove(blue_id).unwrap();
        let unlisted = context.require_access().unwrap_err().to_string();
        assert!(unlisted.contains("no longer listed"), "{unlisted}");
        assert!(
            unlisted.contains("Press Stop on this chat and write to it"),
            "{unlisted}"
        );
    }

    #[test]
    fn a_resumed_codex_conversation_is_named_where_the_sandbox_mounts_it() {
        let (temporary, store) = test_chat_store();
        let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
        let mut context = CodexSessionContext::prepare_in(
            accounts,
            store,
            "55555555555555555555555555555555",
            AgentModel::CodexSol,
            AgentLaunch::Start,
        )
        .unwrap();
        let private = temporary.path().join("private-provider-state");
        context.private_home = Some(private.clone());
        let relative = "sessions/2026/10/11/rollout-thread.jsonl";
        // Codex reports its file below the profile it was given, which the
        // private store is mounted at.
        let reported = context.home.join(relative);
        context
            .ready("thread", Some(reported.to_str().unwrap()))
            .unwrap();
        assert_eq!(context.binding.rollout, Some(private.join(relative)));
        assert_eq!(context.sandbox_rollout(), Some(reported));
    }

    #[test]
    fn codex_history_keeps_its_profile_across_account_switches_and_restarts() {
        for original in [DEFAULT_ACCOUNT, "11111111111111111111111111111111"] {
            let (temporary, store) = test_chat_store();
            let identity = "55555555555555555555555555555555";
            let accounts =
                AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
            let private = temporary.path().join("private-provider-state");
            let relative = "sessions/2026/10/14/rollout-original.jsonl";
            let recorded = accounts.profile(original).unwrap().join(relative);
            let mut legacy = serde_json::to_value(CodexSessionBinding {
                account: original.into(),
                thread: "original".into(),
                rollout: Some(private.join(relative)),
                ..Default::default()
            })
            .unwrap();
            legacy.as_object_mut().unwrap().remove("history_account");
            let mut binding: CodexSessionBinding = serde_json::from_value(legacy).unwrap();
            assert!(binding.history_account.is_none());

            for selected_id in [
                "22222222222222222222222222222222",
                "33333333333333333333333333333333",
                original,
            ] {
                let mut selected = ProviderAccount::default_account("Codex");
                selected.id = selected_id.into();
                let mut context = CodexSessionContext::for_test(
                    store.clone(),
                    identity.into(),
                    accounts.clone(),
                    selected,
                    binding,
                );
                context.private_home = Some(private.clone());
                assert_eq!(context.home, accounts.profile(selected_id).unwrap());
                assert_eq!(context.history_home, accounts.profile(original).unwrap());
                assert_eq!(context.sandbox_rollout(), Some(recorded.clone()));
                assert_eq!(context.resume_thread().as_deref(), Some("original"));
                context
                    .ready("original", Some(recorded.to_str().unwrap()))
                    .unwrap();
                assert_eq!(context.binding.account, selected_id);
                assert_eq!(context.binding.rollout, Some(private.join(relative)));
                assert!(!context.binding.fallback_requested);
                // A replacement host reads this same record after Restart,
                // even when the original account is no longer configured.
                binding = read_private_json(&context.path).unwrap().unwrap();
                assert_eq!(binding.history_account.as_deref(), Some(original));
            }
        }
    }

    #[test]
    fn codex_login_recovery_preserves_the_unmanaged_login_and_bounds_restarts() {
        let (temporary, store) = test_chat_store();
        let identity = "44444444444444444444444444444444";
        let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
        let model = AgentModel::CodexSol;
        let mut core = ConversationCore::new(crate::ChatAgent::chosen(model));
        core.push_user_message_with_item(Some("first-message"), "Continue");
        let mut context = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            identity,
            model,
            AgentLaunch::Start,
        )
        .unwrap();
        assert!(!context.managed_accounts);
        assert!(!context.uses_native_path());
        context.ready("original", None).unwrap();
        context.note_quota_failure(now_unix_ms()).unwrap();
        assert!(
            !accounts.is_configured(),
            "tracking the default login must not enable account management"
        );
        for detail in [
            "Your access token could not be refreshed. Please sign in again.",
            "Please sign in again.",
            "invalid_encrypted_content",
            "Weekly limit reached",
            "Network connection failed",
        ] {
            assert!(!context.request_recovery(detail, &core).unwrap());
            assert!(context.recovery_requested.is_none());
            assert!(context.binding.login_recovery.is_none());
        }
        assert!(context
            .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
            .unwrap());
        let attempt = context.binding.login_recovery.clone().unwrap();
        assert!(context
            .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
            .unwrap());
        assert_eq!(context.binding.login_recovery, Some(attempt.clone()));
        let session = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Codex,
            id: "original".into(),
        };
        let mut replacement = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            identity,
            model,
            AgentLaunch::Resume(&session),
        )
        .unwrap();
        assert!(!replacement.managed_accounts);
        assert!(replacement.uses_native_path());
        assert_eq!(replacement.selected.id, DEFAULT_ACCOUNT);
        assert_eq!(replacement.resume_thread().as_deref(), Some("original"));
        assert_eq!(replacement.binding.login_recovery, Some(attempt.clone()));
        assert!(replacement.recovery_requested.is_none());
        assert!(!replacement
            .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
            .unwrap());
        assert!(!replacement
            .request_recovery("connection refused", &core)
            .unwrap());
        assert!(!replacement.binding.fallback_requested);
        core.messages.clear();
        assert!(
            !replacement
                .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
                .unwrap(),
            "a truncated transcript must not rearm automatic recovery"
        );
        core.push_user_message_with_item(Some("later-message"), "I signed in again; continue");
        assert!(replacement
            .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
            .unwrap());
        let later_attempt = replacement.binding.login_recovery.clone();
        assert_ne!(later_attempt, Some(attempt.clone()));
        let mut replacement = CodexSessionContext::prepare_in(
            accounts.clone(),
            store,
            identity,
            model,
            AgentLaunch::Resume(&session),
        )
        .unwrap();
        assert_eq!(replacement.binding.login_recovery, later_attempt);
        assert!(!replacement
            .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
            .unwrap());
        replacement.confirmed_turn().unwrap();
        assert!(replacement.binding.login_recovery.is_none());
        assert!(!replacement.uses_native_path());
        assert!(replacement
            .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
            .unwrap());
        assert_ne!(
            replacement.binding.login_recovery,
            Some(attempt.clone()),
            "a later switch in the same slot and thread is a new recovery"
        );
        assert!(!accounts.is_configured());
    }

    /// Verifies Daybreak Blue hardware-key refusals retry in-place once without replacing the
    /// login, then instruct re-authentication on the chat's specific account.
    #[test]
    fn codex_hardware_key_refusal_continues_in_place_once_then_explains_the_sign_in() {
        assert!(is_codex_hardware_key_refusal(CODEX_HARDWARE_KEY_REFUSAL));
        assert!(!is_codex_hardware_key_refusal(CODEX_LOGIN_CHANGED_ERROR));
        assert!(!is_codex_hardware_key_refusal(
            "Please re-authenticate with your hardware key."
        ));
        assert!(CodexAccountRecovery::ReloadLogin.replaces_process());
        assert!(CodexAccountRecovery::RebuildHistory.replaces_process());
        assert!(!CodexAccountRecovery::ContinueAfterHardwareKey.replaces_process());
        let (temporary, store) = test_chat_store();
        let identity = "44444444444444444444444444444444";
        let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
        let model = AgentModel::CodexSol;
        let mut core = ConversationCore::new(crate::ChatAgent::chosen(model));
        core.push_user_message_with_item(Some("first-message"), "Audit the File Explorer");
        let mut context = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            identity,
            model,
            AgentLaunch::Start,
        )
        .unwrap();
        context.ready("original", None).unwrap();
        assert_eq!(context.turn_failure_text("Network connection failed"), None);

        assert!(context
            .request_recovery(CODEX_HARDWARE_KEY_REFUSAL, &core)
            .unwrap());
        assert_eq!(
            context.recovery_requested,
            Some(CodexAccountRecovery::ContinueAfterHardwareKey)
        );
        assert!(
            context.binding.login_recovery.is_none()
                && context.binding.native_from_account.is_none(),
            "the login is not reloaded"
        );
        let continuation = context.binding.hardware_key_continuation.clone().unwrap();
        let continuing = context
            .turn_failure_text(CODEX_HARDWARE_KEY_REFUSAL)
            .unwrap();
        assert!(
            continuing.contains("security key you set up for Daybreak"),
            "{continuing}"
        );
        assert!(
            continuing.contains("asked the agent to continue"),
            "{continuing}"
        );
        assert!(
            !continuing.contains("authenticated with one of"),
            "{continuing}"
        );
        // The same refusal reported twice by this process asks for nothing more.
        assert!(context
            .request_recovery(CODEX_HARDWARE_KEY_REFUSAL, &core)
            .unwrap());
        assert_eq!(
            context.binding.hardware_key_continuation.as_deref(),
            Some(continuation.as_str())
        );

        // The continuation itself is held back: no second continuation, even
        // from a replacement host that reads the record, and the person is
        // told how to sign in.
        context.recovery_requested = None;
        let session = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Codex,
            id: "original".into(),
        };
        let mut replacement = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            identity,
            model,
            AgentLaunch::Resume(&session),
        )
        .unwrap();
        assert_eq!(replacement.selected.id, DEFAULT_ACCOUNT);
        assert!(!replacement
            .request_recovery(CODEX_HARDWARE_KEY_REFUSAL, &core)
            .unwrap());
        assert!(replacement.recovery_requested.is_none());
        let spent = replacement
            .turn_failure_text(CODEX_HARDWARE_KEY_REFUSAL)
            .unwrap();
        assert!(spent.contains("run codex login"), "{spent}");
        assert!(spent.contains("private browser window"), "{spent}");
        assert!(
            spent.contains("Try another way, then Security key"),
            "{spent}"
        );
        assert!(spent.contains("A passkey does not count"), "{spent}");
        assert!(
            spent.contains("press Stop on this chat and write to it"),
            "{spent}"
        );

        // An added account is signed in again from its Settings row, by name.
        replacement.selected.id = "added-account".into();
        replacement.selected.name = Some("Work".into());
        let added = replacement
            .turn_failure_text(CODEX_HARDWARE_KEY_REFUSAL)
            .unwrap();
        assert!(
            added.contains("Press Sign in again on Work under Settings → Codex accounts"),
            "{added}"
        );
        assert!(!added.contains("codex login"), "{added}");

        core.push_user_message_with_item(Some("later-message"), "Signed in again; continue");
        assert!(replacement
            .request_recovery(CODEX_HARDWARE_KEY_REFUSAL, &core)
            .unwrap());
        assert_ne!(
            replacement.binding.hardware_key_continuation,
            Some(continuation)
        );
        replacement.recovery_requested = None;
        replacement.confirmed_turn().unwrap();
        assert!(replacement.binding.hardware_key_continuation.is_none());
        assert!(replacement
            .request_recovery(CODEX_HARDWARE_KEY_REFUSAL, &core)
            .unwrap());
    }

    #[test]
    fn codex_login_recovery_pins_the_replaced_slot_despite_its_old_quota() {
        let (temporary, store) = test_chat_store();
        let identity = "44444444444444444444444444444444";
        seeddesk_atomic_file::write(store.log_path(identity), "Saved conversation\n").unwrap();
        let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
        let model = AgentModel::CodexSol;
        let core = ConversationCore::new(crate::ChatAgent::chosen(model));
        let mut context = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            identity,
            model,
            AgentLaunch::Start,
        )
        .unwrap();
        context.ready("original", None).unwrap();
        context
            .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
            .unwrap();
        let mut other = ProviderAccount::default_account(AccountProvider::Codex.label());
        other.id = "55555555555555555555555555555555".into();
        other.label = "Another login".into();
        other.usage.record_reading(
            vec![seeddesk_workflow::provider_usage::UsageWindow {
                label: "weekly".into(),
                scope: None,
                used_percent: 10,
                resets_at_unix_ms: None,
            }],
            now_unix_ms(),
        );
        accounts.register(other).unwrap();
        accounts
            .note_exhausted(DEFAULT_ACCOUNT, model, now_unix_ms())
            .unwrap();
        let session = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Codex,
            id: "original".into(),
        };
        let mut replacement = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            identity,
            model,
            AgentLaunch::Resume(&session),
        )
        .unwrap();
        assert!(replacement.managed_accounts);
        assert_eq!(replacement.selected.id, DEFAULT_ACCOUNT);
        assert!(replacement
            .request_recovery("invalid_encrypted_content", &core)
            .unwrap());
        assert_eq!(
            replacement.recovery_requested,
            Some(CodexAccountRecovery::RebuildHistory)
        );
        assert!(replacement.resume_thread().is_none());
        replacement.ready("replacement", None).unwrap();
        assert!(replacement.history_instructions().unwrap().is_some());
        assert!(!replacement
            .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
            .unwrap());
        replacement.note_quota_failure(now_unix_ms()).unwrap();
        let session = AgentSession {
            id: "replacement".into(),
            ..session
        };
        let mut replacement = CodexSessionContext::prepare_in(
            accounts,
            store,
            identity,
            model,
            AgentLaunch::Resume(&session),
        )
        .unwrap();
        assert_eq!(replacement.selected.id, "55555555555555555555555555555555", "an actual quota failure after reloading the login must still allow ordinary account selection");
        assert!(
            replacement.binding.login_recovery.is_some(),
            "quota selection must not rearm login retries"
        );
        replacement.confirmed_turn().unwrap();
        assert!(replacement.binding.login_recovery.is_none());
        assert!(replacement.history_instructions().unwrap().is_none());
    }

    /// Removing the account a running chat is on takes its login away, which
    /// Codex reports as a replaced login. The slot it would reload is gone,
    /// so the chat is placed on another account rather than refused.
    #[test]
    fn codex_login_recovery_on_a_removed_account_continues_on_another() {
        let (temporary, store) = test_chat_store();
        let identity = "44444444444444444444444444444444";
        let removed = "55555555555555555555555555555555";
        let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
        let model = AgentModel::CodexSol;
        let core = ConversationCore::new(crate::ChatAgent::chosen(model));
        let mut listed = ProviderAccount::default_account(AccountProvider::Codex.label());
        listed.id = removed.into();
        listed.label = "Removed login".into();
        accounts.register(listed.clone()).unwrap();
        fs::create_dir_all(accounts.profile(removed).unwrap()).unwrap();
        let mut context = CodexSessionContext::for_test(
            store.clone(),
            identity.into(),
            accounts.clone(),
            listed,
            CodexSessionBinding::default(),
        );
        context.ready("original", None).unwrap();
        assert!(context
            .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &core)
            .unwrap());
        let session = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Codex,
            id: "original".into(),
        };
        let pinned = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            identity,
            model,
            AgentLaunch::Resume(&session),
        )
        .unwrap();
        assert_eq!(pinned.selected.id, removed, "a listed slot is reloaded");

        accounts.remove(removed).unwrap();
        let replacement = CodexSessionContext::prepare_in(
            accounts,
            store,
            identity,
            model,
            AgentLaunch::Resume(&session),
        )
        .unwrap();
        assert_eq!(replacement.selected.id, DEFAULT_ACCOUNT);
        assert_eq!(
            replacement.binding.native_from_account.as_deref(),
            Some(removed)
        );
    }

    #[test]
    fn codex_accounts_fresh_launch_starts_on_the_account_its_opening_chose() {
        let (temporary, store) = test_chat_store();
        let identity = "44444444444444444444444444444444";
        let second = "55555555555555555555555555555555";
        let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
        let model = AgentModel::CodexSol;
        let mut listed = ProviderAccount::default_account(AccountProvider::Codex.label());
        listed.id = second.into();
        listed.label = "Second login".into();
        accounts.register(listed).unwrap();
        fs::create_dir_all(accounts.profile(second).unwrap()).unwrap();
        let started = || {
            CodexSessionContext::prepare_in(
                accounts.clone(),
                store.clone(),
                identity,
                model,
                AgentLaunch::Start,
            )
            .unwrap()
            .selected
            .id
        };
        assert_eq!(started(), DEFAULT_ACCOUNT);
        let mut chosen = crate::StartAccounts::default();
        chosen.choose(model, Some(second.into()));
        store.write_chat_start_accounts(identity, &chosen).unwrap();
        assert_eq!(started(), second);
        accounts.toggle(second).unwrap();
        assert_eq!(started(), DEFAULT_ACCOUNT);
    }

    #[test]
    fn codex_terminal_fork_binding_survives_first_start_retries_and_host_replacement() {
        use crate::agents::{
            codex_fork::Fork,
            codex_fork_tests::{path, CHILD, ROOT},
        };
        let (_temporary, store) = test_chat_store();
        let binding_path = CodexSessionContext::path(
            &store,
            "44444444444444444444444444444444",
            AgentModel::CodexSol,
        );
        let mut binding = CodexSessionBinding {
            terminal_fork: Some(Fork {
                thread: ROOT.into(),
                path: path(ROOT),
                effort: "high".into(),
                service_tier: None,
                explicit_standard: true,
            }),
            account: DEFAULT_ACCOUNT.into(),
            history_account: Some(DEFAULT_ACCOUNT.into()),
            ..Default::default()
        };
        for thread in ["", CHILD] {
            binding.thread = thread.into();
            store
                .replace_sidecar(&binding_path, &serde_json::to_vec(&binding).unwrap())
                .unwrap();
            let recovered =
                CodexSessionBinding::for_launch(&binding_path, &binding_path, AgentLaunch::Start)
                    .unwrap();
            assert_eq!(recovered.thread, thread);
            assert_eq!(recovered.terminal_fork, binding.terminal_fork);
            assert_eq!(recovered.history_account, binding.history_account);
        }
    }

    #[test]
    fn codex_terminal_fork_refuses_missing_staging_and_recovers_after_native_creation() {
        use crate::agents::{
            codex_fork,
            codex_fork_tests::{history, path, put, record, CHILD, ROOT},
            ProviderState,
        };
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 75).unwrap();
        let store = ChatStore::open(&repository).unwrap();
        let profile = temporary.path().join("source-codex");
        let bytes = history(ROOT, None, "native inherited task");
        put(&profile, ROOT, &bytes);
        let snapshot =
            codex_fork::snapshot(&profile, ROOT, &profile.join(path(ROOT)), bytes).unwrap();
        let model = codex_fork::model(&snapshot.files[0].1).unwrap().0;
        CodexSessionContext::stage_terminal_fork(
            &store,
            &workspace.identity,
            model,
            &snapshot.fork,
        )
        .unwrap();
        let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("account"));
        let mut context = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            &workspace.identity,
            model,
            AgentLaunch::Start,
        )
        .unwrap();
        let state =
            ProviderState::prepare_at(&workspace, model, &context.home, &context.history_home)
                .unwrap();
        assert!(
            context.isolate_native_state(&state).is_err(),
            "missing native state must never create a fresh conversation"
        );
        codex_fork::stage(
            &workspace.common_git_directory,
            &workspace.identity,
            model,
            &snapshot,
        )
        .unwrap();
        context.isolate_native_state(&state).unwrap();
        assert!(context.pending_terminal_fork().is_some());
        let mount = context.history_home.clone();
        // Codex durably created the child, but its response never reached the host.
        put(
            &state.root,
            CHILD,
            &record(3, "session_meta", json!({"id":CHILD,"forked_from_id":ROOT})),
        );
        drop(context);
        let mut recovered = CodexSessionContext::prepare_in(
            accounts,
            store,
            &workspace.identity,
            model,
            AgentLaunch::Start,
        )
        .unwrap();
        recovered.isolate_native_state(&state).unwrap();
        assert_eq!(recovered.resume_thread().as_deref(), Some(CHILD));
        assert!(recovered.pending_terminal_fork().is_none());
        assert_eq!(recovered.history_home, mount);
        assert_eq!(recovered.sandbox_rollout(), Some(mount.join(path(CHILD))));
    }

    #[test]
    fn codex_accounts_fresh_launch_discards_an_unspoken_sessions_old_binding() {
        let (_temporary, store) = test_chat_store();
        let identity = "44444444444444444444444444444444";
        let path = CodexSessionContext::path(&store, identity, AgentModel::CodexSol);
        let previous = CodexSessionBinding {
            account: "55555555555555555555555555555555".into(),
            history_account: Some("55555555555555555555555555555555".into()),
            thread: "unspoken-thread".into(),
            fallback_requested: true,
            prior_spend: 1.25,
            ..Default::default()
        };
        store
            .replace_sidecar(&path, &serde_json::to_vec(&previous).unwrap())
            .unwrap();
        let session = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Codex,
            id: previous.thread.clone(),
        };
        let resumed =
            CodexSessionBinding::for_launch(&path, &path, AgentLaunch::Resume(&session)).unwrap();
        assert_eq!(resumed.account, previous.account);
        assert_eq!(resumed.thread, previous.thread);
        assert!(resumed.fallback_requested);
        let fresh = CodexSessionBinding::for_launch(&path, &path, AgentLaunch::Start).unwrap();
        assert!(fresh.thread.is_empty());
        assert!(fresh.account.is_empty());
        assert!(fresh.history_account.is_none());
        assert!(!fresh.fallback_requested);
        assert_eq!(fresh.prior_spend, 0.0);
    }

    #[test]
    fn quarantine_review_codex_prepare_in_pins_recorded_account_and_skips_login_reload() {
        let (temporary, store) = test_chat_store();
        let accounts = AccountsStore::at(AccountProvider::Codex, temporary.path().join("codex"));
        let model = AgentModel::CodexSol;
        let review_id = "77777777777777777777777777777771";
        let ordinary_id = "77777777777777777777777777777772";
        let second_id = "88888888888888888888888888888888";
        let write_quarantine = |id: &str| {
            store
                .write_quarantine_record(
                    id,
                    &crate::store::QuarantineRecord {
                        schema: 1,
                        role: crate::store::QuarantineRole::CodeReview,
                        source: crate::store::QuarantineSource::ExternalBundle {
                            label: "Review".into(),
                        },
                        bundle_id: "fedcba9876543210fedcba9876543210".into(),
                        review_group_id: None,
                        model: model.spec().key.into(),
                        created_unix_ms: 100,
                    },
                )
                .unwrap();
        };
        write_quarantine(review_id);

        let now = now_unix_ms();
        let reading = |label: &str, used: u32| crate::AccountReading {
            probe_unix_ms: now,
            label: label.into(),
            identity: Some(label.into()),
            windows: vec![seeddesk_workflow::provider_usage::UsageWindow {
                label: "weekly".into(),
                scope: None,
                used_percent: used,
                resets_at_unix_ms: Some(now + 604_800_000),
            }],
            limit_resets_available: None,
            credits_balance: None,
            codex_capacity: None,
            model_access: None,
        };
        accounts
            .record_reading(DEFAULT_ACCOUNT, Ok(reading("first@example.invalid", 60)))
            .unwrap();
        let mut second = ProviderAccount::default_account("Codex");
        second.id = second_id.into();
        second.label = "second@example.invalid".into();
        second.identity = Some("second".into());
        accounts.register(second).unwrap();
        accounts
            .record_reading(second_id, Ok(reading("second@example.invalid", 20)))
            .unwrap();

        let mut review_ctx = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            review_id,
            model,
            AgentLaunch::Start,
        )
        .unwrap();
        assert_eq!(review_ctx.selected.id, DEFAULT_ACCOUNT);
        review_ctx.ready("review-thread", None).unwrap();

        let mut ordinary_ctx = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            ordinary_id,
            model,
            AgentLaunch::Start,
        )
        .unwrap();
        ordinary_ctx.ready("ordinary-thread", None).unwrap();

        let mut review_core = ConversationCore::new(crate::ChatAgent::chosen(model));
        review_core.quarantine_review = true;
        review_core.push_user_message_with_item(Some("u1"), "Continue");
        assert!(
            !review_ctx
                .request_recovery(CODEX_LOGIN_CHANGED_ERROR, &review_core)
                .unwrap(),
            "Quarantine review must not trigger automatic login reload"
        );
        assert!(review_ctx.recovery_requested.is_none());
        assert!(review_ctx.binding.login_recovery.is_none());

        accounts
            .note_exhausted(DEFAULT_ACCOUNT, model, now)
            .unwrap();
        let review_session = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Codex,
            id: "review-thread".into(),
        };
        let ordinary_session = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Codex,
            id: "ordinary-thread".into(),
        };
        let resumed_review = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            review_id,
            model,
            AgentLaunch::Resume(&review_session),
        )
        .unwrap();
        assert_eq!(resumed_review.selected.id, DEFAULT_ACCOUNT);
        let resumed_ordinary = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            ordinary_id,
            model,
            AgentLaunch::Resume(&ordinary_session),
        )
        .unwrap();
        assert_eq!(resumed_ordinary.selected.id, second_id);

        // Signed-out account does not refuse an ordinary model.
        accounts.note_signed_out(DEFAULT_ACCOUNT, now).unwrap();
        assert_eq!(
            CodexSessionContext::prepare_in(
                accounts.clone(),
                store.clone(),
                review_id,
                model,
                AgentLaunch::Resume(&review_session),
            )
            .unwrap()
            .selected
            .id,
            DEFAULT_ACCOUNT
        );

        let fresh_review_id = "77777777777777777777777777777773";
        write_quarantine(fresh_review_id);
        assert_eq!(
            CodexSessionContext::prepare_in(
                accounts.clone(),
                store.clone(),
                fresh_review_id,
                model,
                AgentLaunch::Start,
            )
            .unwrap()
            .selected
            .id,
            second_id
        );

        accounts.toggle(DEFAULT_ACCOUNT).unwrap();
        let off = CodexSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            review_id,
            model,
            AgentLaunch::Resume(&review_session),
        )
        .err()
        .unwrap();
        assert!(off.downcast_ref::<ReviewAccountRefusal>().is_some());
        assert!(off.to_string().contains("turned off in Settings"), "{off}");
        accounts.toggle(DEFAULT_ACCOUNT).unwrap();

        accounts.remove(DEFAULT_ACCOUNT).unwrap();
        let gone = CodexSessionContext::prepare_in(
            accounts,
            store,
            review_id,
            model,
            AgentLaunch::Resume(&review_session),
        )
        .err()
        .unwrap();
        assert!(gone.downcast_ref::<ReviewAccountRefusal>().is_some());
        assert!(gone.to_string().contains("no longer in Settings"), "{gone}");
    }
}

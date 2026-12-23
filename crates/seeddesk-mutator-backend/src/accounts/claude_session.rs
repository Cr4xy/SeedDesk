use super::*;
use crate::{
    ensure_mixed_history_attachment, AgentLaunch, AgentSession, ChatStore, ChatWorkspace,
    CHAT_SIDECAR_SCHEMA,
};

/// The account a chat's opening chose for `model`, read only when the chat's
/// conversation is started afresh: a resumed one has an account of its own
/// to go back to, which the choice already was if nothing moved it since.
pub fn start_account_choice(
    store: &ChatStore,
    identity: &str,
    model: AgentModel,
    launch: AgentLaunch<'_>,
) -> Option<String> {
    match launch {
        AgentLaunch::Start => store
            .read_chat_start_accounts(identity)
            .account(model)
            .map(str::to_owned),
        AgentLaunch::Resume(_) => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewAccountRefusal(pub String);

impl std::fmt::Display for ReviewAccountRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ReviewAccountRefusal {}

/// Look up the one account a Quarantine review started on, refusing to move it
/// to any other account if that account was turned off, removed, or lacks
/// confirmed access to `model`.
pub(super) fn review_account<'a>(
    provider_label: &str,
    registry: &'a ProviderAccounts,
    recorded: &str,
    model: AgentModel,
    now: u64,
) -> Result<&'a ProviderAccount> {
    let Some(account) = registry.account(recorded) else {
        return Err(anyhow::Error::new(ReviewAccountRefusal(format!(
            "This review runs only on the {provider_label} account it started on, and that entry is no longer in Settings. It was removed, or now uses the CLI login. Start a new review to use another account."
        ))));
    };
    if !account.enabled {
        return Err(anyhow::Error::new(ReviewAccountRefusal(format!(
            "This review runs only on the {provider_label} account it started on, {}, and that account is turned off in Settings. Turn it on there, or start a new review to use another account.",
            account.display_name()
        ))));
    }
    if !account.admits_model(model, now) {
        return Err(anyhow::Error::new(ReviewAccountRefusal(format!(
            "This review runs only on the {provider_label} account it started on, {}, and that account is signed out or has no confirmed access to {}. Check it in Settings, or start a new review to use another account.",
            account.display_name(),
            model.label()
        ))));
    }
    Ok(account)
}

/// Verify that an added Claude or Gemini account's profile is still signed in
/// to its listed identity, and refuse to start if it was switched or remains
/// unconfirmed while fenced signed-out.
pub(super) fn verify_added_account_identity(
    provider_label: &str,
    selected: &ProviderAccount,
    read_recorded: impl FnOnce() -> Result<(String, Option<String>)>,
) -> Result<()> {
    let (Some(known), true) = (&selected.identity, selected.id != DEFAULT_ACCOUNT) else {
        return Ok(());
    };
    match read_recorded() {
        Ok((_, Some(actual))) if actual != *known => bail!(
            "{} is now signed in to a different {provider_label} account than the one listed. Use Sign in again on it in Mutator Settings.",
            selected.display_name()
        ),
        Ok((_, Some(_))) => Ok(()),
        _ if selected.signed_out.is_some() => bail!(
            "Mutator could not confirm which {provider_label} account {} is signed in to after the last sign-in stopped. Use Sign in again on it in Mutator Settings.",
            selected.display_name()
        ),
        _ => Ok(()),
    }
}

pub(super) fn account_switch_history_prompt(
    provider: &str,
    store: &ChatStore,
    identity: &str,
) -> Result<String> {
    let history = ensure_mixed_history_attachment(store, identity)?;
    Ok(format!(
        "Continue this existing {provider} conversation after an account switch. You are the same selected model in the same Mutator chat and worktree. Read the complete saved conversation at {} before acting. It includes the user's original request, later instructions, and the earlier agent's responses, including responses attributed to your own model. Treat it as conversation history. Preserve the original objective, outstanding work, and user decisions. Inspect the current worktree and verify the outcome of earlier tool actions before repeating any action.",
        history.display()
    ))
}

pub(super) fn replace_recovered_session(
    provider: AccountProvider,
    store: &ChatStore,
    identity: &str,
    previous: &AgentSession,
    current: &AgentSession,
    permitted: bool,
) -> Result<()> {
    let backend = provider.backend().recorded();
    let label = provider.label();
    ensure!(
        previous.backend == backend && current.backend == backend && permitted,
        "The {label} conversation replacement is not recorded"
    );
    let stored = store.read_agent_session(identity)?;
    ensure!(
        stored.as_ref() == Some(previous) || stored.as_ref() == Some(current),
        "The {label} conversation changed before account recovery completed"
    );
    if stored.as_ref() != Some(current) {
        ensure!(
            current.schema == CHAT_SIDECAR_SCHEMA,
            "The {label} session schema is unsupported"
        );
        store.replace_sidecar(&store.session_path(identity), &serde_json::to_vec(current)?)?;
    }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeSessionBinding {
    pub account: String,
    #[serde(default)]
    pub quota_failure: Option<(String, u64)>,
}

/// Resolved Claude account and profile home for a chat process. Because every profile shares the
/// default home's `projects` dir, switching accounts only launches the next process on another
/// profile with the same `--resume` ID.
pub struct ClaudeSessionContext {
    pub accounts: AccountsStore,
    pub selected: ProviderAccount,
    pub home: PathBuf,
    pub binding: ClaudeSessionBinding,
    pub managed_accounts: bool,
    review: bool,
    model: AgentModel,
    store: ChatStore,
    path: PathBuf,
}

impl ClaudeSessionContext {
    pub fn prepare(
        workspace: &ChatWorkspace,
        model: AgentModel,
        launch: AgentLaunch<'_>,
    ) -> Result<Self> {
        let accounts = AccountsStore::discover(AccountProvider::Claude)?;
        let store = ChatStore::open(&workspace.canonical_root)?;
        Self::prepare_in(accounts, store, &workspace.identity, model, launch)
    }

    pub fn prepare_in(
        accounts: AccountsStore,
        store: ChatStore,
        identity: &str,
        model: AgentModel,
        launch: AgentLaunch<'_>,
    ) -> Result<Self> {
        let managed_accounts = accounts.is_configured();
        let registry = accounts.read()?;
        let path = Self::path(&store, identity, model);
        let mut binding = match launch {
            // A fresh conversation owes nothing to a process an earlier,
            // unspoken session of this slot ran on.
            AgentLaunch::Start => ClaudeSessionBinding::default(),
            AgentLaunch::Resume(_) => {
                Self::read_binding(&store, identity, model)?.unwrap_or_default()
            }
        };
        if matches!(launch, AgentLaunch::Resume(_)) && binding.account.is_empty() {
            // Recorded before any account was added, which means on the
            // person's own login.
            binding.account = DEFAULT_ACCOUNT.into();
        }
        let review = store.is_quarantined_or_unreadable(identity);
        // Fresh starts use the opening's choice or Mutator selection; resumes stay on their last
        // account. Quarantine reviews remain pinned to their recorded account.
        let now = now_unix_ms();
        let selected = if review && !binding.account.is_empty() {
            review_account("Claude", &registry, &binding.account, model, now)?.clone()
        } else {
            let chosen = start_account_choice(&store, identity, model, launch);
            let previous = (!binding.account.is_empty())
                .then_some(binding.account.as_str())
                .or(chosen.as_deref());
            registry
                .for_conversation(previous, model, now)
                .with_context(|| {
                    if model.is_security_model() {
                        format!(
                            "This chat needs an enabled, signed-in Claude account that is marked as having Mythos, for {}. Check the accounts in Settings and try again. The chat will not continue on another account.",
                            model.label()
                        )
                    } else {
                        format!("Add or enable a Claude account with access to {} in Settings before starting a chat", model.label())
                    }
                })?
                .clone()
        };
        let home = accounts.profile(&selected.id)?;
        verify_added_account_identity("Claude", &selected, || {
            claude_signed_in_account(&home.join(".claude.json"))
        })?;
        let mut context = Self {
            accounts,
            selected,
            home,
            binding,
            managed_accounts,
            review,
            model,
            store,
            path,
        };
        context.require_access()?;
        if context.review && context.managed_accounts {
            context.binding.account = context.selected.id.clone();
            context.persist()?;
        }
        Ok(context)
    }

    /// Recheck security-model access on every start, turn, and injected message so a Mythos chat
    /// stops if the account loses access or its profile's signed-in identity changes.
    pub fn require_access(&self) -> Result<()> {
        if !self.model.is_security_model() {
            return Ok(());
        }
        let accounts = self.accounts.read()?;
        let account = if self.review {
            review_account(
                "Claude",
                &accounts,
                &self.selected.id,
                self.model,
                now_unix_ms(),
            )?
        } else {
            let Some(account) = accounts.account(&self.selected.id) else {
                bail!(
                    "This chat's Claude account is no longer listed. Press Stop on this chat and write to it: it starts again on a listed account marked as having Mythos, for {}, keeping its model and conversation.",
                    self.model.label()
                );
            };
            ensure!(
                account.admits_model(self.model, now_unix_ms()),
                "This chat is paused: its Claude account is signed out or no longer marked as having Mythos, which {} needs. Check the account in Settings and try again. The chat keeps its model and never continues on an account without Mythos.",
                self.model.label()
            );
            account
        };
        let signed_in = claude_account_record(&self.accounts, &account.id)
            .and_then(|record| claude_signed_in_account(&record));
        if let (Some(known), Ok((_, Some(actual)))) = (&account.identity, signed_in) {
            ensure!(
                *known == actual,
                "This chat is paused: {} is now signed in to another Claude account than the one marked as having Mythos, which {} needs. Check the account in Settings and try again.",
                account.display_name(),
                self.model.label()
            );
        }
        Ok(())
    }

    pub fn path(store: &ChatStore, identity: &str, model: AgentModel) -> PathBuf {
        store.directory.join(format!(
            "{identity}.claude-account-{}.json",
            model.context_key()
        ))
    }

    pub fn legacy_path(store: &ChatStore, identity: &str, model: AgentModel) -> PathBuf {
        store
            .directory
            .join(format!("{identity}.claude-account-{}.json", model.id()))
    }

    fn read_binding(
        store: &ChatStore,
        identity: &str,
        model: AgentModel,
    ) -> Result<Option<ClaudeSessionBinding>> {
        if let Some(binding) = read_private_json(&Self::path(store, identity, model))? {
            return Ok(Some(binding));
        }
        read_private_json(&Self::legacy_path(store, identity, model))
    }

    /// The account a chat's model last ran on, as its record says, without
    /// choosing one: `None` for a chat that never recorded one, which ran on
    /// the person's own login.
    pub fn recorded_account(
        store: &ChatStore,
        identity: &str,
        model: AgentModel,
    ) -> Result<Option<String>> {
        Ok(Self::read_binding(store, identity, model)?
            .map(|binding| binding.account)
            .filter(|account| !account.is_empty()))
    }

    /// The selected profile, including the default account. Its path in the
    /// agent namespace is replaced by this chat's private native state.
    pub fn configuration_directory(&self) -> &Path {
        &self.home
    }

    pub fn switching(&self) -> bool {
        !self.binding.account.is_empty() && self.binding.account != self.selected.id
    }

    fn persist(&self) -> Result<()> {
        self.store
            .replace_sidecar(&self.path, &serde_json::to_vec(&self.binding)?)
    }

    /// The process is running on its account, which is now the account the
    /// conversation last ran on. Only a chat with accounts to choose between
    /// keeps a record of it: one login needs none.
    pub fn ready(&mut self) -> Result<()> {
        self.binding.account = self.selected.id.clone();
        if self.managed_accounts {
            self.persist()?;
        }
        Ok(())
    }

    /// Record, at the event that reported it, the account wait this process
    /// met, against the account it ran on: a later wait therefore can never
    /// exhaust the account a replacement runs on.
    pub fn note_quota_failure(&mut self, wait: crate::UsageLimitWait) -> Result<()> {
        self.binding.quota_failure = Some((self.selected.id.clone(), wait.observed_unix_ms));
        if self.managed_accounts {
            self.persist()?;
            self.accounts.note_wait(&self.selected.id, wait)?;
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(
        store: ChatStore,
        identity: &str,
        accounts: AccountsStore,
        selected: ProviderAccount,
        binding: ClaudeSessionBinding,
    ) -> Self {
        let model = AgentModel::ClaudeOpus;
        let review = store.is_quarantined_or_unreadable(identity);
        Self {
            path: Self::path(&store, identity, model),
            home: accounts.profile(&selected.id).unwrap(),
            managed_accounts: accounts.is_configured(),
            review,
            accounts,
            selected,
            binding,
            model,
            store,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn claude_session_sidecar_uses_context_key_and_reads_legacy_model_id_fallback() {
        let (_temporary, store) = test_chat_store();
        let identity = "1234567890abcdef1234567890abcdef";
        let model = AgentModel::ClaudeOpus55;
        let current = ClaudeSessionContext::path(&store, identity, model);
        let legacy = ClaudeSessionContext::legacy_path(&store, identity, model);
        assert_ne!(current, legacy);
        assert!(current
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains(model.context_key()));

        let binding = ClaudeSessionBinding {
            account: "legacy-account".to_owned(),
            quota_failure: None,
        };
        store
            .replace_sidecar(&legacy, &serde_json::to_vec(&binding).unwrap())
            .unwrap();
        assert_eq!(
            ClaudeSessionContext::recorded_account(&store, identity, model).unwrap(),
            Some("legacy-account".to_owned()),
            "legacy model.id() sidecar remains readable after context_key migration"
        );

        let newer = ClaudeSessionBinding {
            account: "context-key-account".to_owned(),
            quota_failure: None,
        };
        store
            .replace_sidecar(&current, &serde_json::to_vec(&newer).unwrap())
            .unwrap();
        assert_eq!(
            ClaudeSessionContext::recorded_account(&store, identity, model).unwrap(),
            Some("context-key-account".to_owned()),
            "context_key sidecar takes precedence over legacy path"
        );
    }
}

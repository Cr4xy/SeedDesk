//! Per-chat Gemini account binding and cross-account history fallback.

use super::claude_session::{
    account_switch_history_prompt, replace_recovered_session, review_account, start_account_choice,
    verify_added_account_identity,
};
use super::*;
use crate::{AgentLaunch, AgentSession, ChatStore, ChatWorkspace};

/// Which Gemini account one chat's model runs on, and any pending
/// cross-account recovery after Google rejects account-bound thought
/// signatures from an earlier account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeminiSessionBinding {
    pub account: String,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub native_from_account: Option<String>,
    #[serde(default)]
    pub fallback_requested: bool,
    #[serde(default)]
    pub automatic_fallback_cancelled: bool,
    #[serde(default)]
    pub fallback_from_session: Option<String>,
    #[serde(default)]
    pub needs_history: bool,
    #[serde(default)]
    pub quota_failure: Option<(String, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeminiAccountRecovery {
    RebuildHistory,
}

pub struct GeminiSessionContext {
    pub accounts: AccountsStore,
    pub selected: ProviderAccount,
    /// Selected account's profile directory: `~/.gemini` for `default`, or
    /// `~/.gemini/seeddesk-accounts/<id>` for an added account.
    pub home: PathBuf,
    pub binding: GeminiSessionBinding,
    pub managed_accounts: bool,
    pub recovery_requested: Option<GeminiAccountRecovery>,
    store: ChatStore,
    path: PathBuf,
    identity: String,
}

impl GeminiSessionContext {
    pub fn prepare(
        workspace: &ChatWorkspace,
        model: AgentModel,
        launch: AgentLaunch<'_>,
    ) -> Result<Self> {
        let accounts = AccountsStore::discover(AccountProvider::Gemini)?;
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
        let mut binding: GeminiSessionBinding = match launch {
            AgentLaunch::Start => GeminiSessionBinding::default(),
            AgentLaunch::Resume(_) => read_private_json(&path)?.unwrap_or_default(),
        };
        let recorded = match launch {
            AgentLaunch::Start => None,
            AgentLaunch::Resume(session) => Some(&session.id),
        };
        if let Some(recorded) = recorded {
            if binding.session.is_empty() {
                binding.session = recorded.clone();
                if binding.account.is_empty() {
                    binding.account = DEFAULT_ACCOUNT.into();
                }
            }
            ensure!(
                &binding.session == recorded
                    || binding.fallback_from_session.as_ref() == Some(recorded),
                "The Gemini account record does not match this conversation"
            );
        }
        let review = store.is_quarantined_or_unreadable(identity);
        let now = now_unix_ms();
        let selected = if review && !binding.account.is_empty() {
            review_account("Gemini", &registry, &binding.account, model, now)?.clone()
        } else {
            let chosen = start_account_choice(&store, identity, model, launch);
            let previous = (!binding.account.is_empty())
                .then_some(binding.account.as_str())
                .or(chosen.as_deref());
            registry
                .for_conversation(previous, model, now)
                .with_context(|| format!("Add or enable a Gemini account with access to {} in Settings before starting a chat", model.label()))?
                .clone()
        };
        let home = accounts.profile(&selected.id)?;
        verify_added_account_identity("Gemini", &selected, || {
            gemini_signed_in_account(&accounts, &selected.id)
        })?;
        if recorded.is_some()
            && !binding.account.is_empty()
            && binding.account != selected.id
            && !binding.fallback_requested
        {
            binding.native_from_account = Some(binding.account.clone());
        }
        Ok(Self {
            accounts,
            selected,
            home,
            binding,
            managed_accounts,
            recovery_requested: None,
            store,
            path,
            identity: identity.into(),
        })
    }

    pub fn path(store: &ChatStore, identity: &str, model: AgentModel) -> PathBuf {
        store.directory.join(format!(
            "{identity}.gemini-account-{}.json",
            model.context_key()
        ))
    }

    pub fn recorded_account(
        store: &ChatStore,
        identity: &str,
        model: AgentModel,
    ) -> Result<Option<String>> {
        Ok(
            read_private_json::<GeminiSessionBinding>(&Self::path(store, identity, model))?
                .map(|binding| binding.account)
                .filter(|account| !account.is_empty()),
        )
    }

    pub fn switching(&self) -> bool {
        !self.binding.account.is_empty() && self.binding.account != self.selected.id
    }

    pub fn resume_session(&self) -> Option<&str> {
        (!self.binding.fallback_requested && !self.binding.session.is_empty())
            .then_some(self.binding.session.as_str())
    }

    fn persist(&self) -> Result<()> {
        self.store
            .replace_sidecar(&self.path, &serde_json::to_vec(&self.binding)?)
    }

    pub fn ready(&mut self, session: &str) -> Result<()> {
        if self.binding.fallback_requested {
            self.binding.fallback_from_session = Some(self.binding.session.clone());
            self.binding.fallback_requested = false;
            self.binding.needs_history = true;
            self.binding.native_from_account = None;
        }
        self.binding.session = session.into();
        self.binding.account = self.selected.id.clone();
        if self.managed_accounts
            || self.binding.fallback_from_session.is_some()
            || self.binding.needs_history
        {
            self.persist()?;
        }
        Ok(())
    }

    pub fn confirmed_turn(&mut self) -> Result<()> {
        if self.binding.native_from_account.take().is_some() || self.binding.needs_history {
            self.binding.needs_history = false;
            self.binding.automatic_fallback_cancelled = false;
            self.persist()?;
        }
        Ok(())
    }

    pub fn request_fallback(&mut self, detail: &str) -> Result<bool> {
        if self.binding.native_from_account.is_none() || !native_gemini_resume_rejection(detail) {
            return Ok(false);
        }
        if !self.binding.fallback_requested {
            self.binding.account = self.selected.id.clone();
            self.binding.fallback_requested = true;
            self.binding.automatic_fallback_cancelled = false;
            self.persist()?;
        }
        self.recovery_requested = Some(GeminiAccountRecovery::RebuildHistory);
        Ok(true)
    }

    pub fn cancel_automatic_fallback(&mut self) -> Result<()> {
        if self.binding.fallback_requested && !self.binding.automatic_fallback_cancelled {
            self.binding.automatic_fallback_cancelled = true;
            self.persist()?;
        }
        Ok(())
    }

    pub fn note_quota_failure(&mut self, wait: crate::UsageLimitWait) -> Result<()> {
        self.binding.quota_failure = Some((self.selected.id.clone(), wait.observed_unix_ms));
        if self.managed_accounts {
            self.persist()?;
            self.accounts.note_wait(&self.selected.id, wait)?;
        }
        Ok(())
    }

    pub fn history_instructions(&self) -> Result<Option<String>> {
        if !self.binding.needs_history && !self.binding.fallback_requested {
            return Ok(None);
        }
        account_switch_history_prompt("Gemini", &self.store, &self.identity).map(Some)
    }

    pub fn permits_replacement(&self, previous: &str, current: &str) -> bool {
        self.binding.fallback_from_session.as_deref() == Some(previous)
            && self.binding.session == current
            && !self.binding.fallback_requested
    }

    pub fn replace_session(&self, previous: &AgentSession, current: &AgentSession) -> Result<()> {
        replace_recovered_session(
            AccountProvider::Gemini,
            &self.store,
            &self.identity,
            previous,
            current,
            self.permits_replacement(&previous.id, &current.id),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(
        store: ChatStore,
        identity: String,
        accounts: AccountsStore,
        selected: ProviderAccount,
        binding: GeminiSessionBinding,
    ) -> Self {
        let home = accounts
            .profile(&selected.id)
            .unwrap_or_else(|_| accounts.default_home.clone());
        let path = Self::path(&store, &identity, AgentModel::GeminiNeon);
        Self {
            accounts,
            selected,
            home,
            binding,
            managed_accounts: true,
            recovery_requested: None,
            store,
            path,
            identity,
        }
    }
}

/// Google signs thinking blocks per account/project; switching to another
/// Gemini account can cause the service to reject the resumed native
/// conversation with a thought-signature or missing-session error.
pub fn native_gemini_resume_rejection(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("thought signature")
        || lower.contains("thought_signature")
        || lower.contains("invalid_thought_signature")
        || lower.contains("session not found")
        || lower.contains("conversation not found")
        || lower.contains("failed to load session")
        || lower.contains("failed to resume session")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn quarantine_review_gemini_prepare_in_pins_recorded_account() {
        let (temporary, store) = test_chat_store();
        let accounts = AccountsStore::at(AccountProvider::Gemini, temporary.path().join(".gemini"));
        let model = AgentModel::GeminiNeon;
        let review_id = "99999999999999999999999999999991";
        let ordinary_id = "99999999999999999999999999999992";
        let second_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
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
        let mut second = ProviderAccount::default_account("Gemini");
        second.id = second_id.into();
        second.label = "second@example.invalid".into();
        second.identity = Some("second".into());
        accounts.register(second).unwrap();
        accounts
            .record_reading(second_id, Ok(reading("second@example.invalid", 20)))
            .unwrap();

        let mut review_ctx = GeminiSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            review_id,
            model,
            AgentLaunch::Start,
        )
        .unwrap();
        assert_eq!(review_ctx.selected.id, DEFAULT_ACCOUNT);
        review_ctx.ready("gem-review-session").unwrap();

        let mut ordinary_ctx = GeminiSessionContext::prepare_in(
            accounts.clone(),
            store.clone(),
            ordinary_id,
            model,
            AgentLaunch::Start,
        )
        .unwrap();
        ordinary_ctx.ready("gem-ordinary-session").unwrap();

        // Exhaust DEFAULT_ACCOUNT while second_id has room: review stays pinned, ordinary moves.
        accounts
            .note_exhausted(DEFAULT_ACCOUNT, model, now)
            .unwrap();
        let review_session = AgentSession {
            schema: crate::CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Gemini,
            id: "gem-review-session".into(),
        };
        let ordinary_session = AgentSession {
            schema: crate::CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Gemini,
            id: "gem-ordinary-session".into(),
        };
        assert_eq!(
            GeminiSessionContext::prepare_in(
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
        assert_eq!(
            GeminiSessionContext::prepare_in(
                accounts.clone(),
                store.clone(),
                ordinary_id,
                model,
                AgentLaunch::Resume(&ordinary_session),
            )
            .unwrap()
            .selected
            .id,
            second_id
        );

        // Signed-out account does not refuse an ordinary model.
        accounts.note_signed_out(DEFAULT_ACCOUNT, now).unwrap();
        assert_eq!(
            GeminiSessionContext::prepare_in(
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

        // Fresh review chooses normally (picks second_id).
        let fresh_review_id = "99999999999999999999999999999993";
        write_quarantine(fresh_review_id);
        assert_eq!(
            GeminiSessionContext::prepare_in(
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
        let off = GeminiSessionContext::prepare_in(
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
        let gone = GeminiSessionContext::prepare_in(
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

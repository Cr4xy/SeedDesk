use super::*;
use crate::{AgentModel, Backend, ChatAgent};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const MAX_SUBAGENT_LIMIT: usize = 128;

/// True for providers whose CLI enforces a concurrent subagent limit at startup (Codex
/// `agents.max_concurrent_threads_per_session`, Claude `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS`).
pub fn model_takes_subagent_limit(model: AgentModel) -> bool {
    matches!(model.backend(), Some(Backend::Codex | Backend::Claude))
}

/// True for Codex/Claude models and mixed chats (`None`), because a mixed chat runs one model at a
/// time and passes the chat's limit to every Codex/Claude turn.
pub fn subagent_limit_applies(agent: ChatAgent) -> bool {
    agent.model().is_none_or(model_takes_subagent_limit)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubagentLimitSetting {
    pub limit: Option<usize>,
}

impl SubagentLimitSetting {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.limit
                .is_none_or(|n| (1..=MAX_SUBAGENT_LIMIT).contains(&n)),
            "Choose a concurrent subagent limit between 1 and {MAX_SUBAGENT_LIMIT}."
        );
        Ok(())
    }

    pub fn label(&self) -> String {
        self.limit
            .map_or_else(|| "Provider default".to_owned(), |n| n.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub enum SubagentLimitPhase {
    Waiting,
    Fencing,
    Resuming {
        setting: SubagentLimitSetting,
        text: String,
    },
}

/// Why a handoff restarts the provider on the same conversation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderRestartReason {
    #[default]
    SubagentLimit,
    /// The chat became a coordinator or stopped being one, so its tools and
    /// its preamble changed (`coordination.rs`).
    ToolRoles,
    /// The chat opened a worktree in an asset repository configured after
    /// its agent started, whose clone that agent's sandbox cannot show
    /// (`host/runtime/portals/worktree_opening.rs`).
    AssetRepositoryMounts,
    /// The files and folders given to the chat changed, which only a new
    /// sandbox shows (`store/path_access.rs`).
    PathAccess,
}

impl ProviderRestartReason {
    fn is_subagent_limit(&self) -> bool {
        *self == Self::SubagentLimit
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubagentLimitHandoff {
    pub id: String,
    pub model: AgentModel,
    pub instruction: String,
    pub continue_task: bool,
    pub phase: SubagentLimitPhase,
    /// Written only for a reason other than the subagent limit, so every
    /// handoff an older host wrote, and every one it can read, is that.
    #[serde(
        default,
        skip_serializing_if = "ProviderRestartReason::is_subagent_limit"
    )]
    pub reason: ProviderRestartReason,
}

impl SubagentLimitHandoff {
    fn validate(&self) -> Result<()> {
        uuid::Uuid::parse_str(&self.id)?;
        ensure!(
            !self.reason.is_subagent_limit() || model_takes_subagent_limit(self.model),
            "The saved subagent limit handoff belongs to another provider."
        );
        ensure!(
            self.instruction.len() < 2048,
            "The saved subagent handoff is too large."
        );
        if let SubagentLimitPhase::Resuming { setting, text } = &self.phase {
            setting.validate()?;
            ensure!(
                text.len() < 2048,
                "The saved subagent continuation is too large."
            );
        }
        Ok(())
    }
}

impl ValidatedSidecar for SubagentLimitSetting {
    const SUFFIX: &'static str = ".subagent-limit-v1";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }
}

impl ValidatedSidecar for SubagentLimitHandoff {
    const SUFFIX: &'static str = ".subagent-handoff-v1";
    const REMOVE_LABEL: &'static str = "subagent limit handoff";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }

    fn oversize_error() -> String {
        "The subagent handoff is too large to save.".to_owned()
    }
}

impl ChatStore {
    pub fn subagent_limit_path(&self, identity: &str) -> PathBuf {
        self.validated_sidecar_path::<SubagentLimitSetting>(identity)
    }

    pub fn subagent_handoff_path(&self, identity: &str) -> PathBuf {
        self.validated_sidecar_path::<SubagentLimitHandoff>(identity)
    }

    pub fn read_subagent_limit(&self, identity: &str) -> Result<SubagentLimitSetting> {
        Ok(self.read_validated_sidecar(identity)?.unwrap_or_default())
    }

    pub fn write_subagent_limit(
        &self,
        identity: &str,
        setting: &SubagentLimitSetting,
    ) -> Result<()> {
        self.write_validated_sidecar(identity, setting, true)
    }

    pub fn read_subagent_handoff(&self, identity: &str) -> Result<Option<SubagentLimitHandoff>> {
        self.read_validated_sidecar(identity)
    }

    pub fn write_subagent_handoff(
        &self,
        identity: &str,
        handoff: &SubagentLimitHandoff,
    ) -> Result<()> {
        self.write_validated_sidecar(identity, handoff, true)
    }

    pub fn clear_subagent_handoff(&self, identity: &str) -> Result<()> {
        self.clear_validated_sidecar::<SubagentLimitHandoff>(identity, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_is_per_chat_durable_and_validated() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        let first = "11111111111111111111111111111111";
        let second = "22222222222222222222222222222222";
        assert_eq!(store.read_subagent_limit(first).unwrap().limit, None);
        store
            .write_subagent_limit(first, &SubagentLimitSetting { limit: Some(20) })
            .unwrap();
        assert_eq!(
            crate::tests_prelude::independently_reopened_chat_store(&store)
                .read_subagent_limit(first)
                .unwrap()
                .limit,
            Some(20)
        );
        assert_eq!(store.read_subagent_limit(second).unwrap().limit, None);
        for n in [0, MAX_SUBAGENT_LIMIT + 1] {
            assert!(store
                .write_subagent_limit(first, &SubagentLimitSetting { limit: Some(n) })
                .is_err());
        }
        assert_eq!(store.read_subagent_limit(first).unwrap().limit, Some(20));
    }

    #[test]
    fn mixed_chats_carry_the_limit_their_codex_and_claude_models_take() {
        for model in [AgentModel::CodexSol, AgentModel::ClaudeOpus] {
            assert!(model_takes_subagent_limit(model));
            assert!(subagent_limit_applies(ChatAgent::chosen(model)));
        }
        for model in [AgentModel::GeminiNeon, AgentModel::CursorGrok] {
            assert!(!model_takes_subagent_limit(model));
            assert!(!subagent_limit_applies(ChatAgent::chosen(model)));
        }
        assert!(subagent_limit_applies(ChatAgent::Mixed));
    }
}

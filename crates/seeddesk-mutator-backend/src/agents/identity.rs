use super::model::{AgentModel, Backend, ChatAgent};
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

/// What every derived mixed-chat Claude session identity is hashed under, so
/// the derivation can never collide with another use of the same inputs.
pub const MIXED_CLAUDE_SESSION_DOMAIN: &str = "seeddesk-mutator-mixed-claude-session-v1";
/// Uses the chat's own UUID as its Claude session ID so log, branch, worktree, and CLI storage
/// share one identity, avoiding search or cross-chat mis-selection on resume.
pub fn claude_session_id(identity: &str) -> Result<String> {
    Ok(uuid::Uuid::try_parse(identity)
        .with_context(|| format!("chat identity {identity} is not a UUID"))?
        .hyphenated()
        .to_string())
}

/// Derives a deterministic UUID from (identity, model) for mixed-chat Claude sessions so multiple
/// models on one backend never collide and each deterministically resumes without searching.
pub fn mixed_claude_session_id(identity: &str, model: AgentModel) -> String {
    let mut hasher = Sha256::new();
    hasher.update(MIXED_CLAUDE_SESSION_DOMAIN.as_bytes());
    hasher.update(identity.as_bytes());
    hasher.update([0]);
    hasher.update(model.context_key().as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // Version 8 is exactly what this is: a UUID whose bytes this Mutator
    // derives itself rather than draws at random.
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).hyphenated().to_string()
}

/// Identifies the (backend, model, claude_session) a process runs: one for a single-agent chat's
/// lifetime, or one per model sharing the worktree in a mixed chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentIdentity {
    pub backend: Backend,
    pub model: AgentModel,
    /// Where Claude stores this conversation. Codex assigns its own thread
    /// identity and never reads this.
    pub claude_session: String,
}

impl AgentIdentity {
    /// The one agent a single-agent chat runs, or `None` for a mixed chat,
    /// which runs no agent until the user hands a model the turn.
    pub fn of_chat(agent: ChatAgent, chat_identity: &str) -> Result<Option<Self>> {
        match agent {
            ChatAgent::Single { model } => Ok(Some(Self {
                backend: model.active_backend()?,
                model,
                claude_session: claude_session_id(chat_identity)?,
            })),
            ChatAgent::Mixed => Ok(None),
        }
    }

    pub fn of_mixed_member(model: AgentModel, chat_identity: &str) -> Result<Self> {
        Ok(Self {
            backend: model.active_backend()?,
            model,
            claude_session: mixed_claude_session_id(chat_identity, model),
        })
    }
}

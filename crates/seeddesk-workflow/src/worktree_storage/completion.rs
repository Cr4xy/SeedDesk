//! The durable done-flag grammar shared by chat and integration placement.

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoneBy {
    /// The chat's agent, with `mark_done`.
    Agent,
    /// The chat's person, from its row menu.
    Person,
}

/// A chat's done mark as `<identity>.done-v1` holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatDone {
    pub by: DoneBy,
    pub at_unix_ms: u64,
    /// The SeedDesk commit the chat stood on when its agent marked it done
    /// with work still to land, which a landing of exactly that commit
    /// fills the flag for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Everything the chat committed has landed where its work goes, or it
    /// had nothing to land, as its host or a window last saw.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub landed: bool,
}

impl ChatDone {
    pub fn by_agent(at_unix_ms: u64, nothing_to_land: bool, revision: &str) -> Self {
        let revision = (!nothing_to_land && is_commit(revision)).then(|| revision.to_owned());
        Self {
            by: DoneBy::Agent,
            at_unix_ms,
            revision,
            landed: nothing_to_land,
        }
    }

    pub fn by_person(at_unix_ms: u64) -> Self {
        Self {
            by: DoneBy::Person,
            at_unix_ms,
            revision: None,
            landed: false,
        }
    }

    /// Whether the task is finished with nothing of it left to land: the
    /// filled flag. A person's mark is their own word about the whole chat.
    pub fn finished(&self) -> bool {
        self.by == DoneBy::Person || self.landed
    }

    pub fn awaits_landing(&self) -> bool {
        self.by == DoneBy::Agent && !self.landed
    }

    pub fn with_work_landed(&self) -> Self {
        Self {
            landed: true,
            ..self.clone()
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.revision.as_deref().is_none_or(is_commit),
            "a done mark names one full commit"
        );
        ensure!(
            self.by == DoneBy::Agent || (self.revision.is_none() && !self.landed),
            "only an agent's mark waits for its work to land"
        );
        Ok(())
    }
}

fn is_commit(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64)
        && oid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

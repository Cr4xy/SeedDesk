//! Keep Going setting and accepted submissions awaiting a merge press. The host reminds the agent
//! of the goal whenever it rests.
//! The agent, the host's brake, or archiving switches it off while preserving the last goal for
//! re-enabling.

use super::*;
use crate::landing_wait::Submission;
use crate::validate_chat_identity;
use anyhow::{bail, ensure, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The longest goal the person may write, in characters. A goal is repeated
/// in every reminder, so it is a paragraph or two, not a document.
pub const MAX_KEEP_GOING_GOAL_CHARS: usize = 4000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeepGoingSetting {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub goal: String,
}

impl KeepGoingSetting {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.goal.chars().count() <= MAX_KEEP_GOING_GOAL_CHARS,
            "A Keep Going goal is at most {MAX_KEEP_GOING_GOAL_CHARS} characters long."
        );
        ensure!(
            !self.enabled || !self.goal.trim().is_empty(),
            "Keep Going needs a goal before it can be switched on."
        );
        Ok(())
    }

    pub fn goal_text(&self) -> &str {
        self.goal.trim()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeepGoingChange {
    SwitchOn { goal: String },
    SwitchOff,
}

/// How the person's press approves accepted work a Keep Going chat
/// submitted: the same approval its ordinary offer would have used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptApproval {
    /// Standing code, approved against the gate's acceptance.
    Stable,
    /// Previewable work approved without its preview.
    Unreviewed,
    /// Markdown alone.
    Documentation,
}

/// Accepted work a Keep Going chat handed the Merge Manager while its agent
/// went on working, waiting there for the person's press.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptSubmission {
    pub proposal_id: String,
    pub submission: Submission,
    pub approval: KeptApproval,
}

impl KeptSubmission {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.proposal_id.is_empty()
                && self.proposal_id.len() <= 128
                && self
                    .proposal_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
            "The kept submission names no valid proposal."
        );
        self.submission.validate()
    }
}

impl ValidatedSidecar for KeepGoingSetting {
    const SUFFIX: &'static str = ".keep-going-v1";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }
}

impl ValidatedSidecar for KeptSubmission {
    const SUFFIX: &'static str = ".kept-submission-v1";
    const REMOVE_LABEL: &'static str = "kept submission";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }
}

impl ChatStore {
    pub fn keep_going_path(&self, identity: &str) -> PathBuf {
        self.validated_sidecar_path::<KeepGoingSetting>(identity)
    }

    pub fn kept_submission_path(&self, identity: &str) -> PathBuf {
        self.validated_sidecar_path::<KeptSubmission>(identity)
    }

    /// The chat's Keep Going setting: off with no goal while nobody ever
    /// wrote one. A sidecar that cannot be trusted is an error, which every
    /// reader treats as off.
    pub fn read_keep_going(&self, identity: &str) -> Result<KeepGoingSetting> {
        Ok(self.read_validated_sidecar(identity)?.unwrap_or_default())
    }

    pub fn keep_going_enabled(&self, identity: &str) -> bool {
        self.read_keep_going(identity)
            .is_ok_and(|setting| setting.enabled)
    }

    /// Make one change to the chat's Keep Going setting, answering the
    /// setting it leaves stored. Switching on is refused for an archived or
    /// quarantined chat; switching off is always possible.
    pub fn change_keep_going(
        &self,
        identity: &str,
        change: &KeepGoingChange,
    ) -> Result<KeepGoingSetting> {
        validate_chat_identity(identity)?;
        if let KeepGoingChange::SwitchOn { .. } = change {
            if self.read_chat_archived(identity) {
                bail!("An archived chat cannot keep going. Restore it first.");
            }
            if let Some(reason) = crate::coordination::quarantine_refusal(self, identity) {
                bail!(reason);
            }
        }
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceCoordinatorSetting,
        )?;
        // Switching off never depends on reading what was there: a setting
        // nobody can read already counts as off, and this makes that say so.
        let stored = self.read_keep_going(identity).unwrap_or_default();
        let changed = match change {
            KeepGoingChange::SwitchOn { goal } => KeepGoingSetting {
                enabled: true,
                goal: goal.trim().to_owned(),
            },
            KeepGoingChange::SwitchOff => KeepGoingSetting {
                enabled: false,
                goal: stored.goal.clone(),
            },
        };
        changed.validate()?;
        if changed == stored && self.keep_going_path(identity).exists() {
            return Ok(changed);
        }
        self.replace_sidecar(
            &self.keep_going_path(identity),
            &serde_json::to_vec(&changed)?,
        )?;
        self.ensure_sidecars_durable()?;
        self.publish_chat_change(identity);
        Ok(changed)
    }

    /// Switch Keep Going off for the chat when it is on, keeping its goal.
    /// Answers whether it was on.
    pub fn switch_keep_going_off(&self, identity: &str) -> Result<bool> {
        if !self.keep_going_path(identity).exists() || !self.keep_going_enabled(identity) {
            return Ok(false);
        }
        self.change_keep_going(identity, &KeepGoingChange::SwitchOff)?;
        Ok(true)
    }

    pub fn read_kept_submission(&self, identity: &str) -> Result<Option<KeptSubmission>> {
        self.read_validated_sidecar(identity)
    }

    pub fn write_kept_submission(&self, identity: &str, kept: &KeptSubmission) -> Result<()> {
        self.write_validated_sidecar(identity, kept, true)
    }

    pub fn clear_kept_submission(&self, identity: &str) -> Result<()> {
        validate_chat_identity(identity)?;
        if !self.kept_submission_path(identity).exists() {
            return Ok(());
        }
        self.clear_validated_sidecar::<KeptSubmission>(identity, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::landing_wait::LandedRepository;

    const CHAT: &str = "11111111111111111111111111111111";

    #[test]
    fn keep_going_is_off_until_switched_on_with_a_goal_and_keeps_the_goal_when_off() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        assert_eq!(
            store.read_keep_going(CHAT).unwrap(),
            KeepGoingSetting::default()
        );
        assert!(!store.keep_going_enabled(CHAT));
        assert!(store
            .change_keep_going(
                CHAT,
                &KeepGoingChange::SwitchOn {
                    goal: "  ".to_owned()
                }
            )
            .is_err());
        store
            .change_keep_going(
                CHAT,
                &KeepGoingChange::SwitchOn {
                    goal: "  Make it faster.\n".to_owned(),
                },
            )
            .unwrap();
        let reopened = crate::tests_prelude::independently_reopened_chat_store(&store);
        assert!(reopened.keep_going_enabled(CHAT));
        assert_eq!(
            reopened.read_keep_going(CHAT).unwrap().goal,
            "Make it faster."
        );
        assert!(store.switch_keep_going_off(CHAT).unwrap());
        assert!(!store.switch_keep_going_off(CHAT).unwrap());
        let off = store.read_keep_going(CHAT).unwrap();
        assert!(!off.enabled);
        assert_eq!(off.goal, "Make it faster.");
        let long = "x".repeat(MAX_KEEP_GOING_GOAL_CHARS + 1);
        assert!(store
            .change_keep_going(CHAT, &KeepGoingChange::SwitchOn { goal: long })
            .is_err());
    }

    #[test]
    fn archiving_switches_keep_going_off_and_an_archived_chat_cannot_switch_it_on() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        store
            .change_keep_going(
                CHAT,
                &KeepGoingChange::SwitchOn {
                    goal: "Make it faster.".to_owned(),
                },
            )
            .unwrap();
        store.write_chat_archived(CHAT, true).unwrap();
        assert!(!store.keep_going_enabled(CHAT));
        assert!(store
            .change_keep_going(
                CHAT,
                &KeepGoingChange::SwitchOn {
                    goal: "Make it faster.".to_owned(),
                },
            )
            .is_err());
        store.write_chat_archived(CHAT, false).unwrap();
        // Restoring the chat does not bring Keep Going back.
        assert!(!store.keep_going_enabled(CHAT));
    }

    #[test]
    fn a_kept_submission_is_validated_durable_and_cleared() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        assert_eq!(store.read_kept_submission(CHAT).unwrap(), None);
        let kept = KeptSubmission {
            proposal_id: "proposal-1".to_owned(),
            submission: Submission {
                commit: "a".repeat(40),
                repositories: vec![LandedRepository {
                    name: "apps".to_owned(),
                    commit: "b".repeat(40),
                }],
            },
            approval: KeptApproval::Unreviewed,
        };
        store.write_kept_submission(CHAT, &kept).unwrap();
        assert_eq!(
            crate::tests_prelude::independently_reopened_chat_store(&store)
                .read_kept_submission(CHAT)
                .unwrap(),
            Some(kept.clone())
        );
        let mut invalid = kept;
        invalid.submission.commit = "not a commit".to_owned();
        assert!(store.write_kept_submission(CHAT, &invalid).is_err());
        store.clear_kept_submission(CHAT).unwrap();
        assert_eq!(store.read_kept_submission(CHAT).unwrap(), None);
    }
}

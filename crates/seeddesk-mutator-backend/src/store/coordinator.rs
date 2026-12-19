//! Only the person's press (via the chat's host to widen; window directly to narrow or set
//! inheritance) changes coordinator mode, never agent tools.
//! Changes read-modify-write under the chat's lifecycle claim so concurrent window/host toggles
//! never revive a disallowed model.

use super::*;
use crate::{is_chat_identity, validate_chat_identity};
use anyhow::{bail, ensure, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};

/// What a coordinator's allowed models name the new-chat picker's mixed
/// option by. No model in `src/agent_models.json` has this key.
pub const COORDINATOR_MIXED_KEY: &str = "mixed";
/// More models than the catalog will ever offer at once, so a sidecar
/// naming more was not written by a Mutator.
const MAX_COORDINATOR_ALLOWED: usize = 64;
/// Longer than any model key, which is a short slug.
const MAX_COORDINATOR_KEY_BYTES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CoordinatorSetter {
    Person,
    /// The coordinator chat that started this one, by its identity.
    Parent {
        chat: String,
    },
}

/// Allowed keys reference `src/agent_models.json` (never renamed or deleted) plus
/// `COORDINATOR_MIXED_KEY`.
/// Unknown keys from disabled providers or newer catalogs are kept in storage so they are offered
/// again once available.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoordinatorSetting {
    pub enabled: bool,
    /// Copy this chat's subagent limit and this policy into new children.
    #[serde(default)]
    pub inherit_subagent_limits: bool,
    pub allowed: BTreeSet<String>,
    pub set_by: CoordinatorSetter,
}

impl CoordinatorSetting {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.allowed.len() <= MAX_COORDINATOR_ALLOWED,
            "The coordinator setting names more models than any Mutator offers."
        );
        for key in &self.allowed {
            ensure!(
                valid_coordinator_key(key),
                "The coordinator setting names a model in a form no Mutator writes."
            );
        }
        if let CoordinatorSetter::Parent { chat } = &self.set_by {
            ensure!(
                is_chat_identity(chat),
                "The coordinator setting names its parent chat in a form no Mutator writes."
            );
        }
        Ok(())
    }

    pub fn allows(&self, key: &str) -> bool {
        self.enabled && self.allowed.contains(key)
    }
}

fn valid_coordinator_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_COORDINATOR_KEY_BYTES
        && key.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-._".contains(&byte)
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case", deny_unknown_fields)]
pub enum CoordinatorChange {
    /// Switch coordinator mode on. A chat switched on for the first time may
    /// start chats on `own` alone, the option it was itself started on; one
    /// switched on again keeps the models it had.
    SwitchOn {
        own: String,
    },
    Allow {
        key: String,
    },
    /// Switch coordinator mode off, keeping the models it had for the next
    /// time it is switched on.
    SwitchOff,
    Disallow {
        key: String,
    },
    /// Copy the saved subagent limit when starting children. This changes
    /// no coordinator authority and can be saved by the window directly.
    InheritSubagentLimits {
        enabled: bool,
    },
}

impl CoordinatorChange {
    /// Whether the change gives the chat something it did not have, which
    /// only the person's press, carried out by the chat's own host, may.
    pub fn widens(&self) -> bool {
        matches!(self, Self::SwitchOn { .. } | Self::Allow { .. })
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::SwitchOn { own: key } | Self::Allow { key } | Self::Disallow { key } => ensure!(
                valid_coordinator_key(key),
                "That model cannot be named in a coordinator setting."
            ),
            Self::SwitchOff | Self::InheritSubagentLimits { .. } => {}
        }
        Ok(())
    }

    fn apply(&self, stored: Option<CoordinatorSetting>) -> Result<Option<CoordinatorSetting>> {
        let person = CoordinatorSetter::Person;
        Ok(match (self, stored) {
            (Self::SwitchOn { own }, None) => Some(CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: BTreeSet::from([own.clone()]),
                set_by: person,
            }),
            (Self::SwitchOn { .. }, Some(stored)) => Some(CoordinatorSetting {
                enabled: true,
                set_by: person,
                ..stored
            }),
            (Self::Allow { key }, Some(mut stored)) if stored.enabled => {
                stored.allowed.insert(key.clone());
                stored.set_by = person;
                Some(stored)
            }
            (Self::Allow { .. }, _) => {
                bail!("Coordinator mode was switched off, so no model was allowed.")
            }
            (Self::SwitchOff | Self::Disallow { .. }, None) => None,
            (Self::SwitchOff, Some(stored)) => Some(CoordinatorSetting {
                enabled: false,
                set_by: person,
                ..stored
            }),
            (Self::Disallow { key }, Some(mut stored)) => {
                stored.allowed.remove(key);
                stored.set_by = person;
                Some(stored)
            }
            (Self::InheritSubagentLimits { enabled }, Some(mut stored)) if stored.enabled => {
                stored.inherit_subagent_limits = *enabled;
                stored.set_by = person;
                Some(stored)
            }
            (Self::InheritSubagentLimits { .. }, _) => {
                bail!("Coordinator mode was switched off, so subagent limit inheritance was not changed.")
            }
        })
    }
}

impl ValidatedSidecar for CoordinatorSetting {
    const SUFFIX: &'static str = ".coordinator-v1";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }

    fn oversize_error() -> String {
        "The coordinator setting is too large to save.".to_owned()
    }
}

impl ChatStore {
    pub fn coordinator_path(&self, identity: &str) -> PathBuf {
        self.validated_sidecar_path::<CoordinatorSetting>(identity)
    }

    /// The chat's coordinator setting, or `None` while nobody ever switched
    /// it on. A sidecar that cannot be trusted is an error; every reader
    /// treats that chat as no coordinator.
    pub fn read_coordinator_setting(&self, identity: &str) -> Result<Option<CoordinatorSetting>> {
        self.read_validated_sidecar(identity)
    }

    /// Applies one change to the chat's coordinator setting. Because this store helper cannot
    /// verify its caller, callers must check `CoordinatorChange::widens` so only the chat's host
    /// performs widening changes.
    pub fn change_coordinator_setting(
        &self,
        identity: &str,
        change: &CoordinatorChange,
    ) -> Result<Option<CoordinatorSetting>> {
        validate_chat_identity(identity)?;
        change.validate()?;
        if *change != CoordinatorChange::SwitchOff {
            if let Some(reason) = crate::coordination::quarantine_refusal(self, identity) {
                anyhow::bail!(reason);
            }
        }
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceCoordinatorSetting,
        )?;
        let stored = match self.read_coordinator_setting(identity) {
            Ok(stored) => stored,
            // Switching off is always possible: a setting nobody can read
            // already counts as off, and this makes that say so.
            Err(_) if *change == CoordinatorChange::SwitchOff => Some(CoordinatorSetting {
                enabled: false,
                inherit_subagent_limits: false,
                allowed: BTreeSet::new(),
                set_by: CoordinatorSetter::Person,
            }),
            Err(error) => return Err(error),
        };
        let Some(changed) = change.apply(stored)? else {
            return Ok(None);
        };
        self.store_coordinator_setting(identity, &changed)?;
        Ok(Some(changed))
    }

    /// Replace the chat's coordinator setting with `setting` whole, as the
    /// coordinator chat that started it does when it makes it a coordinator
    /// with [`CoordinatorSetter::Parent`].
    // A coordinator making its child one, which comes with the coordinator's
    // own tools, is the first caller outside the tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn write_coordinator_setting(
        &self,
        identity: &str,
        setting: &CoordinatorSetting,
    ) -> Result<()> {
        validate_chat_identity(identity)?;
        if setting.enabled {
            if let Some(reason) = crate::coordination::quarantine_refusal(self, identity) {
                anyhow::bail!(reason);
            }
        }
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceCoordinatorSetting,
        )?;
        self.store_coordinator_setting(identity, setting)
    }

    fn store_coordinator_setting(
        &self,
        identity: &str,
        setting: &CoordinatorSetting,
    ) -> Result<()> {
        self.write_validated_sidecar(identity, setting, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::{independently_reopened_chat_store, test_chat_store};

    const CHAT: &str = "11111111111111111111111111111111";

    fn switch_on(own: &str) -> CoordinatorChange {
        CoordinatorChange::SwitchOn {
            own: own.to_owned(),
        }
    }

    fn allow(key: &str) -> CoordinatorChange {
        CoordinatorChange::Allow {
            key: key.to_owned(),
        }
    }

    fn disallow(key: &str) -> CoordinatorChange {
        CoordinatorChange::Disallow {
            key: key.to_owned(),
        }
    }

    fn allowed(setting: &CoordinatorSetting) -> Vec<&str> {
        setting.allowed.iter().map(String::as_str).collect()
    }

    #[test]
    fn the_first_switch_allows_the_chats_own_model_and_off_keeps_the_rest() {
        let (_temporary, store) = test_chat_store();
        assert_eq!(store.read_coordinator_setting(CHAT).unwrap(), None);
        let on = store
            .change_coordinator_setting(CHAT, &switch_on("claude-opus55"))
            .unwrap()
            .unwrap();
        assert!(on.enabled && on.allows("claude-opus55"));
        assert_eq!(allowed(&on), ["claude-opus55"]);
        assert_eq!(on.set_by, CoordinatorSetter::Person);
        store
            .change_coordinator_setting(CHAT, &allow(COORDINATOR_MIXED_KEY))
            .unwrap();
        let off = store
            .change_coordinator_setting(CHAT, &CoordinatorChange::SwitchOff)
            .unwrap()
            .unwrap();
        assert!(!off.enabled && !off.allows("claude-opus55"));
        assert_eq!(allowed(&off), ["claude-opus55", COORDINATOR_MIXED_KEY]);
        let again = store
            .change_coordinator_setting(CHAT, &switch_on("codex-astra"))
            .unwrap()
            .unwrap();
        assert_eq!(allowed(&again), ["claude-opus55", COORDINATOR_MIXED_KEY]);
        assert_eq!(
            independently_reopened_chat_store(&store)
                .read_coordinator_setting(CHAT)
                .unwrap(),
            Some(again)
        );
    }

    /// Narrowing a chat nobody switched on stores nothing, and allowing a
    /// model while the mode is off is refused rather than stored for later.
    #[test]
    fn only_a_switched_on_chat_takes_another_model() {
        let (_temporary, store) = test_chat_store();
        for change in [CoordinatorChange::SwitchOff, disallow("codex-astra")] {
            assert_eq!(
                store.change_coordinator_setting(CHAT, &change).unwrap(),
                None
            );
        }
        assert!(!store.coordinator_path(CHAT).exists());
        assert!(store
            .change_coordinator_setting(CHAT, &allow("codex-astra"))
            .is_err());
        store
            .change_coordinator_setting(CHAT, &switch_on("codex-astra"))
            .unwrap();
        store
            .change_coordinator_setting(CHAT, &CoordinatorChange::SwitchOff)
            .unwrap();
        assert!(store
            .change_coordinator_setting(CHAT, &allow("claude-opus55"))
            .is_err());
        let stored = store.read_coordinator_setting(CHAT).unwrap().unwrap();
        assert_eq!(allowed(&stored), ["codex-astra"]);
        assert!(CoordinatorChange::SwitchOn { own: String::new() }.widens());
        assert!(allow("codex-astra").widens());
        assert!(!CoordinatorChange::SwitchOff.widens());
        assert!(!disallow("codex-astra").widens());
    }

    /// The file holds whether the mode is on, the allowed keys and who set it
    /// last, which may be the chat that started this one; anything else, or
    /// anything in a shape no Mutator writes, reads as an error.
    #[test]
    fn the_sidecar_holds_exactly_the_setting_and_who_set_it() {
        let (_temporary, store) = test_chat_store();
        let parent = "22222222222222222222222222222222";
        let setting = CoordinatorSetting {
            enabled: true,
            inherit_subagent_limits: false,
            allowed: BTreeSet::from(["codex-sol61".to_owned(), COORDINATOR_MIXED_KEY.to_owned()]),
            set_by: CoordinatorSetter::Parent {
                chat: parent.to_owned(),
            },
        };
        store.write_coordinator_setting(CHAT, &setting).unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(store.coordinator_path(CHAT)).unwrap()).unwrap();
        assert_eq!(
            written,
            serde_json::json!({
                "enabled": true,
                "inherit_subagent_limits": false,
                "allowed": ["codex-sol61", "mixed"],
                "set_by": {"kind": "parent", "chat": parent},
            })
        );
        assert_eq!(store.read_coordinator_setting(CHAT).unwrap(), Some(setting));
        let narrowed = store
            .change_coordinator_setting(CHAT, &disallow("codex-sol61"))
            .unwrap()
            .unwrap();
        assert_eq!(narrowed.set_by, CoordinatorSetter::Person);
        for unreadable in [
            r#"{"enabled":true,"allowed":[],"set_by":{"kind":"person"},"budget":3}"#,
            r#"{"enabled":true,"allowed":["Opus 5.5"],"set_by":{"kind":"person"}}"#,
            r#"{"enabled":true,"allowed":[],"set_by":{"kind":"parent","chat":"me"}}"#,
        ] {
            seeddesk_atomic_file::write(store.coordinator_path(CHAT), unreadable).unwrap();
            assert!(
                store.read_coordinator_setting(CHAT).is_err(),
                "{unreadable}"
            );
            assert!(store
                .change_coordinator_setting(CHAT, &disallow("codex-sol61"))
                .is_err());
        }
        let off = store
            .change_coordinator_setting(CHAT, &CoordinatorChange::SwitchOff)
            .unwrap()
            .unwrap();
        assert!(!off.enabled && off.allowed.is_empty());
        assert!(store
            .write_coordinator_setting(
                CHAT,
                &CoordinatorSetting {
                    enabled: true,
                    inherit_subagent_limits: false,
                    allowed: BTreeSet::from(["has space".to_owned()]),
                    set_by: CoordinatorSetter::Person,
                },
            )
            .is_err());
    }

    #[test]
    fn no_model_is_keyed_as_the_mixed_option() {
        for model in crate::AgentModel::DURABLE {
            assert_ne!(model.spec().key, COORDINATOR_MIXED_KEY);
            assert!(valid_coordinator_key(model.spec().key), "{model:?}");
        }
    }

    #[test]
    fn inheritance_defaults_off_and_survives_other_coordinator_changes() {
        let (_temporary, store) = test_chat_store();
        // Existing saved settings have no inheritance field.
        seeddesk_atomic_file::write(
            store.coordinator_path(CHAT),
            r#"{"enabled":true,"allowed":["mixed"],"set_by":{"kind":"person"}}"#,
        )
        .unwrap();
        assert!(
            !store
                .read_coordinator_setting(CHAT)
                .unwrap()
                .unwrap()
                .inherit_subagent_limits
        );
        let change = CoordinatorChange::InheritSubagentLimits { enabled: true };
        assert!(!change.widens());
        store.change_coordinator_setting(CHAT, &change).unwrap();
        store
            .change_coordinator_setting(CHAT, &allow("codex-sol61"))
            .unwrap();
        store
            .change_coordinator_setting(CHAT, &CoordinatorChange::SwitchOff)
            .unwrap();
        assert!(store
            .change_coordinator_setting(
                CHAT,
                &CoordinatorChange::InheritSubagentLimits { enabled: false }
            )
            .is_err());
        store
            .change_coordinator_setting(CHAT, &switch_on("mixed"))
            .unwrap();
        let reopened = independently_reopened_chat_store(&store);
        let setting = reopened.read_coordinator_setting(CHAT).unwrap().unwrap();
        assert!(setting.inherit_subagent_limits);
        assert_eq!(allowed(&setting), ["codex-sol61", "mixed"]);
        reopened
            .change_coordinator_setting(
                CHAT,
                &CoordinatorChange::InheritSubagentLimits { enabled: false },
            )
            .unwrap();
        assert!(
            !store
                .read_coordinator_setting(CHAT)
                .unwrap()
                .unwrap()
                .inherit_subagent_limits
        );
    }
}

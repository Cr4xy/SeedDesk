//! Coordinator authority requires both the chat's setting and every ancestor coordinator to remain
//! enabled; `coordinator_tools.rs` re-checks on every call so revoking a role removes tools
//! mid-process.

use crate::{ChatStore, CoordinatorSetting, ToolRoles};

/// How many coordinators above a chat are followed before the walk gives up
/// and counts the chat as no coordinator. A tree this deep is no tree a
/// person built on purpose, and a cycle of records is cut off here too.
pub const MAX_COORDINATOR_DEPTH: usize = 64;

/// The coordinator setting `identity` acts on, or `None` while it, or any
/// coordinator above it, is not a coordinator.
pub fn coordinator_authority(store: &ChatStore, identity: &str) -> Option<CoordinatorSetting> {
    if store.is_quarantined_or_unreadable(identity) {
        return None;
    }
    let own = store
        .read_coordinator_setting(identity)
        .ok()
        .flatten()
        .filter(|setting| setting.enabled)?;
    let mut chat = identity.to_owned();
    for _ in 0..MAX_COORDINATOR_DEPTH {
        let Ok(Some(record)) = store.read_child_setting(&chat) else {
            return Some(own);
        };
        if store.is_quarantined_or_unreadable(&record.parent) {
            return None;
        }
        let parent_is_coordinator = store
            .read_coordinator_setting(&record.parent)
            .ok()
            .flatten()
            .is_some_and(|setting| setting.enabled);
        if !parent_is_coordinator {
            return None;
        }
        chat = record.parent;
    }
    None
}

/// Root or taken-over chats follow their own auto-merge mode; self-landing children
/// (`lands_itself`) require both their own and their coordinator's mode, while parent-branch
/// children and unreadable records never auto-merge.
pub fn auto_merge_in_effect(store: &ChatStore, identity: &str) -> bool {
    if store.is_quarantined_or_unreadable(identity) {
        return false;
    }
    auto_merge_chain_in_effect(identity, |chat| {
        if store.is_quarantined_or_unreadable(chat) {
            return None;
        }
        Some((
            store.read_chat_auto_merge(chat),
            store.read_child_setting(chat).ok()?,
        ))
    })
}

/// [`auto_merge_in_effect`] over any source of each chat's own mode and child
/// record; `None` is a chat that source cannot read, which has no mode in
/// effect. A window answers from the rows it holds, a host from the store.
pub fn auto_merge_chain_in_effect(
    identity: &str,
    mut read: impl FnMut(&str) -> Option<(bool, Option<crate::ChildSetting>)>,
) -> bool {
    let mut chat = identity.to_owned();
    for _ in 0..MAX_COORDINATOR_DEPTH {
        let Some((own, record)) = read(&chat) else {
            return false;
        };
        if !own {
            return false;
        }
        match record {
            None => return true,
            Some(record) if record.is_taken_over() => return true,
            Some(record) if record.lands_itself => chat = record.parent,
            Some(_) => return false,
        }
    }
    false
}

pub fn tool_roles(store: &ChatStore, identity: &str) -> ToolRoles {
    let quarantine = match store.quarantine_state(identity) {
        crate::store::QuarantineState::Absent => None,
        crate::store::QuarantineState::Unreadable => {
            Some(crate::coordinator_tools::QuarantineToolRole::Unreadable)
        }
        crate::store::QuarantineState::Quarantine(_) => {
            Some(crate::coordinator_tools::QuarantineToolRole::Active)
        }
    };
    if quarantine.is_some() {
        return ToolRoles {
            quarantine,
            ..Default::default()
        };
    }
    ToolRoles {
        quarantine: None,
        coordinator: coordinator_authority(store, identity).is_some(),
        child: matches!(store.read_child_setting(identity), Ok(Some(_))),
        maintainer: false,
    }
}

/// Coordinator model choices in picker order, filtered by enabled providers; unknown or retired
/// keys stay stored but are not advertised.
pub fn coordinator_models(
    store: &ChatStore,
    identity: &str,
    enabled: &std::collections::BTreeSet<crate::Backend>,
) -> Vec<String> {
    let Some(authority) = coordinator_authority(store, identity) else {
        return Vec::new();
    };
    coordinator_choices(&authority, enabled)
        .into_iter()
        .map(|choice| choice.diagnostic_name().to_owned())
        .collect()
}

/// The catalog's choices admitted by both the person's permissions and the
/// current account evidence. The host and fleet report use this same rule.
pub fn coordinator_choices(
    authority: &CoordinatorSetting,
    enabled: &std::collections::BTreeSet<crate::Backend>,
) -> Vec<crate::PickerChoice> {
    let security = if crate::AgentModel::ALL.into_iter().any(|model| {
        model.is_security_model()
            && model
                .backend()
                .is_some_and(|backend| enabled.contains(&backend))
            && authority.allows(model.spec().key)
    }) {
        crate::SecurityOffer::current(crate::now_unix_ms())
    } else {
        crate::SecurityOffer::default()
    };
    crate::PickerChoice::ALL
        .into_iter()
        .filter(|choice| authority.allows(choice.key()))
        .filter(|choice| match choice {
            crate::PickerChoice::Single(model) => crate::model_offered(*model, enabled, security),
            crate::PickerChoice::Mixed => true,
        })
        .collect()
}

/// Whether `parent` started `child` and still has the right to act on it.
pub fn coordinates(store: &ChatStore, parent: &str, child: &str) -> bool {
    matches!(store.read_child_setting(child), Ok(Some(record)) if record.parent == parent)
}

/// `chat` and every chat a coordinator below it started, `chat` first,
/// each once.
pub fn subtree(store: &ChatStore, chat: &str) -> Vec<String> {
    walk_subtree(store, chat, |_| true)
}

/// [`subtree`] without the chats the person took over and everything below
/// them: what a coordinator acting on `chat` still controls. A chat the
/// person wrote into is theirs, and so is what it started.
pub fn controlled_subtree(store: &ChatStore, chat: &str) -> Vec<String> {
    walk_subtree(store, chat, |child| {
        !matches!(
            store.read_child_setting(child),
            Ok(Some(setting)) if setting.is_taken_over()
        )
    })
}

fn walk_subtree(store: &ChatStore, chat: &str, follow: impl Fn(&str) -> bool) -> Vec<String> {
    let mut found = vec![chat.to_owned()];
    let mut next = 0;
    while next < found.len() {
        let parent = found[next].clone();
        next += 1;
        for child in store.coordinator_children(&parent).unwrap_or_default() {
            if !found.contains(&child) && follow(&child) {
                found.push(child);
            }
        }
    }
    found
}

/// Trusted host refusal for controls a quarantined or unreadable-quarantine chat cannot use.
pub(crate) fn quarantine_refusal(store: &ChatStore, identity: &str) -> Option<&'static str> {
    tool_roles(store, identity)
        .quarantine
        .map(crate::coordinator_tools::QuarantineToolRole::refusal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_chat_store;
    use crate::{ChildGateMode, ChildSetting, CoordinatorSetter};
    use std::collections::BTreeSet;

    const ROOT: &str = "0123456789abcdef0123456789abcdef";
    const MIDDLE: &str = "fedcba9876543210fedcba9876543210";
    const LEAF: &str = "00112233445566778899aabbccddeeff";

    #[test]
    fn daybreak_coordinator_choices_require_access_and_explicit_model_permission() {
        use crate::{AccountProvider, AccountsStore, AgentModel, PickerChoice};
        let accounts = AccountsStore::discover(AccountProvider::Codex).unwrap();
        let model = AgentModel::CodexSol6Blue;
        let stronger = AgentModel::CodexAstraBlue;
        let mut authority = CoordinatorSetting {
            enabled: true,
            inherit_subagent_limits: false,
            allowed: [model.spec().key.to_owned(), "mixed".into()].into(),
            set_by: CoordinatorSetter::Person,
        };
        let enabled = crate::Backend::ALL.into();
        assert_eq!(
            coordinator_choices(&authority, &enabled),
            [PickerChoice::Mixed]
        );
        assert!(crate::require_security_model_access(model, crate::now_unix_ms()).is_err());
        let record = |access| {
            accounts
                .record_reading(
                    crate::DEFAULT_ACCOUNT,
                    Ok(crate::AccountReading {
                        probe_unix_ms: crate::now_unix_ms(),
                        label: "Codex".into(),
                        identity: None,
                        windows: Vec::new(),
                        limit_resets_available: None,
                        credits_balance: None,
                        codex_capacity: None,
                        model_access: Some(access),
                    }),
                )
                .unwrap()
        };
        let mut access = seeddesk_workflow::provider_accounts::ModelAccess {
            read_unix_ms: crate::now_unix_ms(),
            models: [(model.id().into(), Some(vec!["daybreakBlue".into()]))].into(),
            error: None,
        };
        record(access.clone());
        assert_eq!(
            coordinator_choices(&authority, &enabled),
            [PickerChoice::Single(model), PickerChoice::Mixed]
        );
        crate::require_security_model_access(model, crate::now_unix_ms()).unwrap();
        access
            .models
            .insert(stronger.id().into(), Some(vec!["daybreakBlue".into()]));
        record(access);
        // A newly available stronger model never gains permission implicitly.
        assert_eq!(
            coordinator_choices(&authority, &enabled),
            [PickerChoice::Mixed]
        );
        authority.allowed.insert(stronger.spec().key.into());
        assert_eq!(
            coordinator_choices(&authority, &enabled),
            [PickerChoice::Single(stronger), PickerChoice::Mixed]
        );
        assert_eq!(
            coordinator_choices(&authority, &BTreeSet::new()),
            [PickerChoice::Mixed]
        );
        accounts
            .record_reading(crate::DEFAULT_ACCOUNT, Err(anyhow::anyhow!("offline")))
            .unwrap();
        assert_eq!(
            coordinator_choices(&authority, &enabled),
            [PickerChoice::Mixed]
        );
        assert!(crate::require_security_model_access(model, crate::now_unix_ms()).is_err());
    }

    fn coordinator(store: &ChatStore, identity: &str, enabled: bool, by: CoordinatorSetter) {
        store
            .write_coordinator_setting(
                identity,
                &CoordinatorSetting {
                    enabled,
                    inherit_subagent_limits: false,
                    allowed: BTreeSet::from(["mixed".to_owned()]),
                    set_by: by,
                },
            )
            .unwrap();
    }

    #[test]
    fn switching_a_coordinator_off_switches_its_subtree_off() {
        let (_temporary, store) = test_chat_store();
        assert_eq!(tool_roles(&store, ROOT), ToolRoles::default());
        coordinator(&store, ROOT, true, CoordinatorSetter::Person);
        store
            .write_child_setting(
                MIDDLE,
                &ChildSetting::new(ROOT, ChildGateMode::NoGates, false),
            )
            .unwrap();
        store
            .write_child_setting(
                LEAF,
                &ChildSetting::new(MIDDLE, ChildGateMode::NoGates, false),
            )
            .unwrap();
        coordinator(
            &store,
            MIDDLE,
            true,
            CoordinatorSetter::Parent {
                chat: ROOT.to_owned(),
            },
        );
        assert_eq!(
            tool_roles(&store, MIDDLE),
            ToolRoles {
                quarantine: None,
                coordinator: true,
                child: true,
                maintainer: false,
            }
        );
        assert_eq!(
            tool_roles(&store, LEAF),
            ToolRoles {
                quarantine: None,
                coordinator: false,
                child: true,
                maintainer: false,
            }
        );
        assert!(coordinates(&store, ROOT, MIDDLE));
        assert!(!coordinates(&store, ROOT, LEAF));
        assert_eq!(subtree(&store, ROOT), [ROOT, MIDDLE, LEAF]);
        assert_eq!(controlled_subtree(&store, ROOT), [ROOT, MIDDLE, LEAF]);

        store.take_over_child(MIDDLE, 1).unwrap();
        assert_eq!(controlled_subtree(&store, ROOT), [ROOT]);
        assert_eq!(subtree(&store, ROOT), [ROOT, MIDDLE, LEAF]);
        assert_eq!(controlled_subtree(&store, MIDDLE), [MIDDLE, LEAF]);

        coordinator(&store, ROOT, false, CoordinatorSetter::Person);
        assert!(coordinator_authority(&store, ROOT).is_none());
        assert!(
            coordinator_authority(&store, MIDDLE).is_none(),
            "a coordinator below one switched off is off too"
        );
    }
    #[test]
    fn a_landing_childs_auto_merge_follows_every_coordinator_above_it() {
        let (_temporary, store) = test_chat_store();
        let landing = |parent: &str| ChildSetting {
            lands_itself: true,
            ..ChildSetting::new(parent, ChildGateMode::Mandatory, false)
        };
        store.write_child_setting(MIDDLE, &landing(ROOT)).unwrap();
        store.write_child_setting(LEAF, &landing(MIDDLE)).unwrap();
        for chat in [ROOT, MIDDLE, LEAF] {
            store.write_chat_auto_merge(chat, true).unwrap();
        }
        for chat in [ROOT, MIDDLE, LEAF] {
            assert!(auto_merge_in_effect(&store, chat), "{chat}");
        }

        // Stopping the root pauses the whole landing subtree; its own marks
        // stay, so starting the root again resumes them.
        store.write_chat_auto_merge(ROOT, false).unwrap();
        for chat in [ROOT, MIDDLE, LEAF] {
            assert!(!auto_merge_in_effect(&store, chat), "{chat}");
        }
        assert!(store.read_chat_auto_merge(LEAF));
        store.write_chat_auto_merge(ROOT, true).unwrap();
        assert!(auto_merge_in_effect(&store, LEAF));

        store.write_chat_auto_merge(MIDDLE, false).unwrap();
        assert!(auto_merge_in_effect(&store, ROOT));
        assert!(!auto_merge_in_effect(&store, MIDDLE));
        assert!(!auto_merge_in_effect(&store, LEAF));

        store.take_over_child(LEAF, 1).unwrap();
        assert!(auto_merge_in_effect(&store, LEAF));
        store.write_chat_auto_merge(MIDDLE, true).unwrap();

        // A child whose work goes to its parent's branch never merges by
        // itself, whatever its stored mark says.
        store
            .write_child_setting(
                MIDDLE,
                &ChildSetting::new(ROOT, ChildGateMode::Mandatory, false),
            )
            .unwrap();
        assert!(!auto_merge_in_effect(&store, MIDDLE));
    }

    #[test]
    fn allowed_models_follow_the_picker_and_enabled_providers() {
        let (_temporary, store) = test_chat_store();
        let enabled = crate::Backend::ALL.into();
        let offered = crate::PickerGrid::offering(&enabled)
            .choices()
            .collect::<Vec<_>>();
        let selected = [offered[0], offered[2], crate::PickerChoice::Mixed];
        store
            .write_coordinator_setting(
                ROOT,
                &CoordinatorSetting {
                    enabled: true,
                    inherit_subagent_limits: false,
                    allowed: selected
                        .iter()
                        .map(|choice| choice.key().to_owned())
                        .chain(["unknown-future-model".to_owned()])
                        .collect(),
                    set_by: CoordinatorSetter::Person,
                },
            )
            .unwrap();
        assert_eq!(
            coordinator_models(&store, ROOT, &enabled),
            selected.map(|choice| choice.diagnostic_name().to_owned())
        );
        assert_eq!(
            coordinator_models(&store, ROOT, &Default::default()),
            ["mixed"]
        );
        store
            .change_coordinator_setting(ROOT, &crate::CoordinatorChange::SwitchOff)
            .unwrap();
        assert!(coordinator_models(&store, ROOT, &enabled).is_empty());
    }

    #[test]
    fn quarantine_overrides_all_roles_blocks_auto_merge_and_refuses_coordinator_escalation() {
        let (_temporary, store) = test_chat_store();
        coordinator(&store, ROOT, true, CoordinatorSetter::Person);
        store.write_chat_auto_merge(ROOT, true).unwrap();
        let landing = ChildSetting {
            lands_itself: true,
            ..ChildSetting::new(ROOT, ChildGateMode::Mandatory, false)
        };
        store.write_child_setting(MIDDLE, &landing).unwrap();
        store.write_chat_auto_merge(MIDDLE, true).unwrap();
        assert!(auto_merge_in_effect(&store, ROOT));
        assert!(auto_merge_in_effect(&store, MIDDLE));

        // Quarantine ROOT: takes precedence over coordinator/child and kills auto-merge.
        let record = crate::store::QuarantineRecord {
            schema: 1,
            role: crate::store::QuarantineRole::CodeReview,
            source: crate::store::QuarantineSource::ExternalBundle {
                label: "Untrusted bundle".into(),
            },
            bundle_id: "fedcba9876543210fedcba9876543210".into(),
            review_group_id: None,
            model: seeddesk_workflow::agent_models::MODELS[0].key.into(),
            created_unix_ms: 100,
        };
        store.write_quarantine_record(ROOT, &record).unwrap();
        assert_eq!(
            tool_roles(&store, ROOT),
            ToolRoles {
                quarantine: Some(crate::coordinator_tools::QuarantineToolRole::Active),
                ..Default::default()
            }
        );
        assert!(coordinator_authority(&store, ROOT).is_none());
        assert!(!auto_merge_in_effect(&store, ROOT));
        assert!(!auto_merge_in_effect(&store, MIDDLE));
        assert!(quarantine_refusal(&store, ROOT).is_some());
        assert!(store.write_chat_auto_merge(ROOT, true).is_err());
        assert!(store
            .change_coordinator_setting(
                ROOT,
                &crate::CoordinatorChange::SwitchOn {
                    own: seeddesk_workflow::agent_models::MODELS[0].key.into(),
                },
            )
            .is_err());
        // Turning coordinator off and clearing auto-merge remains permitted.
        store
            .change_coordinator_setting(ROOT, &crate::CoordinatorChange::SwitchOff)
            .unwrap();
        store.write_chat_auto_merge(ROOT, false).unwrap();

        // Corrupt/unreadable quarantine sidecar fails closed to Unreadable.
        seeddesk_atomic_file::write(store.quarantine_path(LEAF), b"{not valid json").unwrap();
        assert_eq!(
            tool_roles(&store, LEAF),
            ToolRoles {
                quarantine: Some(crate::coordinator_tools::QuarantineToolRole::Unreadable),
                ..Default::default()
            }
        );
        assert!(quarantine_refusal(&store, LEAF).is_some());
        assert!(!auto_merge_in_effect(&store, LEAF));
    }
}

use super::super::portal_test_support::{portal_binding_and_route, published_notification};
use super::*;
use crate::notification_portal::{
    lifetime::{Approval, RetainedScope, Selection},
    Actions,
};
use seeddesk_core::dbus::{owned_value::OwnedValue, Value};

const INST: &str = "0123456789abcdef0123456789abcdef";
const SOURCE: &str = "desktop:Editor.App";

fn add(g: &mut GenerationState, id: &str) -> (notifications::NotificationKey, u64) {
    let scope = RetainedScope::Installed("Editor.App".into());
    let key = g
        .portal_notifications
        .lookup_id(&scope, id)
        .map(|r| r.key().clone())
        .unwrap_or_else(|| g.portal_notifications.next_key(INST).unwrap());
    let target = OwnedValue::from_value(&Value::Str("private target".into())).unwrap();
    let actions: Actions = serde_json::from_value(serde_json::json!({
        "default_action": {"name": "app.open", "target": target}, "buttons": []
    }))
    .unwrap();
    let (binding, route) = portal_binding_and_route("Editor.App", 31, 40);
    let ins = g
        .portal_notifications
        .upsert(
            scope,
            id.into(),
            key.clone(),
            actions,
            Some(binding),
            Some(route),
        )
        .unwrap();
    let note = published_notification(INST, key.id, "Historical", 1, Vec::new());
    let out = accept_portal_notification(
        g,
        &PersistentState::default(),
        note,
        ins.revision,
        SOURCE.into(),
        0,
        true,
    )
    .unwrap();
    assert!(out.retained && out.retired.is_empty());
    (key, ins.revision)
}

fn inv<'a>(
    g: &'a GenerationState,
    key: &notifications::NotificationKey,
    rev: u64,
) -> Option<crate::notification_portal::lifetime::Invocation<'a>> {
    g.portal_notifications.invoke(key, rev, Selection::Default)
}

#[test]
fn restored_portal_metadata_migration_and_validation_invariants() {
    let mut gen = GenerationState::default();
    let (key, rev) = add(&mut gen, "opaque/Δ");
    assert!(inv(&gen, &key, rev).is_some());
    let enc = serde_json::to_value(&gen).unwrap();
    let mut restored: GenerationState = serde_json::from_value(enc.clone()).unwrap();
    validate(&restored).unwrap();
    assert!(
        serde_json::to_value(&restored).unwrap() == enc
            && restored.notifications == gen.notifications
    );
    let mut state = super::super::tests::desk_state();
    write_generation_state(&mut state, restored.clone());
    validate_private_state(&state).unwrap();
    // Restore clears dispatch approval until independent revalidation.
    assert!(inv(&restored, &key, rev).is_none());
    restored.portal_notifications.revalidate(|_| Approval {
        source_allowed: true,
        binding_current: true,
        route_current: false,
    });
    let got = inv(&restored, &key, rev).unwrap();
    assert!(
        got.route.is_none()
            && got.action.unwrap().target().unwrap().to_value().unwrap()
                == Value::Str("private target".into())
    );

    // Foreign provenance, wrong origin/revision, inactive item, withdrawn metadata, and orphaned metadata fail.
    for (path, val) in [
        ("prov", serde_json::json!("desktop:Other.App")),
        ("origin", serde_json::json!({"kind": "external"})),
        (
            "origin",
            serde_json::json!({"kind": "portal", "revision": 2}),
        ),
    ] {
        let mut bad = enc.clone();
        if path == "prov" {
            bad["notification_policy"]["provenance"][0]["source"] = val;
            let mut s = super::super::tests::desk_state();
            s.generation_state = bad.clone().into();
            assert!(validate_private_state(&s).is_err());
        } else {
            bad["notifications"]["items"][0]["origin"] = val;
        }
        assert!(validate(&serde_json::from_value(bad).unwrap()).is_err());
    }
    let (mut inactive, mut withdrawn) = (gen.clone(), gen.clone());
    inactive.notifications.items[0].active = false;
    withdrawn
        .portal_notifications
        .withdraw(&RetainedScope::Installed("Editor.App".into()), "opaque/Δ");
    gen.notifications.items.clear();
    assert!(
        validate(&inactive).is_err() && validate(&withdrawn).is_err() && validate(&gen).is_err()
    );
}

#[test]
fn archive_pruning_and_cow_reconciliation_invariants() {
    let mut gen = GenerationState::default();
    let ((first, _), (second, _)) = (add(&mut gen, "first"), add(&mut gen, "second"));
    let mut state = super::super::tests::desk_state();
    write_generation_state(&mut state, gen);
    update_generation_state(&mut state, |g| {
        let i = g
            .notifications
            .items
            .iter()
            .position(|r| r.notification.key == first)
            .unwrap();
        g.notifications.remove(i);
    });
    let held = generation_state(&state);
    assert!(
        held.portal_notifications.lookup(&first).is_none()
            && held.portal_notifications.lookup(&second).is_some()
    );
    validate(&held).unwrap();
    let mut owned = owned_generation_state(&state);
    owned.notifications.items.clear();
    owned.notifications.popups.clear();
    write_generation_state_if_changed(&mut state, owned);
    let held = generation_state(&state);
    assert!(
        held.portal_notifications.is_empty()
            && held.portal_notifications.next_key(INST).unwrap().id > second.id
    );
    validate_notification_policy(&held).unwrap();
    validate(&held).unwrap();

    // CoW reconciliation shares unchanged targets and isolates mutated candidates.
    let mut active = GenerationState::default();
    let (key, _) = add(&mut active, "id");
    let mut cand = active.clone();
    let ptr = active.portal_notifications.lookup(&key).unwrap().actions();
    reconcile_archive(&mut cand);
    assert!(std::ptr::eq(
        ptr,
        cand.portal_notifications.lookup(&key).unwrap().actions()
    ));
    cand.notifications.items[0].active = false;
    reconcile_archive(&mut cand);
    validate(&cand).unwrap();
    assert!(
        cand.portal_notifications.lookup(&key).unwrap().withdrawn()
            && !active
                .portal_notifications
                .lookup(&key)
                .unwrap()
                .withdrawn()
    );
}

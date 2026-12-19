use super::super::portal_test_support::{portal_binding_and_route, portal_note};
use super::*;
use crate::notification_portal::{
    lifetime::{Selection, Upsert},
    Actions,
};
use seeddesk_core::dbus::{owned_value::OwnedValue, Value};

const INST: &str = "0123456789abcdef0123456789abcdef";

fn admission(id: &str, birth: u64) -> AdmittedSource {
    let (binding, route) = portal_binding_and_route(id, 21, birth);
    AdmittedSource {
        scope: RetainedScope::Installed(id.into()),
        binding,
        route,
    }
}
fn note(id: &str, title: &str) -> Notification {
    portal_note(id, title, "urgent", None)
}
fn rich(id: &str, target_bytes: usize) -> Notification {
    let target = OwnedValue::from_value(&Value::Str("x".repeat(target_bytes))).unwrap();
    let buttons: Vec<_> = (0..4)
        .map(|i| serde_json::json!({"label": format!("Choice {i}"), "action": {"name": "app.choose", "target": target}}))
        .collect();
    serde_json::from_value(serde_json::json!({
        "id": id,
        "presentation": {"title": "Typed", "body": "Body", "priority": "urgent", "icon": null},
        "actions": {"default_action": {"name": "app.open", "target": target}, "buttons": buttons}
    }))
    .unwrap()
}
fn inv<'a>(
    g: &'a GenerationState,
    k: &notifications::NotificationKey,
    rev: u64,
) -> Option<crate::notification_portal::lifetime::Invocation<'a>> {
    g.portal_notifications.invoke(k, rev, Selection::Default)
}
fn add_ed(
    g: &mut GenerationState,
    p: &PersistentState,
    n: Notification,
    sup: bool,
) -> Result<Delivery> {
    add(
        g,
        p,
        admission("Editor.App", 22),
        n,
        "Trusted Editor",
        INST,
        0,
        sup,
    )
}
fn deliver(g: &mut GenerationState, p: &PersistentState, id: &str, title: &str) -> Upsert {
    add_ed(g, p, note(id, title), true)
        .unwrap()
        .retained
        .unwrap()
}
fn accept_legacy(g: &mut GenerationState, key: notifications::NotificationKey, title: &str) {
    let ev = notifications::NotificationEvent::Notify {
        notification: publication(key, "Legacy", &note("unused", title)),
        fresh: true,
    };
    g.notifications.accept(ev, 0, None, true, false, false);
}
fn valid(g: &GenerationState) {
    assert!(g.notifications.valid());
    validate_notification_policy(g).unwrap();
    super::super::portal_notifications::validate(g).unwrap();
}

#[test]
fn delivery_replacement_modes_suppression_and_withdrawal_invariants() {
    let mut g = GenerationState::default();
    let normal = PersistentState::default();
    let first = add_ed(&mut g, &normal, rich("opaque/Δ", 12), true)
        .unwrap()
        .retained
        .unwrap();
    let pn = &g.notifications.items[0].notification;
    assert!(pn.app_name == "Trusted Editor" && pn.desktop_entry.is_none());
    assert_eq!(
        (pn.actions.len(), pn.actions[3].key.as_str()),
        (4, button_key(3).as_str())
    );
    let saved = g.portal_notifications.lookup(&first.key).unwrap();
    assert_eq!(saved.actions().default_action().unwrap().name(), "app.open");
    assert_eq!(
        saved.actions().buttons()[3]
            .action()
            .target()
            .unwrap()
            .to_value()
            .unwrap(),
        Value::Str("x".repeat(12))
    );
    let rep = add(
        &mut g,
        &normal,
        admission("Editor.App", 33),
        note("opaque/Δ", "Changed"),
        "New",
        INST,
        1,
        true,
    )
    .unwrap()
    .retained
    .unwrap();
    assert!(rep.key == first.key && rep.replaced && rep.revision > first.revision);
    assert_eq!(
        g.portal_notifications
            .lookup(&first.key)
            .unwrap()
            .route()
            .unwrap()
            .caller
            .start_ticks,
        33
    );
    assert!(inv(&g, &first.key, first.revision).is_none());
    valid(&g);

    // Off retains archive without consuming revision/capacity; re-add increments revision.
    let mut g = GenerationState::default();
    let first = deliver(&mut g, &normal, "same", "Old");
    let mut off = normal.clone();
    off.notification_preferences
        .insert("desktop:Editor.App".into(), NotificationMode::Off);
    assert!(add_ed(&mut g, &off, rich("same", 6000), false)
        .unwrap()
        .retained
        .is_none());
    assert!(add_ed(&mut g, &off, note("fresh-off", "Suppressed"), false)
        .unwrap()
        .retained
        .is_none());
    assert!(g
        .portal_notifications
        .lookup(&first.key)
        .unwrap()
        .withdrawn());
    let next = deliver(&mut g, &normal, "same", "Re-added");
    assert_eq!((&next.key, next.revision), (&first.key, first.revision + 1));

    // Scoped withdrawal is idempotent and isolates other scopes.
    let other = add(
        &mut g,
        &normal,
        admission("Other.App", 44),
        note("same", "Other"),
        "Other",
        INST,
        0,
        true,
    )
    .unwrap()
    .retained
    .unwrap();
    let scope = RetainedScope::Installed("Editor.App".into());
    remove(&mut g, &scope, "same").unwrap();
    remove(&mut g, &scope, "missing").unwrap();
    assert!(inv(&g, &next.key, next.revision).is_none());
    assert!(inv(&g, &other.key, other.revision).is_some());
    valid(&g);
}

#[test]
fn delivery_eviction_budget_collisions_and_presentation_validation() {
    let normal = PersistentState::default();
    let mut col = GenerationState::default();
    accept_legacy(
        &mut col,
        notifications::NotificationKey {
            instance: INST.into(),
            id: 1,
        },
        "Existing",
    );
    assert!(add_ed(&mut col, &normal, note("collide", "Blocked"), false).is_err());

    let mut g = GenerationState::default();
    let legacy_key = notifications::NotificationKey {
        instance: "f".repeat(32),
        id: 1,
    };
    accept_legacy(&mut g, legacy_key.clone(), "Oldest");
    let first = deliver(&mut g, &normal, "0", "First");
    for id in 1..MAX_NOTIFICATION_HISTORY - 1 {
        deliver(&mut g, &normal, &id.to_string(), "Portal");
    }
    assert_eq!(
        add_ed(&mut g, &normal, note("evict-legacy", "New"), true)
            .unwrap()
            .retired,
        vec![legacy_key]
    );
    let next = deliver(&mut g, &normal, "evict-portal", "Newest");
    assert!(g.portal_notifications.lookup(&first.key).is_none());
    let readded = deliver(&mut g, &normal, "0", "Fresh");
    assert!(readded.key.id > next.key.id && readded.revision > next.revision);
    valid(&g);

    // Budget exhaustion keeps CoW pointers and counters unchanged.
    let mut g = GenerationState::default();
    for id in 0..8 {
        add_ed(&mut g, &normal, rich(&id.to_string(), 6000), true).unwrap();
    }
    let ptr = g.portal_notifications.records()[0].actions() as *const Actions;
    assert!(add_ed(&mut g, &normal, rich("over", 6000), false).is_err());
    assert!(std::ptr::eq(
        ptr,
        g.portal_notifications.records()[0].actions()
    ));
    let fit = deliver(&mut g, &normal, "small", "Fits");
    assert_eq!((fit.key.id, fit.revision), (9, 9));

    // Foreign scope and presentation button mismatch fail closed.
    let mut foreign = admission("Editor.App", 22);
    foreign.scope = RetainedScope::Installed("Other.App".into());
    assert!(add(
        &mut g,
        &normal,
        foreign,
        note("new", "Rejected"),
        "Trusted",
        INST,
        0,
        false
    )
    .is_err());

    let mut g = GenerationState::default();
    add_ed(&mut g, &normal, rich("typed", 12), true).unwrap();
    for change in 0..3 {
        let mut cand = g.clone();
        let acts = &mut cand.notifications.items[0].notification.actions;
        match change {
            0 => acts[0].key = button_key(1),
            1 => acts[0].label = "Different".into(),
            _ => {
                acts.pop();
            }
        }
        assert!(super::super::portal_notifications::validate(&cand).is_err());
    }
}

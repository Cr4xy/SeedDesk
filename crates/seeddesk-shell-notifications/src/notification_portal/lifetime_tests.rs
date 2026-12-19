use super::*;
use seeddesk_core::{dbus::owned_value::OwnedValue, dbus::Value};
use serde_json::{json, Value as Json};

const ARCHIVE: &str = "0123456789abcdef0123456789abcdef";

fn scope(id: &str) -> RetainedScope {
    RetainedScope::Registered(id.into())
}

fn binding(scope: &RetainedScope, fingerprint: char) -> ActivationBinding {
    let recipe_fingerprint = fingerprint.to_string().repeat(64);
    let image_revision = "1".repeat(64).parse().unwrap();
    match scope {
        RetainedScope::Registered(id) => ActivationBinding::Registered {
            application_id: id.clone(),
            recipe_fingerprint,
            image_revision,
        },
        RetainedScope::Installed(id) => ActivationBinding::Installed {
            desktop_id: id.clone(),
            recipe_fingerprint,
            image_revision,
        },
    }
}

fn route(launch: u32) -> LiveRoute {
    LiveRoute {
        bus_instance: format!("{:032x}", launch * 3 + 1),
        service_instance: format!("{:032x}", launch * 3 + 2),
        sender: ":1.7".into(),
        caller: ProcessReference {
            pid: 100,
            start_ticks: u64::from(launch) + 1,
        },
        helper_instance: format!("{:032x}", launch * 3 + 3),
        helper: ProcessReference {
            pid: 200,
            start_ticks: u64::from(launch) + 1,
        },
    }
}

fn actions(name: &str, target: Value) -> Actions {
    serde_json::from_value(json!({
        "default_action": { "name": name, "target": OwnedValue::from_value(&target).unwrap() },
        "buttons": [{ "label": "Reply", "action": { "name": "app.reply", "target": null } }]
    }))
    .unwrap()
}

fn add(
    model: &mut RetainedNotifications,
    scope: &RetainedScope,
    id: &str,
    actions: Actions,
    launch: u32,
) -> Upsert {
    let key = model
        .lookup_id(scope, id)
        .map(|record| record.key().clone())
        .unwrap_or_else(|| model.next_key(ARCHIVE).unwrap());
    model
        .upsert(
            scope.clone(),
            id.into(),
            key,
            actions,
            Some(binding(scope, 'a')),
            Some(route(launch)),
        )
        .unwrap()
}

fn approved(_: &RetainedRecord) -> Approval {
    Approval {
        source_allowed: true,
        binding_current: true,
        route_current: true,
    }
}

#[test]
fn same_application_replacement_across_launch_routes_preserves_key_and_retires_revision() {
    let mut model = RetainedNotifications::default();
    let scope = scope("mail");
    let first = add(
        &mut model,
        &scope,
        "opaque/Δ",
        actions("app.open", Value::Str("old".into())),
        1,
    );
    let second = add(
        &mut model,
        &scope,
        "opaque/Δ",
        actions("app.open", Value::Str("new".into())),
        2,
    );
    assert_eq!(model.len(), 1);
    assert!(second.replaced);
    assert_eq!(first.key, second.key);
    assert!(first.revision < second.revision);
    assert!(model
        .invoke(&first.key, first.revision, Selection::Default)
        .is_none());
    let current = model
        .invoke(&second.key, second.revision, Selection::Default)
        .unwrap();
    assert_eq!(
        current
            .action
            .unwrap()
            .target()
            .unwrap()
            .to_value()
            .unwrap(),
        Value::Str("new".into())
    );
    assert_eq!(current.route, Some(&route(2)));
    // A late disconnect from the old launch must not touch the replacement.
    assert_eq!(
        model.sender_disconnected(&route(1).bus_instance, ":1.7", route(1).caller),
        0
    );
    assert_eq!(
        model.helper_disconnected(&route(1).helper_instance, route(1).helper),
        0
    );
    assert_eq!(model.lookup(&second.key).unwrap().route(), Some(&route(2)));
}

#[test]
fn identical_opaque_ids_and_unique_names_never_cross_application_scopes() {
    let mut model = RetainedNotifications::default();
    let first_scope = scope("same.name");
    let installed = RetainedScope::Installed("same.name".into());
    let other = scope("different.name");
    let first = add(&mut model, &first_scope, "same-ID", Actions::default(), 1);
    let second = add(&mut model, &installed, "same-ID", Actions::default(), 2);
    let third = add(&mut model, &other, "same-ID", Actions::default(), 3);
    assert_eq!(model.len(), 3);
    assert_ne!(first.key, second.key);
    assert_ne!(second.key, third.key);
    assert_eq!(
        model.sender_disconnected(&route(1).bus_instance, ":1.7", route(1).caller),
        1
    );
    assert_eq!(model.lookup(&second.key).unwrap().route(), Some(&route(2)));
    assert_eq!(model.lookup(&third.key).unwrap().route(), Some(&route(3)));
    assert_eq!(
        model.withdraw(&first_scope, "same-ID"),
        Some(first.key.clone())
    );
    assert!(model
        .invoke(&first.key, first.revision, Selection::Default)
        .is_none());
    assert!(model
        .invoke(&second.key, second.revision, Selection::Default)
        .is_some());
    assert!(model
        .invoke(&third.key, third.revision, Selection::Default)
        .is_some());
    assert_eq!(model.withdraw(&scope("unrelated"), "same-ID"), None);
}

#[test]
fn sender_and_helper_death_preserve_exported_actions_and_activation_binding() {
    let mut model = RetainedNotifications::default();
    let scope = scope("mail");
    let declared = actions("app.open", Value::Uint64(u64::MAX));
    let first = add(&mut model, &scope, "one", declared.clone(), 1);
    let second = add(&mut model, &scope, "two", declared.clone(), 2);
    let first_route = route(1);
    assert_eq!(
        model.sender_disconnected(
            &first_route.bus_instance,
            ":1.7",
            ProcessReference {
                pid: 100,
                start_ticks: 999
            }
        ),
        0
    );
    assert_eq!(
        model.sender_disconnected(&first_route.bus_instance, ":1.7", first_route.caller),
        1
    );
    let second_route = route(2);
    assert_eq!(
        model.helper_disconnected(&second_route.helper_instance, second_route.helper),
        1
    );
    for item in [first, second] {
        let record = model.lookup(&item.key).unwrap();
        assert_eq!(record.actions(), &declared);
        assert_eq!(record.binding(), Some(&binding(&scope, 'a')));
        assert_eq!(record.actionability(), Actionability::Activatable);
        let invocation = model
            .invoke(&item.key, item.revision, Selection::Default)
            .unwrap();
        assert!(invocation.route.is_none());
        assert_eq!(invocation.action.unwrap().name(), "app.open");
        assert!(invocation.binding.is_some());
    }
    // A whole service disappearing has the same metadata-preserving behavior.
    let third = add(&mut model, &scope, "three", declared, 3);
    assert_eq!(
        model.service_disconnected(&route(3).bus_instance, &route(3).service_instance),
        1
    );
    assert_eq!(
        model.lookup(&third.key).unwrap().actionability(),
        Actionability::Activatable
    );
}

#[test]
fn withdraw_readd_and_archive_prune_refuse_stale_clicks() {
    let mut model = RetainedNotifications::default();
    let scope = scope("mail");
    let first = add(&mut model, &scope, "id", Actions::default(), 1);
    assert!(model.withdraw(&scope, "id").is_some());
    assert!(model.lookup(&first.key).unwrap().withdrawn());
    model.revalidate(approved);
    assert!(model
        .invoke(&first.key, first.revision, Selection::Default)
        .is_none());
    let replacement = add(&mut model, &scope, "id", Actions::default(), 2);
    assert_eq!(replacement.key, first.key);
    assert_ne!(replacement.revision, first.revision);
    assert!(model
        .invoke(&first.key, first.revision, Selection::Default)
        .is_none());
    let other = add(&mut model, &scope, "visible", Actions::default(), 2);
    assert_eq!(model.prune(|record| record.key() == &other.key), 1);
    assert!(model
        .invoke(&replacement.key, replacement.revision, Selection::Default)
        .is_none());
    let readded = add(&mut model, &scope, "id", Actions::default(), 3);
    assert_ne!(readded.key, replacement.key);
    assert!(readded.revision > replacement.revision);
    assert_eq!(model.prune(|record| record.scope() != &scope), 2);
    assert!(model.is_empty());
}

#[test]
fn accepted_install_invalidation_disables_dispatch_without_erasing_history() {
    let mut model = RetainedNotifications::default();
    let scope = RetainedScope::Installed("org.example.Mail.desktop".into());
    let first = add(
        &mut model,
        &scope,
        "id",
        actions("app.open", Value::Int32(7)),
        1,
    );
    let before = serde_json::to_value(&model).unwrap();
    let mut changed_image = binding(&scope, 'a');
    if let ActivationBinding::Installed { image_revision, .. } = &mut changed_image {
        *image_revision = "2".repeat(64).parse().unwrap();
    }
    for current in [Some(binding(&scope, 'b')), Some(changed_image), None] {
        model.revalidate(|record| Approval {
            source_allowed: true,
            binding_current: record.binding() == current.as_ref(),
            route_current: true,
        });
        assert_eq!(
            model.lookup(&first.key).unwrap().actionability(),
            Actionability::Inactive
        );
        assert!(model
            .invoke(&first.key, first.revision, Selection::Default)
            .is_none());
        assert_eq!(serde_json::to_value(&model).unwrap(), before);
    }
    // Parent can validate the original accepted install without a live sender.
    model.helper_disconnected(&route(1).helper_instance, route(1).helper);
    model.revalidate(|record| Approval {
        source_allowed: true,
        binding_current: record.binding() == Some(&binding(&scope, 'a')),
        route_current: false,
    });
    assert_eq!(
        model.lookup(&first.key).unwrap().actionability(),
        Actionability::Activatable
    );
    assert!(model
        .invoke(&first.key, first.revision, Selection::Default)
        .is_some());
}

#[test]
fn restored_shape_is_inert_until_parent_revalidates_source_binding_and_route() {
    let mut original = RetainedNotifications::default();
    let first = add(&mut original, &scope("mail"), "id", Actions::default(), 1);
    let saved = serde_json::to_vec(&original).unwrap();
    let mut restored: RetainedNotifications = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        restored.lookup(&first.key).unwrap().actionability(),
        Actionability::Inactive
    );
    assert!(restored
        .invoke(&first.key, first.revision, Selection::Default)
        .is_none());
    restored.revalidate(|_| Approval {
        source_allowed: false,
        binding_current: true,
        route_current: true,
    });
    assert!(restored
        .invoke(&first.key, first.revision, Selection::Default)
        .is_none());
    restored.revalidate(|_| Approval {
        source_allowed: true,
        binding_current: true,
        route_current: false,
    });
    let invocation = restored
        .invoke(&first.key, first.revision, Selection::Default)
        .unwrap();
    assert!(invocation.binding.is_some());
    assert!(invocation.route.is_none());
    restored.revalidate(approved);
    assert_eq!(
        restored
            .invoke(&first.key, first.revision, Selection::Default)
            .unwrap()
            .route,
        Some(&route(1))
    );
}

#[test]
fn retained_serde_rejects_invalid_scopes_routes_bindings_counters_and_actions() {
    let mut model = RetainedNotifications::default();
    add(
        &mut model,
        &scope("mail"),
        "id",
        actions("app.open", Value::Str("target".into())),
        1,
    );
    let valid = serde_json::to_value(model).unwrap();
    let invalid: Vec<(&str, Json)> = vec![
        ("/records/0/scope/id", json!("")),
        ("/records/0/id", json!("x".repeat(MAX_ID_BYTES + 1))),
        ("/records/0/id", json!("bad\0id")),
        ("/records/0/key/instance", json!("bad")),
        ("/records/0/key/id", json!(0)),
        ("/records/0/revision", json!(0)),
        ("/last_revision", json!(0)),
        ("/last_serial", json!(0)),
        (
            "/records/0/binding/application_id",
            json!("another.application"),
        ),
        (
            "/records/0/binding/recipe_fingerprint",
            json!("A".repeat(64)),
        ),
        (
            "/records/0/binding/recipe_fingerprint",
            json!("a".repeat(63)),
        ),
        ("/records/0/binding/image_revision", json!("A".repeat(64))),
        ("/records/0/binding/image_revision", json!("1".repeat(63))),
        ("/records/0/route/sender", json!("org.example.Forged")),
        ("/records/0/route/bus_instance", json!("not-an-incarnation")),
        ("/records/0/route/caller/start_ticks", json!(0)),
        ("/records/0/route/helper/pid", json!(0)),
        (
            "/records/0/actions/default_action/name",
            json!("bad\naction"),
        ),
        ("/records/0/actions/default_action/target", json!(5)),
        (
            "/records/0/actions/buttons",
            json!(vec![
                json!({"label":"A","action":{"name":"app.a","target":null}});
                5
            ]),
        ),
        ("/records/0/withdrawn", json!(true)),
    ];
    for (path, bad) in invalid {
        let mut value = valid.clone();
        *value.pointer_mut(path).unwrap() = bad;
        assert!(
            serde_json::from_value::<RetainedNotifications>(value).is_err(),
            "accepted {path}"
        );
    }
    let mut duplicate = valid.clone();
    duplicate["records"]
        .as_array_mut()
        .unwrap()
        .push(valid["records"][0].clone());
    assert!(serde_json::from_value::<RetainedNotifications>(duplicate).is_err());
    let mut too_many = valid.clone();
    too_many["records"] = Json::Array(vec![valid["records"][0].clone(); MAX_RECORDS + 1]);
    assert!(serde_json::from_value::<RetainedNotifications>(too_many).is_err());
}

#[test]
fn capacity_and_target_budget_refusals_leave_retained_state_unchanged() {
    let mut model = RetainedNotifications::default();
    let scope = scope("mail");
    for id in 0..MAX_RECORDS {
        add(&mut model, &scope, &id.to_string(), Actions::default(), 1);
    }
    let saved = model.clone();
    let key = model.next_key(ARCHIVE).unwrap();
    assert_eq!(
        model.upsert(
            scope.clone(),
            "overflow".into(),
            key,
            Actions::default(),
            Some(binding(&scope, 'a')),
            None
        ),
        Err(UpsertError::Capacity)
    );
    assert_eq!(model, saved);
    assert!(add(&mut model, &scope, "0", Actions::default(), 2).replaced);

    let mut bounded = RetainedNotifications::default();
    let heavy = actions("app.open", Value::Str("t".repeat(12 * 1024)));
    let mut admitted = 0;
    loop {
        let before = bounded.clone();
        let key = bounded.next_key(ARCHIVE).unwrap();
        match bounded.upsert(
            scope.clone(),
            admitted.to_string(),
            key,
            heavy.clone(),
            Some(binding(&scope, 'a')),
            None,
        ) {
            Ok(_) => admitted += 1,
            Err(error) => {
                assert_eq!(error, UpsertError::TargetBudget);
                assert_eq!(bounded, before);
                break;
            }
        }
    }
    assert!(admitted > 0 && admitted < MAX_RECORDS);
    bounded.validate().unwrap();
    let mut over_budget = serde_json::to_value(&bounded).unwrap();
    let mut record = over_budget["records"][0].clone();
    record["id"] = json!("overflow");
    record["key"]["id"] = json!(admitted + 1);
    record["revision"] = json!(admitted + 1);
    over_budget["last_serial"] = json!(admitted + 1);
    over_budget["last_revision"] = json!(admitted + 1);
    over_budget["records"].as_array_mut().unwrap().push(record);
    assert!(serde_json::from_value::<RetainedNotifications>(over_budget).is_err());
}

#[test]
fn serials_and_revisions_exhaust_without_wrap_or_reuse() {
    let mut model = RetainedNotifications::default();
    let scope = scope("mail");
    let first = add(&mut model, &scope, "id", Actions::default(), 1);
    model.prune(|_| false);
    let key = model.next_key(ARCHIVE).unwrap();
    assert!(key.id > first.key.id);
    assert_eq!(
        model.upsert(
            scope.clone(),
            "id".into(),
            first.key,
            Actions::default(),
            None,
            None
        ),
        Err(UpsertError::ArchiveKey)
    );
    Rc::make_mut(&mut model.0).last_serial = u32::MAX - 1;
    let last = model.next_key(ARCHIVE).unwrap();
    assert_eq!(last.id, u32::MAX);
    model
        .upsert(
            scope.clone(),
            "last".into(),
            last.clone(),
            Actions::default(),
            Some(binding(&scope, 'a')),
            None,
        )
        .unwrap();
    assert_eq!(model.next_key(ARCHIVE), Err(UpsertError::SerialExhausted));
    Rc::make_mut(&mut model.0).last_revision = u64::MAX - 1;
    let final_revision = model
        .upsert(
            scope.clone(),
            "last".into(),
            last.clone(),
            Actions::default(),
            Some(binding(&scope, 'a')),
            None,
        )
        .unwrap();
    assert_eq!(final_revision.revision, u64::MAX);
    let saved = model.clone();
    assert_eq!(
        model.upsert(scope, "last".into(), last, Actions::default(), None, None),
        Err(UpsertError::RevisionExhausted)
    );
    assert_eq!(model, saved);
    assert!(model
        .invoke(
            &final_revision.key,
            final_revision.revision,
            Selection::Default
        )
        .is_some());
}

#[test]
fn default_activation_and_declared_button_selection_remain_distinct() {
    let mut model = RetainedNotifications::default();
    let scope = scope("mail");
    let plain = add(&mut model, &scope, "plain", Actions::default(), 1);
    assert!(model
        .invoke(&plain.key, plain.revision, Selection::Default)
        .unwrap()
        .action
        .is_none());
    assert!(model
        .invoke(&plain.key, plain.revision, Selection::Button(0))
        .is_none());
    let declared = add(
        &mut model,
        &scope,
        "declared",
        actions("default", Value::Str("typed".into())),
        1,
    );
    assert_eq!(
        model
            .invoke(&declared.key, declared.revision, Selection::Default)
            .unwrap()
            .action
            .unwrap()
            .name(),
        "default"
    );
    assert_eq!(
        model
            .invoke(&declared.key, declared.revision, Selection::Button(0))
            .unwrap()
            .action
            .unwrap()
            .name(),
        "app.reply"
    );
    assert!(model
        .invoke(
            &declared.key,
            declared.revision,
            Selection::Button(usize::MAX)
        )
        .is_none());

    let live_key = model.next_key(ARCHIVE).unwrap();
    let live = model
        .upsert(
            scope,
            "live-only".into(),
            live_key,
            Actions::default(),
            None,
            Some(route(2)),
        )
        .unwrap();
    assert_eq!(
        model.lookup(&live.key).unwrap().actionability(),
        Actionability::Live
    );
    let invocation = model
        .invoke(&live.key, live.revision, Selection::Default)
        .unwrap();
    assert!(invocation.binding.is_none());
    assert!(invocation.route.is_some());
    model.helper_disconnected(&route(2).helper_instance, route(2).helper);
    assert!(model
        .invoke(&live.key, live.revision, Selection::Default)
        .is_none());
}

#[test]
fn retained_metadata_has_no_presentation_or_focus_token() {
    let mut model = RetainedNotifications::default();
    add(&mut model, &scope("mail"), "id", Actions::default(), 1);
    let saved = serde_json::to_value(model).unwrap();
    let fields = saved["records"][0].as_object().unwrap();
    assert_eq!(
        fields.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "scope",
            "id",
            "key",
            "actions",
            "binding",
            "route",
            "revision",
            "withdrawn"
        ])
    );
    for field in [
        "activation_token",
        "focus_token",
        "approval",
        "title",
        "body",
        "icon",
    ] {
        let mut forged = saved.clone();
        forged["records"][0][field] = json!("client claim");
        assert!(
            serde_json::from_value::<RetainedNotifications>(forged).is_err(),
            "accepted {field}"
        );
    }
}

#[test]
fn idle_operations_and_clones_share_target_storage() {
    let mut model = RetainedNotifications::default();
    let empty = model.clone();
    assert_eq!(model.prune(|_| true), 0);
    assert_eq!(model.revalidate(approved), 0);
    assert!(Rc::ptr_eq(&model.0, &empty.0));
    let scope = scope("mail");
    add(
        &mut model,
        &scope,
        "id",
        actions("app.open", Value::Str("large".repeat(1000))),
        1,
    );
    let shared = model.clone();
    assert_eq!(model.prune(|_| true), 0);
    assert_eq!(model.withdraw(&scope, "absent"), None);
    assert_eq!(
        model.helper_disconnected(&route(2).helper_instance, route(2).helper),
        0
    );
    assert_eq!(model.revalidate(approved), 0);
    assert!(Rc::ptr_eq(&model.0, &shared.0));
}

#[test]
fn rejected_candidate_revalidation_leaves_active_generation_untouched() {
    let mut active = RetainedNotifications::default();
    let first = add(&mut active, &scope("mail"), "id", Actions::default(), 1);
    let mut candidate = active.clone();
    candidate.revalidate(|_| Approval::default());
    assert!(candidate
        .invoke(&first.key, first.revision, Selection::Default)
        .is_none());
    assert!(active
        .invoke(&first.key, first.revision, Selection::Default)
        .is_some());
    assert!(!Rc::ptr_eq(&active.0, &candidate.0));
}

#[test]
fn invalid_upserts_cannot_replace_foreign_or_rekey_existing_records() {
    let mut model = RetainedNotifications::default();
    let owner = scope("mail");
    let first = add(&mut model, &owner, "ID", Actions::default(), 1);
    let snapshot = model.clone();
    assert_eq!(
        model.upsert(
            scope("foreign"),
            "ID".into(),
            first.key.clone(),
            Actions::default(),
            None,
            None
        ),
        Err(UpsertError::ArchiveKey)
    );
    assert_eq!(
        model.upsert(
            owner.clone(),
            "ID".into(),
            model.next_key(ARCHIVE).unwrap(),
            Actions::default(),
            None,
            None
        ),
        Err(UpsertError::ArchiveKey)
    );
    assert_eq!(
        model.upsert(
            owner.clone(),
            "ID".into(),
            first.key.clone(),
            Actions::default(),
            Some(binding(&RetainedScope::Installed("mail".into()), 'a')),
            None
        ),
        Err(UpsertError::InvalidMetadata)
    );
    let invalid: Actions = serde_json::from_value(
        json!({"default_action": {"name":"bad\naction", "target":null},"buttons":[]}),
    )
    .unwrap();
    assert_eq!(
        model.upsert(
            owner.clone(),
            "ID".into(),
            first.key.clone(),
            invalid,
            None,
            None
        ),
        Err(UpsertError::InvalidMetadata)
    );
    assert_eq!(model, snapshot);
    for id in [
        "",
        "01",
        "1",
        "ID",
        "id",
        "a/b:c.d",
        "é",
        "e\u{301}",
        "line\nseparator",
    ] {
        add(&mut model, &owner, id, Actions::default(), 1);
        assert_eq!(model.lookup_id(&owner, id).unwrap().id(), id);
    }
}

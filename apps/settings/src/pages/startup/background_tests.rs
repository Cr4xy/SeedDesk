use super::*;
use seeddesk_app_services::background_portal::{BackgroundPreference, BackgroundStatus};
use std::sync::mpsc::{self, SyncSender};

fn principal() -> RegisteredPrincipalId {
    RegisteredPrincipalId::new("fixture.app").unwrap()
}

fn owner(serial: u64) -> BackgroundOwnerView {
    serde_json::from_value(serde_json::json!({
        "owner": {
            "principal": "fixture.app",
            "application_instance": {"identity": "launch", "serial": serial},
            "scope": {
                "relay": {"pid": 12, "start_ticks": 24},
                "caller": {"pid": 18, "start_ticks": 36},
                "sender": ":1.8"
            }
        },
        "background": true,
        "status": {"message": "Opaque app report", "reported_at_millis": 20}
    }))
    .unwrap()
}

fn snapshot(revision: u64, managed: bool) -> BackgroundSnapshot {
    BackgroundSnapshot {
        revision,
        preferences: vec![BackgroundPreference {
            principal: principal(),
            permission: BackgroundPermission::Allow,
            startup: managed.then(|| {
                serde_json::from_value(serde_json::json!({
                    "principal": "fixture.app",
                    "recipe": {"application_id": "fixture.app", "recipe_digest": "a".repeat(64)},
                    "enabled": true
                }))
                .unwrap()
            }),
        }],
        owners: vec![owner(1)],
    }
}

#[track_caller]
fn begin_read(background: &mut Background) -> (Request, SyncSender<Answer>) {
    let (send, receive) = mpsc::sync_channel(1);
    let mut captured = None;
    assert!(background.refresh_using(|request| {
        captured = Some(request);
        receive
    }));
    (captured.unwrap(), send)
}

#[track_caller]
fn finish(
    background: &mut Background,
    request: Request,
    send: SyncSender<Answer>,
    reply: BackgroundReply,
) {
    send.send(Answer {
        request,
        result: Ok(reply),
    })
    .ok()
    .unwrap();
    assert!(background.poll());
    assert!(!background.poll());
}

#[track_caller]
fn finish_snapshot(
    background: &mut Background,
    request: Request,
    send: SyncSender<Answer>,
    snapshot: BackgroundSnapshot,
) {
    finish(
        background,
        request,
        send,
        BackgroundReply::Settings { snapshot },
    );
}

#[track_caller]
fn loaded(snapshot: BackgroundSnapshot) -> Background {
    let mut background = Background::default();
    let (request, send) = begin_read(&mut background);
    finish_snapshot(&mut background, request, send, snapshot);
    background
}

#[track_caller]
fn action_state(background: &Background) -> ActionState {
    background.model.action.as_ref().unwrap().state
}

#[track_caller]
fn control_enabled(background: &Background, action: Action) -> bool {
    background
        .model
        .panel(&principal())
        .unwrap()
        .controls
        .into_iter()
        .find(|control| control.target.action == action)
        .unwrap()
        .enabled
}

#[track_caller]
fn target(background: &Background, action: Action) -> ActionTarget {
    background
        .model
        .panel(&principal())
        .unwrap()
        .controls
        .into_iter()
        .find(|control| control.target.action == action)
        .unwrap()
        .target
}

#[track_caller]
fn begin_mutation(background: &mut Background, action: Action) -> (Request, SyncSender<Answer>) {
    let target = target(background, action);
    let (send, receive) = mpsc::sync_channel(1);
    let mut captured = None;
    assert!(background.mutate_using(target, |request| {
        captured = Some(request);
        receive
    }));
    (captured.unwrap(), send)
}

#[test]
fn snapshot_includes_permission_only_principals_and_each_exact_owner_report() {
    let mut initial = snapshot(4, false);
    initial.owners.push(owner(2));
    let background = loaded(initial.clone());
    assert_eq!(background.model.principals(), vec![principal()]);
    let panel = background.model.panel(&principal()).unwrap();
    assert!(panel.startup.is_none());
    assert_eq!(panel.owners, initial.owners);
    assert_eq!(
        panel.owners[0].status,
        Some(BackgroundStatus {
            message: "Opaque app report".into(),
            reported_at_millis: 20
        })
    );
    assert!(panel
        .controls
        .iter()
        .filter(|control| control.target.action != Action::RemoveStartup)
        .all(|control| control.enabled));
    assert!(
        !panel
            .controls
            .iter()
            .find(|control| control.target.action == Action::RemoveStartup)
            .unwrap()
            .enabled
    );
    assert!(background
        .model
        .panel(&RegisteredPrincipalId::new("fixture.app.desktop").unwrap())
        .is_none());
}

#[test]
fn pending_keeps_targets_snapshot_and_identity_and_admits_no_second_mutation_or_refresh() {
    let initial = snapshot(4, true);
    let mut background = loaded(initial.clone());
    let before: Vec<_> = background
        .model
        .panel(&principal())
        .unwrap()
        .controls
        .into_iter()
        .map(|control| control.target)
        .collect();
    let (request, _send) = begin_mutation(&mut background, Action::Revoke);
    let receipt = background.model.action.as_ref().unwrap().clone();
    assert_eq!(receipt.state, ActionState::Pending);
    assert_eq!(receipt.identity, request.identity);
    assert_eq!(receipt.target.owners, vec![initial.owners[0].owner.clone()]);
    assert_eq!(receipt.snapshot, Some(initial));
    let panel = background.model.panel(&principal()).unwrap();
    assert!(panel.controls.iter().all(|control| !control.enabled));
    assert_eq!(
        panel
            .controls
            .into_iter()
            .map(|control| control.target)
            .collect::<Vec<_>>(),
        before
    );
    assert!(!background.refresh_using(|_| panic!("pending mutation must not refresh")));
    assert!(!background.mutate_using(before[1].clone(), |_| panic!(
        "pending mutation must not submit again"
    )));
    assert!(!background.poll());
    assert_eq!(background.model.action.as_ref(), Some(&receipt));
}

#[test]
fn revoke_installs_only_a_matching_confirmed_snapshot_and_never_removes_startup() {
    let mut background = loaded(snapshot(4, true));
    let (request, send) = begin_mutation(&mut background, Action::Revoke);
    let mut changed = snapshot(5, true);
    changed.preferences[0].permission = BackgroundPermission::Block;
    changed.preferences[0].startup.as_mut().unwrap().enabled = false;
    changed.owners[0].background = false;
    changed.owners[0].status = None;
    finish_snapshot(&mut background, request, send, changed.clone());
    assert_eq!(background.model.snapshot(), Some(&changed));
    assert_eq!(action_state(&background), ActionState::Changed);
    assert!(!background.is_busy());
    assert!(background.message.is_empty());
}

#[test]
fn remove_startup_preserves_permission_and_owner_report() {
    let mut background = loaded(snapshot(4, true));
    let (request, send) = begin_mutation(&mut background, Action::RemoveStartup);
    assert!(matches!(
        request.wire().operation,
        BackgroundOperation::Settings {
            operation: BackgroundSettingsOperation::RemoveStartup {
                expected_revision: 4,
                ..
            }
        }
    ));
    let changed = snapshot(5, false);
    finish_snapshot(&mut background, request, send, changed.clone());
    assert_eq!(background.model.snapshot(), Some(&changed));
    assert_eq!(action_state(&background), ActionState::Changed);
}

#[test]
fn permission_only_principal_can_request_explicit_separate_login_startup() {
    let mut background = loaded(snapshot(4, false));
    assert!(control_enabled(&background, Action::EnableSeparateStartup));
    assert_eq!(
        Action::EnableSeparateStartup.label(),
        "Start a separate instance at next login"
    );
    let (request, send) = begin_mutation(&mut background, Action::EnableSeparateStartup);
    assert!(matches!(
        request.wire().operation,
        BackgroundOperation::Settings {
            operation: BackgroundSettingsOperation::SetStartup {
                expected_revision: 4,
                enabled: true,
                ..
            }
        }
    ));
    finish_snapshot(&mut background, request, send, snapshot(5, true));
    assert_eq!(action_state(&background), ActionState::Changed);
    assert!(!control_enabled(&background, Action::EnableSeparateStartup));
}

#[test]
fn blocked_permission_never_enables_managed_login_startup() {
    let mut initial = snapshot(4, false);
    initial.preferences[0].permission = BackgroundPermission::Block;
    initial.owners[0].background = false;
    let mut background = loaded(initial);
    assert!(!background.mutate_using(
        target(&background, Action::EnableSeparateStartup),
        |_| panic!("blocked permission must not request startup")
    ));
}

#[test]
fn forget_can_clear_only_transient_grants_without_advancing_durable_revision() {
    let mut initial = snapshot(4, false);
    initial.preferences.clear();
    let mut background = loaded(initial.clone());
    let (request, send) = begin_mutation(&mut background, Action::Forget);
    let mut changed = initial;
    changed.owners[0].background = false;
    changed.owners[0].status = None;
    finish_snapshot(&mut background, request, send, changed.clone());
    assert_eq!(background.model.snapshot(), Some(&changed));
    assert_eq!(action_state(&background), ActionState::Changed);
}

#[test]
fn stale_revision_or_owner_targets_are_rejected_before_transport() {
    for changed in [
        snapshot(5, true),
        BackgroundSnapshot {
            owners: vec![owner(2)],
            ..snapshot(4, true)
        },
    ] {
        let mut background = loaded(snapshot(4, true));
        let stale = target(&background, Action::Revoke);
        let (request, send) = begin_read(&mut background);
        finish_snapshot(&mut background, request, send, changed);
        assert!(
            !background.mutate_using(stale, |_| panic!("stale control must not start transport"))
        );
        assert!(background.model.action.is_none());
    }
}

#[test]
fn wrong_completion_identity_or_action_cannot_replace_snapshot() {
    for wrong_action in [false, true] {
        let initial = snapshot(4, true);
        let mut background = loaded(initial.clone());
        let (mut request, send) = begin_mutation(&mut background, Action::RemoveStartup);
        if wrong_action {
            request.target.as_mut().unwrap().action = Action::Forget;
        } else {
            request.identity += 1;
        }
        finish_snapshot(&mut background, request, send, snapshot(5, false));
        assert_eq!(background.model.snapshot(), Some(&initial));
        assert_eq!(action_state(&background), ActionState::Unconfirmed);
        assert!(background
            .model
            .panel(&principal())
            .unwrap()
            .controls
            .iter()
            .all(|control| !control.enabled));
    }
}

#[test]
fn stale_reply_and_transport_loss_keep_snapshot_until_an_explicit_read_reconciles_it() {
    let initial = snapshot(4, true);
    let mut background = loaded(initial.clone());
    let (request, send) = begin_mutation(&mut background, Action::RemoveStartup);
    finish(&mut background, request, send, BackgroundReply::Stale);
    assert_eq!(action_state(&background), ActionState::Refused);
    assert_eq!(background.model.snapshot(), Some(&initial));
    assert!(
        !background.mutate_using(target(&background, Action::RemoveStartup), |_| panic!(
            "refusal requires refresh"
        ))
    );
    let (request, send) = begin_read(&mut background);
    finish_snapshot(&mut background, request, send, initial.clone());
    let (_, send) = begin_mutation(&mut background, Action::RemoveStartup);
    drop(send);
    assert!(background.poll());
    assert_eq!(action_state(&background), ActionState::Unconfirmed);
    assert_eq!(background.model.snapshot(), Some(&initial));
    assert!(!background.poll());
}

#[test]
fn mutation_supersedes_an_undelivered_read_without_accepting_its_later_snapshot() {
    for queued_before in [false, true] {
        let mut background = loaded(snapshot(4, true));
        let (read, reader) = begin_read(&mut background);
        if queued_before {
            reader
                .send(Answer {
                    request: read.clone(),
                    result: Ok(BackgroundReply::Settings {
                        snapshot: snapshot(99, true),
                    }),
                })
                .ok()
                .unwrap();
        }
        let (request, send) = begin_mutation(&mut background, Action::RemoveStartup);
        assert!(reader
            .send(Answer {
                request: read,
                result: Ok(BackgroundReply::Settings {
                    snapshot: snapshot(99, true)
                }),
            })
            .is_err());
        assert!(!background.poll());
        assert_eq!(background.model.snapshot().unwrap().revision, 4);
        finish_snapshot(&mut background, request, send, snapshot(5, false));
        assert_eq!(background.model.snapshot().unwrap().revision, 5);
    }
}

#[test]
fn invalid_duplicate_or_older_snapshots_never_replace_the_view() {
    let mut duplicate = snapshot(5, true);
    duplicate.preferences.push(duplicate.preferences[0].clone());
    for invalid in [duplicate, snapshot(3, true)] {
        let initial = snapshot(4, true);
        let mut background = loaded(initial.clone());
        let (request, send) = begin_read(&mut background);
        finish_snapshot(&mut background, request, send, invalid);
        assert_eq!(background.model.snapshot(), Some(&initial));
        assert!(background.message.is_trouble());
    }
}

#[test]
fn a_cached_snapshot_cannot_claim_remove_or_revoke_succeeded() {
    for action in [Action::RemoveStartup, Action::Revoke, Action::Forget] {
        let initial = snapshot(4, true);
        let mut background = loaded(initial.clone());
        let (request, send) = begin_mutation(&mut background, action);
        finish_snapshot(&mut background, request, send, initial.clone());
        assert_eq!(action_state(&background), ActionState::Unconfirmed);
        assert_eq!(background.model.snapshot(), Some(&initial));
    }
}

#[test]
fn service_sends_one_settings_operation_with_no_caller_authority() {
    let mut background = loaded(snapshot(4, true));
    let request = background
        .model
        .request(Some(target(&background, Action::RemoveStartup)))
        .unwrap();
    let now = Instant::now();
    let calls = std::cell::Cell::new(0);
    let result = call_using(&request, now, |bytes, deadline, mutation| {
        calls.set(calls.get() + 1);
        assert!(mutation);
        assert_eq!(
            deadline.duration_since(now),
            Duration::from_millis(MAX_BACKGROUND_REQUEST_MILLIS)
        );
        assert_eq!(BackgroundRequest::decode(bytes).unwrap(), request.wire());
        let value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        assert!(value.as_object().unwrap().keys().all(|key| matches!(
            key.as_str(),
            "service" | "version" | "operation" | "issued_at_millis"
        )));
        assert!(value
            .get("issued_at_millis")
            .is_none_or(serde_json::Value::is_null));
        assert!(value.get("scope").is_none());
        Err(service_locale::deferred(
            "The background request was interrupted. Refresh and check it before trying again.",
            &[],
        ))
    });
    assert!(result.is_err());
    assert_eq!(calls.get(), 1);
}

#[test]
fn query_transport_is_read_only_and_rejects_oversized_reply() {
    let mut model = Model::default();
    let request = model.request(None).unwrap();
    assert!(call_using(&request, Instant::now(), |bytes, _, mutation| {
        assert!(!mutation);
        assert!(matches!(
            BackgroundRequest::decode(bytes).unwrap().operation,
            BackgroundOperation::Settings {
                operation: BackgroundSettingsOperation::Snapshot
            }
        ));
        Ok(vec![
            b' ';
            seeddesk_app_services::background_portal::MAX_BACKGROUND_REPLY_BYTES
                + 1
        ])
    })
    .is_err());
}

#[test]
fn locale_refresh_preserves_pending_request_and_opaque_app_report_without_resubmission() {
    use seeddesk_locale::Language;
    service_locale::in_language(Language::English, || {
        let mut background = loaded(snapshot(4, true));
        let (_request, _send) = begin_mutation(&mut background, Action::Revoke);
        let pending = background.model.expected.clone();
        let receipt = background.model.action.clone();
        let before = background.message.text().to_owned();
        service_locale::in_language(Language::German, || {
            assert!(background.refresh_locale());
            assert_ne!(background.message.text(), before);
            assert_eq!(background.model.expected, pending);
            assert_eq!(background.model.action, receipt);
            let panel = background.model.panel(&principal()).unwrap();
            assert_eq!(
                panel.owners[0].status.as_ref().unwrap().message,
                "Opaque app report"
            );
            assert!(panel.controls.iter().all(|control| !control.enabled));
        });
        assert!(background.is_busy());
        assert!(!background.poll());
    });
}

#[test]
fn dropping_or_cancelling_the_ui_owner_cancels_its_subscription_token() {
    for explicit in [false, true] {
        let mut background = Background::default();
        let (cancel, token) = subscription_pair();
        background.cancel = Some(cancel);
        if explicit {
            assert!(background.cancel_pending());
            assert!(!background.cancel_pending());
        }
        drop(background);
        assert!(matches!(
            token.subscribe(b"{}"),
            Err(seeddesk_app_services::desktop_service::SubscriptionError::Cancelled)
        ));
    }
}

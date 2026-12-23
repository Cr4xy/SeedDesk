use std::sync::mpsc;
use std::time::{Duration, Instant};

use seeddesk_app_services::camera_portal::{
    encode_camera, CameraBackendStatus, CameraCallerIdentity, CameraError, CameraGrantView,
    CameraPermission, CameraPermissionEntry, CameraPersistenceStatus, CameraSettingsCommand,
    CameraSettingsReply, CameraSettingsResult, CameraSnapshot, CAMERA_WIRE_VERSION,
};
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_app_ui::inventory::WorkState;

use super::model::{Action, Model, Selection};
use super::service::{self, Failure};

fn snapshot(revision: u64) -> CameraSnapshot {
    CameraSnapshot {
        persistence: Default::default(),
        revision,
        backend: CameraBackendStatus::Ready,
        present: true,
        entries: vec![CameraPermissionEntry {
            principal: "registered:reader".into(),
            label: "Reader".into(),
            permission: CameraPermission::Allow,
        }],
        grants: vec![CameraGrantView {
            caller: None,
            id: 7,
            principal: Some("registered:reader".into()),
            label: "Reader".into(),
            remote_count: 1,
        }],
    }
}

fn deliver(model: &mut Model, value: Result<CameraSnapshot, Failure>, observer: bool) {
    let now = Instant::now();
    let (send, receive) = mpsc::channel();
    assert!(model.start_using(CameraSettingsCommand::Snapshot, observer, now, || receive));
    send.send(value).unwrap();
    assert!(model.poll(now));
}

#[test]
fn late_observation_cannot_replace_a_foreground_permission_result() {
    let mut model = Model::default();
    deliver(&mut model, Ok(snapshot(1)), true);
    let now = Instant::now();
    let (old_send, old_read) = mpsc::channel();
    assert!(model.start_using(CameraSettingsCommand::Snapshot, true, now, || old_read));
    let (write_send, write_read) = mpsc::channel();
    let command = CameraSettingsCommand::SetPermission {
        principal: "registered:reader".into(),
        permission: CameraPermission::Block,
    };
    assert!(model.start_using(command, false, now, || write_read));
    assert!(
        old_send.send(Ok(snapshot(1))).is_err(),
        "superseded observation loses its receiver"
    );
    let mut changed = snapshot(2);
    changed.entries[0].permission = CameraPermission::Block;
    changed.grants.clear();
    write_send.send(Ok(changed.clone())).unwrap();
    assert!(model.poll(now));
    assert_eq!(model.shown, Some(changed));
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Succeeded);
}

#[test]
fn hover_freezes_rows_but_removed_grant_identity_cannot_authorize_a_stop() {
    let mut model = Model::default();
    deliver(&mut model, Ok(snapshot(1)), true);
    assert!(model.select(Selection::Grant(7)));
    model.pointer(true);
    model.press(Action::Stop { grant: 7 });
    let mut removed = snapshot(2);
    removed.grants.clear();
    deliver(&mut model, Ok(removed.clone()), true);
    assert_eq!(model.shown.as_ref().unwrap().revision, 1);
    assert!(!model.release(true, Instant::now()));
    assert_eq!(model.failure, Some(Failure::Refused(CameraError::Stale)));
    assert!(!model.busy());
    model.pointer(false);
    assert_eq!(model.shown, Some(removed));
    assert_eq!(model.selected, None);
}

#[test]
fn selection_survives_reordering_and_invalid_or_older_replies_keep_the_last_view() {
    let mut model = Model::default();
    deliver(&mut model, Ok(snapshot(4)), true);
    assert!(model.select(Selection::Permission("registered:reader".into())));
    let mut reordered = snapshot(5);
    reordered.entries.insert(
        0,
        CameraPermissionEntry {
            principal: "registered:other".into(),
            label: "Other".into(),
            permission: CameraPermission::Block,
        },
    );
    deliver(&mut model, Ok(reordered.clone()), true);
    assert_eq!(
        model.selected,
        Some(Selection::Permission("registered:reader".into()))
    );
    for wrong in [
        snapshot(3),
        CameraSnapshot {
            present: false,
            ..snapshot(6)
        },
    ] {
        deliver(&mut model, Ok(wrong), true);
        assert_eq!(model.shown, Some(reordered.clone()));
        assert_eq!(model.failure, Some(Failure::InvalidReply));
    }
}

#[test]
fn a_failed_write_stays_failed_when_later_reads_succeed() {
    let mut model = Model::default();
    deliver(&mut model, Ok(snapshot(1)), true);
    deliver(&mut model, Err(Failure::Unconfirmed), false);
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Failed);
    deliver(&mut model, Ok(snapshot(2)), true);
    assert_eq!(model.failure, Some(Failure::Unconfirmed));
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Failed);
    assert_eq!(model.shown.as_ref().unwrap().revision, 2);
}

#[test]
fn hidden_page_does_not_admit_background_work() {
    let mut model = Model::default();
    let now = Instant::now();
    model.visibility(false, now);
    assert!(!model.poll(now + std::time::Duration::from_secs(100)));
    assert!(!model.busy());
    let (send, receive) = mpsc::channel();
    assert!(model.start_using(CameraSettingsCommand::Snapshot, true, now, || receive));
    drop(send);
    assert!(model.poll(now));
    assert!(!model.busy());
    assert_eq!(model.failure, Some(Failure::Unconfirmed));
}

fn reply(result: CameraSettingsResult) -> Vec<u8> {
    encode_camera(&CameraSettingsReply {
        version: CAMERA_WIRE_VERSION,
        result,
    })
    .unwrap()
}

#[test]
fn mutation_requires_changed_result_with_the_requested_state_and_is_sent_once() {
    let command = CameraSettingsCommand::Stop { grant: 7 };
    for result in [
        CameraSettingsResult::Snapshot {
            snapshot: snapshot(1),
        },
        CameraSettingsResult::Changed {
            snapshot: snapshot(1),
        },
    ] {
        let mut calls = 0;
        assert_eq!(
            service::call_using(&command, |_| {
                calls += 1;
                Ok(reply(result))
            }),
            Err(Failure::InvalidReply)
        );
        assert_eq!(calls, 1);
    }
    let mut stopped = snapshot(2);
    stopped.grants.clear();
    assert_eq!(
        service::call_using(&command, |body| {
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(request["command"]["grant"], 7);
            Ok(reply(CameraSettingsResult::Changed {
                snapshot: stopped.clone(),
            }))
        }),
        Ok(stopped)
    );
    let mut calls = 0;
    assert_eq!(
        service::call_using(&command, |_| {
            calls += 1;
            Err(NoAnswer::StillWorking("lost answer".into()))
        }),
        Err(Failure::Unconfirmed)
    );
    assert_eq!(calls, 1, "an uncertain mutation is never replayed");
}

#[test]
fn malformed_version_duplicate_identity_and_forged_success_are_refused() {
    let command = CameraSettingsCommand::Snapshot;
    for bytes in [
        br#"{"version":99,"result":{"result":"refused","reason":"denied"}}"#.to_vec(),
        br#"{"version":1,"result":{"result":"changed","snapshot":{}}}"#.to_vec(),
        vec![b'x'; 64 * 1024],
    ] {
        assert_eq!(
            service::call_using(&command, |_| Ok(bytes)),
            Err(Failure::InvalidReply)
        );
    }
    let mut duplicate = snapshot(1);
    duplicate.grants.push(duplicate.grants[0].clone());
    assert_eq!(
        service::call_using(&command, |_| Ok(reply(CameraSettingsResult::Snapshot {
            snapshot: duplicate,
        }))),
        Err(Failure::InvalidReply)
    );
    assert_eq!(
        service::call_using(&command, |_| Ok(reply(CameraSettingsResult::Refused {
            reason: CameraError::NotAllowed,
        }))),
        Err(Failure::Refused(CameraError::NotAllowed))
    );
    let mut contacted = false;
    assert_eq!(
        service::call_using(&CameraSettingsCommand::Stop { grant: 0 }, |_| {
            contacted = true;
            panic!("invalid request cannot be sent")
        }),
        Err(Failure::Refused(CameraError::InvalidArgument))
    );
    assert!(!contacted);
}

fn permission_command() -> CameraSettingsCommand {
    CameraSettingsCommand::SetPermission {
        principal: "registered:reader".into(),
        permission: CameraPermission::Block,
    }
}

fn blocked(revision: u64) -> CameraSnapshot {
    let mut result = snapshot(revision);
    result.entries[0].permission = CameraPermission::Block;
    result.grants.clear();
    result
}

fn confirmation(
    command: &CameraSettingsCommand,
    messages: Vec<Result<Vec<u8>, Failure>>,
) -> (Result<CameraSnapshot, Failure>, usize, usize, usize) {
    let mut sent = 0;
    let mut reads = 0;
    let mut pending = 0;
    let mut messages = messages.into_iter();
    let result = service::confirm_using(
        command,
        |body| {
            sent += 1;
            let request: seeddesk_app_services::camera_portal::CameraSettingsRequest =
                seeddesk_app_services::camera_portal::decode_camera(body).unwrap();
            assert_eq!(&request.command, command);
            Ok(())
        },
        |_| {
            reads += 1;
            messages.next().expect("no third message may be requested")
        },
        |value| {
            assert!(value.validate());
            pending += 1;
            true
        },
    );
    (result, sent, reads, pending)
}

#[test]
fn protected_edit_requires_one_pending_and_the_exact_newer_terminal_state() {
    let command = permission_command();
    let pending = reply(CameraSettingsResult::Pending {
        snapshot: snapshot(4),
    });
    for terminal in [
        CameraSettingsResult::Pending {
            snapshot: snapshot(4),
        },
        CameraSettingsResult::Snapshot {
            snapshot: blocked(5),
        },
        CameraSettingsResult::Changed {
            snapshot: snapshot(5),
        },
        CameraSettingsResult::Changed {
            snapshot: blocked(3),
        },
        CameraSettingsResult::Changed {
            snapshot: blocked(4),
        },
    ] {
        assert_eq!(
            confirmation(&command, vec![Ok(pending.clone()), Ok(reply(terminal))]),
            (Err(Failure::InvalidReply), 1, 2, 1)
        );
    }
    assert_eq!(
        confirmation(
            &command,
            vec![
                Ok(pending),
                Ok(reply(CameraSettingsResult::Changed {
                    snapshot: blocked(5)
                }))
            ]
        ),
        (Ok(blocked(5)), 1, 2, 1)
    );
    // A Changed without a protected prompt's Pending is not confirmation.
    assert_eq!(
        confirmation(
            &command,
            vec![Ok(reply(CameraSettingsResult::Changed {
                snapshot: blocked(5)
            }))]
        ),
        (Err(Failure::InvalidReply), 1, 1, 0)
    );
}

#[test]
fn forget_requires_the_target_to_be_absent_from_the_terminal_snapshot() {
    let command = CameraSettingsCommand::Forget {
        principal: "registered:reader".into(),
    };
    let pending = reply(CameraSettingsResult::Pending {
        snapshot: snapshot(1),
    });
    assert_eq!(
        confirmation(
            &command,
            vec![
                Ok(pending.clone()),
                Ok(reply(CameraSettingsResult::Changed {
                    snapshot: snapshot(2)
                }))
            ]
        ),
        (Err(Failure::InvalidReply), 1, 2, 1)
    );
    let mut forgotten = snapshot(2);
    forgotten.entries.clear();
    assert_eq!(
        confirmation(
            &command,
            vec![
                Ok(pending),
                Ok(reply(CameraSettingsResult::Changed {
                    snapshot: forgotten.clone()
                }))
            ]
        ),
        (Ok(forgotten), 1, 2, 1)
    );
}

#[test]
fn refusal_disconnect_and_malformed_confirmation_never_replay_a_mutation() {
    let command = permission_command();
    for reason in [CameraError::NotAllowed, CameraError::Stale] {
        let refused = reply(CameraSettingsResult::Refused { reason });
        assert_eq!(
            confirmation(&command, vec![Ok(refused.clone())]),
            (Err(Failure::Refused(reason)), 1, 1, 0)
        );
        assert_eq!(
            confirmation(
                &command,
                vec![
                    Ok(reply(CameraSettingsResult::Pending {
                        snapshot: snapshot(1)
                    })),
                    Ok(refused)
                ]
            ),
            (Err(Failure::Refused(reason)), 1, 2, 1)
        );
    }
    for bytes in [
        br#"{"version":99,"result":{"result":"pending","snapshot":{}}}"#.to_vec(),
        b"malformed".to_vec(),
        vec![b'x'; 64 * 1024],
    ] {
        assert_eq!(
            confirmation(&command, vec![Ok(bytes.clone())]),
            (Err(Failure::InvalidReply), 1, 1, 0)
        );
        assert_eq!(
            confirmation(
                &command,
                vec![
                    Ok(reply(CameraSettingsResult::Pending {
                        snapshot: snapshot(1)
                    })),
                    Ok(bytes)
                ]
            ),
            (Err(Failure::InvalidReply), 1, 2, 1)
        );
    }
    for after_pending in [false, true] {
        let mut messages = vec![];
        if after_pending {
            messages.push(Ok(reply(CameraSettingsResult::Pending {
                snapshot: snapshot(1),
            })));
        }
        messages.push(Err(Failure::Unconfirmed));
        assert_eq!(
            confirmation(&command, messages),
            (
                Err(Failure::Unconfirmed),
                1,
                1 + usize::from(after_pending),
                usize::from(after_pending)
            )
        );
    }
    let mut invalid = snapshot(1);
    invalid.entries.push(invalid.entries[0].clone());
    assert_eq!(
        confirmation(
            &command,
            vec![Ok(reply(CameraSettingsResult::Pending {
                snapshot: invalid
            }))]
        ),
        (Err(Failure::InvalidReply), 1, 1, 0)
    );
    assert_eq!(
        service::call_using(&command, |_| panic!(
            "protected changes cannot use finite calls"
        )),
        Err(Failure::InvalidReply)
    );
    assert_eq!(
        confirmation(
            &CameraSettingsCommand::Forget {
                principal: String::new()
            },
            vec![]
        ),
        (Err(Failure::Refused(CameraError::InvalidArgument)), 0, 0, 0)
    );
}

type ConfirmationChannels = (
    mpsc::Sender<Result<CameraSnapshot, Failure>>,
    mpsc::Sender<CameraSnapshot>,
    seeddesk_app_services::desktop_service::SubscriptionToken,
);

#[track_caller]
fn start_confirmation(model: &mut Model, now: Instant) -> ConfirmationChannels {
    let (cancel, token) = seeddesk_app_services::desktop_service::subscription_pair();
    let (terminal_send, terminal_receive) = mpsc::channel();
    let (pending_send, pending_receive) = mpsc::channel();
    assert!(model.start_confirmation_using(
        permission_command(),
        now,
        terminal_receive,
        pending_receive,
        cancel
    ));
    (terminal_send, pending_send, token)
}

#[test]
fn pending_keeps_foreground_unfinished_and_hidden_cancellation_stays_uncertain() {
    let mut model = Model::default();
    let now = Instant::now();
    model.visibility(true, now);
    deliver(&mut model, Ok(snapshot(1)), true);
    let (terminal_send, pending_send, token) = start_confirmation(&mut model, now);
    pending_send.send(snapshot(1)).unwrap();
    assert!(model.poll(now));
    assert!(model.awaiting_confirmation());
    assert!(model.busy());
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Pending);
    assert_eq!(model.shown, Some(snapshot(1)));
    model.visibility(false, now);
    assert!(!model.awaiting_confirmation());
    assert!(matches!(
        token.subscribe(b"never-sent"),
        Err(seeddesk_app_services::desktop_service::SubscriptionError::Cancelled)
    ));
    terminal_send.send(Err(Failure::Unconfirmed)).unwrap();
    assert!(model.poll(now));
    assert!(!model.busy());
    assert_eq!(model.failure, Some(Failure::Unconfirmed));
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Failed);
    deliver(&mut model, Ok(blocked(2)), true);
    assert_eq!(model.shown, Some(blocked(2)));
    assert_eq!(model.failure, Some(Failure::Unconfirmed));
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Failed);
}

#[test]
fn terminal_acceptance_finishes_once_and_drop_cancels_remaining_registration() {
    let now = Instant::now();
    let mut model = Model::default();
    model.visibility(true, now);
    deliver(&mut model, Ok(snapshot(1)), true);
    let (send, pending_send, token) = start_confirmation(&mut model, now);
    pending_send.send(snapshot(1)).unwrap();
    assert!(model.poll(now));
    send.send(Ok(blocked(2))).unwrap();
    assert!(model.poll(now));
    assert!(!model.busy());
    assert!(!model.awaiting_confirmation());
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Succeeded);
    assert_eq!(model.shown, Some(blocked(2)));
    assert!(!model.poll(now));
    assert!(matches!(
        token.subscribe(b"never-sent"),
        Err(seeddesk_app_services::desktop_service::SubscriptionError::Cancelled)
    ));

    let (_send, _pending_send, token) = start_confirmation(&mut model, now);
    drop(model);
    assert!(matches!(
        token.subscribe(b"never-sent"),
        Err(seeddesk_app_services::desktop_service::SubscriptionError::Cancelled)
    ));
}

#[test]
fn older_pending_snapshot_is_rejected_without_installing_a_terminal_success() {
    let now = Instant::now();
    let mut model = Model::default();
    deliver(&mut model, Ok(snapshot(5)), true);
    let (send, pending_send, token) = start_confirmation(&mut model, now);
    pending_send.send(snapshot(4)).unwrap();
    assert!(model.poll(now));
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Pending);
    assert!(matches!(
        token.subscribe(b"never-sent"),
        Err(seeddesk_app_services::desktop_service::SubscriptionError::Cancelled)
    ));
    send.send(Ok(blocked(6))).unwrap();
    assert!(model.poll(now));
    assert_eq!(model.failure, Some(Failure::InvalidReply));
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Failed);
    assert_eq!(model.shown, Some(snapshot(5)));
}

#[test]
fn invalid_background_read_cannot_erase_an_uncertain_foreground_write() {
    let mut model = Model::default();
    deliver(&mut model, Ok(snapshot(4)), true);
    deliver(&mut model, Err(Failure::Unconfirmed), false);
    deliver(&mut model, Ok(snapshot(3)), true);
    assert_eq!(model.failure, Some(Failure::Unconfirmed));
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Failed);
    assert_eq!(model.shown, Some(snapshot(4)));
}

#[test]
fn lost_immediate_stop_receipt_is_uncertain_and_cannot_be_replayed() {
    let mut sends = 0;
    assert_eq!(
        service::call_using(&CameraSettingsCommand::Stop { grant: 7 }, |_| {
            sends += 1;
            Err(NoAnswer::Unreachable("terminal reply lost".into()))
        }),
        Err(Failure::Unconfirmed)
    );
    assert_eq!(sends, 1);
    assert_eq!(
        service::call_using(&CameraSettingsCommand::Snapshot, |_| {
            Err(NoAnswer::Unreachable("desktop unavailable".into()))
        }),
        Err(Failure::Unreachable)
    );
}

#[test]
fn protected_success_requires_a_saved_terminal_receipt() {
    let command = permission_command();
    for persistence in [
        CameraPersistenceStatus::Saving,
        CameraPersistenceStatus::Failed {
            principal: "registered:reader".into(),
            previous: CameraPermission::Allow,
        },
    ] {
        let mut changed = blocked(2);
        changed.persistence = persistence;
        assert_eq!(
            confirmation(
                &command,
                vec![
                    Ok(reply(CameraSettingsResult::Pending {
                        snapshot: snapshot(1)
                    })),
                    Ok(reply(CameraSettingsResult::Changed { snapshot: changed })),
                ]
            ),
            (Err(Failure::InvalidReply), 1, 2, 1)
        );
    }
    assert_eq!(
        confirmation(
            &command,
            vec![
                Ok(reply(CameraSettingsResult::Pending {
                    snapshot: snapshot(1)
                })),
                Ok(reply(CameraSettingsResult::Refused {
                    reason: CameraError::PersistenceFailed
                })),
            ]
        ),
        (
            Err(Failure::Refused(CameraError::PersistenceFailed)),
            1,
            2,
            1
        )
    );
}

#[test]
fn failed_persistence_keeps_effective_and_previous_permissions_available_without_success() {
    let mut model = Model::default();
    deliver(&mut model, Ok(snapshot(1)), true);
    deliver(
        &mut model,
        Err(Failure::Refused(CameraError::PersistenceFailed)),
        false,
    );
    let mut unsaved = blocked(2);
    unsaved.persistence = CameraPersistenceStatus::Failed {
        principal: "registered:reader".into(),
        previous: CameraPermission::Allow,
    };
    deliver(&mut model, Ok(unsaved.clone()), true);
    assert_eq!(model.shown, Some(unsaved.clone()));
    assert_eq!(model.foreground_work().unwrap().state, WorkState::Failed);
    assert_eq!(
        model.failure,
        Some(Failure::Refused(CameraError::PersistenceFailed))
    );
    // A fresh page's read succeeds, while its persisted-state failure remains
    // visible alongside the current session's effective Block permission.
    let mut fresh = Model::default();
    deliver(&mut fresh, Ok(unsaved.clone()), true);
    assert_eq!(
        fresh.failure,
        Some(Failure::Refused(CameraError::PersistenceFailed))
    );
    assert_eq!(fresh.shown, Some(unsaved));
    // A definite persistence failure does not erase uncertainty about a lost
    // terminal receipt of a different foreground command.
    let mut unknown = Model::default();
    deliver(&mut unknown, Err(Failure::Unconfirmed), false);
    deliver(&mut unknown, Ok(fresh.shown.unwrap()), true);
    assert_eq!(unknown.failure, Some(Failure::Unconfirmed));
    assert_eq!(unknown.foreground_work().unwrap().state, WorkState::Failed);
}

#[test]
fn old_snapshot_defaults_to_saved_and_invalid_failure_identity_is_rejected() {
    let mut old: serde_json::Value =
        serde_json::from_slice(&reply(CameraSettingsResult::Snapshot {
            snapshot: snapshot(1),
        }))
        .unwrap();
    old["result"]["snapshot"]
        .as_object_mut()
        .unwrap()
        .remove("persistence");
    assert_eq!(
        service::call_using(&CameraSettingsCommand::Snapshot, |_| Ok(
            serde_json::to_vec(&old).unwrap()
        )),
        Ok(snapshot(1))
    );
    let mut invalid = snapshot(2);
    invalid.persistence = CameraPersistenceStatus::Failed {
        principal: String::new(),
        previous: CameraPermission::Allow,
    };
    assert_eq!(
        service::call_using(&CameraSettingsCommand::Snapshot, |_| Ok(reply(
            CameraSettingsResult::Snapshot { snapshot: invalid }
        ))),
        Err(Failure::InvalidReply)
    );
}

#[test]
fn descriptive_caller_defaults_and_invalid_metadata_cannot_replace_selected_grant() {
    let mut old: serde_json::Value =
        serde_json::from_slice(&reply(CameraSettingsResult::Snapshot {
            snapshot: snapshot(1),
        }))
        .unwrap();
    old["result"]["snapshot"]["grants"][0]
        .as_object_mut()
        .unwrap()
        .remove("caller");
    assert_eq!(
        service::call_using(&CameraSettingsCommand::Snapshot, |_| Ok(
            serde_json::to_vec(&old).unwrap()
        )),
        Ok(snapshot(1))
    );
    let mut model = Model::default();
    deliver(&mut model, Ok(snapshot(1)), true);
    assert!(model.select(Selection::Grant(7)));
    for caller in [
        CameraCallerIdentity {
            pid: 0,
            start_ticks: 1,
        },
        CameraCallerIdentity {
            pid: 1,
            start_ticks: 0,
        },
    ] {
        let mut invalid = snapshot(2);
        invalid.grants[0].caller = Some(caller);
        assert_eq!(
            service::call_using(&CameraSettingsCommand::Snapshot, |_| Ok(reply(
                CameraSettingsResult::Snapshot {
                    snapshot: invalid.clone()
                }
            ))),
            Err(Failure::InvalidReply)
        );
        deliver(&mut model, Ok(invalid), true);
        assert_eq!(model.shown, Some(snapshot(1)));
        assert_eq!(model.selected, Some(Selection::Grant(7)));
    }
}

#[test]
fn the_model_waits_exactly_until_its_next_read() {
    let now = Instant::now();
    let mut model = Model::default();
    assert_eq!(model.wait(now), None, "a hidden page is never woken");
    model.visibility(true, now);
    assert_eq!(model.wait(now), Some(Duration::ZERO));
    let (send, receive) = mpsc::channel();
    assert!(model.start_using(CameraSettingsCommand::Snapshot, true, now, || receive));
    assert_eq!(model.wait(now), None, "its answer wakes the page itself");
    send.send(Ok(snapshot(1))).unwrap();
    assert!(model.poll(now));
    let later = now + Duration::from_millis(700);
    assert_eq!(model.wait(later), Some(Duration::from_millis(1300)));
    model.visibility(false, later);
    assert_eq!(model.wait(later), None);
}

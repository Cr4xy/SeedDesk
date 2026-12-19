use super::*;
use seeddesk_core::desktop_protocol::DesktopServiceProcess;

#[test]
fn notice_unknown_locations_preserve_completion_and_reject_unsafe_supplied_paths() {
    for (kind, allowed) in [
        (
            NoticeKind::Recovery,
            vec![Completion::Restored, Completion::RecoveryRequired],
        ),
        (NoticeKind::Durability, vec![Completion::Moved]),
        (
            NoticeKind::Failure(FailureReason::Io),
            vec![Completion::NotMoved],
        ),
    ] {
        let unknown = Notice {
            original: Vec::new(),
            trash: None,
            kind,
        };
        for completion in [
            Completion::NotMoved,
            Completion::Moved,
            Completion::Restored,
            Completion::RecoveryRequired,
        ] {
            assert_eq!(unknown.valid(completion), allowed.contains(&completion));
        }
        for invalid in [
            b"relative".to_vec(),
            b"/a/../b".to_vec(),
            b"/a/./b".to_vec(),
            b"/a\0b".to_vec(),
            vec![b'/'; 4097],
        ] {
            for completion in &allowed {
                assert!(!Notice {
                    original: invalid.clone(),
                    ..unknown.clone()
                }
                .valid(*completion));
                assert!(!Notice {
                    trash: Some(invalid.clone()),
                    ..unknown.clone()
                }
                .valid(*completion));
            }
        }
    }
    for completion in [Completion::Restored, Completion::RecoveryRequired] {
        let owner = actor(10, Some(11));
        let mut state = State::default();
        let token = state.begin(owner.clone(), 1, 7, true).unwrap();
        state.commit(&owner, token, true).unwrap();
        let notice = Notice {
            original: Vec::new(),
            trash: None,
            kind: NoticeKind::Recovery,
        };
        let body = encode_call(&Call::new(Operation::Finish {
            lease: token,
            completion,
            notice: Some(notice.clone()),
        }))
        .unwrap();
        let decoded: Call = serde_json::from_slice(&body).unwrap();
        let Operation::Finish {
            notice: Some(decoded),
            ..
        } = decoded.operation
        else {
            panic!("notice roundtrip")
        };
        assert_eq!(decoded, notice);
        assert_eq!(
            state
                .finish(&owner, token, completion, Some(decoded))
                .unwrap()
                .notice,
            Some(notice)
        );
    }
    assert!(Notice {
        original: b"/raw-\xff".to_vec(),
        trash: Some(b"/trash-\xfe".to_vec()),
        kind: NoticeKind::Durability
    }
    .valid(Completion::Moved));
    assert!(!Notice {
        original: Vec::new(),
        trash: Some(b"/trash".to_vec()),
        kind: NoticeKind::Failure(FailureReason::Io)
    }
    .valid(Completion::NotMoved));
}

fn actor(peer: u32, caller: Option<u32>) -> Actor {
    Actor::from_origin(
        "fixture-program".into(),
        DesktopApplicationInstance::Launch { serial: 1 },
        &DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: Default::default(),
            bus_application_id: Some("fixture-program".into()),
            peer: DesktopServiceProcess {
                pid: peer,
                start_ticks: u64::from(peer),
                program: "fixture-helper".into(),
            },
            delegated: caller.map(|pid| DesktopServiceProcess {
                pid,
                start_ticks: u64::from(pid),
                program: "fixture-caller".into(),
            }),
        },
    )
    .unwrap()
}

#[test]
fn generation_admission_bounds_work_across_distinct_helpers_until_settlement() {
    let mut state = State::default();
    let mut leases = Vec::new();
    for index in 1..=MAX_OPERATIONS {
        let owner = actor(100 + index as u32, Some(200 + index as u32));
        leases.push((
            state.begin(owner.clone(), 1, index as u64, true).unwrap(),
            owner,
        ));
    }
    assert_eq!(
        state.begin(actor(900, Some(901)), 1, 99, true),
        Err(Refusal::Limit)
    );
    let (token, owner) = &leases[0];
    state.commit(owner, *token, true).unwrap();
    state.closed(1);
    assert_eq!(
        state.begin(actor(900, Some(901)), 1, 99, true),
        Err(Refusal::Limit)
    );
    assert!(state
        .finish(&actor(901, None), *token, Completion::Moved, None)
        .is_err());
    let drained = state
        .finish(
            &actor(owner.peer_pid, None),
            *token,
            Completion::Moved,
            None,
        )
        .unwrap();
    assert_eq!(drained.watch, None);
    assert!(state.begin(actor(900, Some(901)), 1, 99, true).is_ok());
    assert!(state.valid());
}

#[test]
fn revocation_prevents_late_commit_but_retains_the_slot_until_worker_drains() {
    let mut state = State::default();
    let owner = actor(10, Some(11));
    let token = state.begin(owner.clone(), 1, 7, true).unwrap();
    assert_eq!(state.revoke(None), vec![7]);
    assert_eq!(
        state.commit(&owner, token, true),
        Err(Refusal::InvalidState)
    );
    assert!(state.active());
    assert!(state
        .finish(&owner, token, Completion::Moved, None)
        .is_err());
    assert_eq!(
        state
            .finish(&owner, token, Completion::NotMoved, None)
            .unwrap()
            .watch,
        Some(7)
    );
    assert!(!state.active());
}

#[test]
fn a_committing_worker_survives_revocation_and_migration_without_replay() {
    let mut state = State::default();
    let owner = actor(10, Some(11));
    let token = state.begin(owner.clone(), 4, 7, true).unwrap();
    state.commit(&owner, token, true).unwrap();
    assert!(state.revoke(None).is_empty());
    assert_eq!(
        state.commit(&owner, token, false),
        Err(Refusal::InvalidState)
    );
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(restored.valid());
    assert_eq!(
        restored.commit(&owner, token, true),
        Err(Refusal::InvalidState)
    );
    let result = restored
        .finish(&actor(10, None), token, Completion::Moved, None)
        .unwrap();
    assert_eq!(result.watch, Some(7));
    assert!(restored
        .finish(&actor(10, None), token, Completion::Moved, None)
        .is_err());
    assert!(restored.begin(owner, 5, 8, true).unwrap() > token);
}

#[test]
fn foreign_and_reused_process_identities_cannot_commit_or_release_a_lease() {
    let mut state = State::default();
    let owner = actor(10, Some(11));
    let token = state.begin(owner.clone(), 1, 7, true).unwrap();
    let mut reused = owner.clone();
    reused.peer_start += 1;
    assert_eq!(state.commit(&reused, token, true), Err(Refusal::CallerGone));
    assert!(state
        .finish(&reused, token, Completion::NotMoved, None)
        .is_err());
    let mut other_caller = owner.clone();
    other_caller.caller = Some((12, 12));
    assert_eq!(
        state.commit(&other_caller, token, true),
        Err(Refusal::CallerGone)
    );
    assert_eq!(state.commit(&owner, token, false), Err(Refusal::Locked));
    assert!(state.active());
}

#[test]
fn recovery_notices_preserve_raw_paths_and_reject_invalid_or_unearned_outcomes() {
    let mut state = State::default();
    let owner = actor(10, Some(11));
    let token = state.begin(owner.clone(), 1, 7, true).unwrap();
    state.commit(&owner, token, true).unwrap();
    let mut notice = Notice {
        original: b"/home/fixture/name\xff".to_vec(),
        trash: Some(b"/home/fixture/trash/name\xff".to_vec()),
        kind: NoticeKind::Recovery,
    };
    let original = notice.original.clone();
    notice.trash = Some(b"/home/fixture/../escape".to_vec());
    assert!(state
        .finish(
            &owner,
            token,
            Completion::RecoveryRequired,
            Some(notice.clone())
        )
        .is_err());
    notice.trash = Some(b"/home/fixture/trash/name\xff".to_vec());
    let finished = state
        .finish(&owner, token, Completion::RecoveryRequired, Some(notice))
        .unwrap();
    assert_eq!(finished.notice.unwrap().original, original);
}

#[test]
fn invalid_migrated_counts_and_tokens_never_supply_authority() {
    let mut state = State::default();
    let owner = actor(10, Some(11));
    state.begin(owner, 1, 7, true).unwrap();
    state.leases.push(state.leases[0].clone());
    assert!(!state.valid());
    state.leases.pop();
    state.next = 1;
    assert!(!state.valid());
    for reply in [Reply::Accepted, Reply::Finished, Reply::Revoked] {
        let valid = serde_json::to_vec(&reply).unwrap();
        assert_eq!(decode_reply(&valid).unwrap(), reply);
        let mut extra = serde_json::to_value(&reply).unwrap();
        extra["extra"] = serde_json::json!(true);
        assert!(decode_reply(&serde_json::to_vec(&extra).unwrap()).is_err());
    }
    assert!(decode_reply(br#"{"outcome":"accepted","outcome":"accepted"}"#).is_err());
    let configuration = encode_call(&Call::new(Operation::Configuration)).unwrap();
    assert!(matches!(
        Call::decode(&configuration).unwrap().operation,
        Operation::Configuration
    ));
    let mut extra: serde_json::Value = serde_json::from_slice(&configuration).unwrap();
    extra["operation"]["extra"] = serde_json::json!(true);
    assert!(Call::decode(&serde_json::to_vec(&extra).unwrap()).is_err());
}

#[test]
fn a_lost_begin_reply_can_drain_only_uncommitted_work_from_its_helper() {
    let mut state = State::default();
    let owner = actor(10, Some(11));
    let token = state.begin(owner.clone(), 4, 7, true).unwrap();
    state.closed(7);
    assert!(state.finish_unbegun(&actor(12, None), 4).is_err());
    assert!(state.active());
    assert_eq!(
        state.finish_unbegun(&actor(10, None), 4).unwrap().watch,
        None
    );
    assert!(!state.active());
    assert!(state.finish_unbegun(&actor(10, None), 4).is_err());
    // A drain on another relay can precede its delayed Begin. Absence is not
    // a successful drain; the helper must retain that uncertain local slot.
    assert!(state.finish_unbegun(&owner, 99).is_err());
    let delayed = state.begin(owner.clone(), 99, 9, true).unwrap();
    state.closed(9);
    assert!(state.active());
    assert!(state.commit(&owner, delayed, true).is_err());
    state.finish_unbegun(&actor(10, None), 99).unwrap();
    let next = state.begin(owner.clone(), 5, 8, true).unwrap();
    assert!(next > token);
    state.commit(&owner, next, true).unwrap();
    assert!(state.finish_unbegun(&actor(10, None), 5).is_err());
    assert!(state.active());
}

#[test]
fn kernel_ended_helper_retirement_is_birth_scoped_and_keeps_commit_uncertainty() {
    let mut state = State::default();
    let owner = actor(10, Some(11));
    let token = state.begin(owner.clone(), 1, 7, true).unwrap();
    state.commit(&owner, token, true).unwrap();
    state.closed(7);
    assert_eq!(state.closed_helpers(), vec![(10, 10)]);
    assert!(!state.helper_ended(10, 11).uncertain);
    assert!(state.active());
    assert!(state.helper_ended(10, 10).uncertain);
    assert!(!state.active());
    assert!(!state.helper_ended(10, 10).uncertain);
    let mut replacement = owner;
    replacement.peer_start = 12;
    state.begin(replacement, 1, 8, true).unwrap();
    assert!(!state.helper_ended(10, 10).uncertain);
    assert!(state.active());
}

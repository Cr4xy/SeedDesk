use super::*;
use crate::dynamic_launcher::authority::{OwnerKey, SourceBinding};
use seeddesk_core::desktop_protocol::DesktopApplicationInstance;

fn caller(app: &str, bus: &str, launch: u64) -> AuthenticatedCaller {
    AuthenticatedCaller::new(
        RuntimeOwner::new(
            OwnerKey::new(format!("registered:{app}"), format!("org.example.{app}")).unwrap(),
            bus.into(),
            ":1.5".into(),
            Some(DesktopApplicationInstance::Launch { serial: launch }),
            Some(ProcessBirth {
                pid: 10,
                start_ticks: 20,
            }),
        )
        .unwrap(),
        SourceBinding::new("install".into(), "revision".into(), "a".repeat(64)).unwrap(),
    )
    .unwrap()
}
fn helper() -> ProcessBirth {
    ProcessBirth {
        pid: 100,
        start_ticks: 200,
    }
}
fn registry() -> WatchRegistry {
    WatchRegistry::new("session-monotonic-epoch".into()).unwrap()
}

#[test]
fn watch_readiness_grace_does_not_truncate_new_token_deadlines() {
    let mut watches = registry();
    let owner = caller("App", "bus1", 1);
    watches.admit(5, 1, owner.clone(), helper()).unwrap();
    assert!(watches.settle_idle(5, |_| false).unwrap().is_empty());
    assert_eq!(watches.admission_deadline(), Some(30_005));
    assert_eq!(watches.operation(30_004, &owner, helper()).unwrap(), 1);
    // A token issued after a long prompt keeps its own absolute deadline.
    assert!(watches.settle_idle(500_000, |_| true).unwrap().is_empty());
    assert_eq!(watches.admission_deadline(), None);
    let retired = watches.settle_idle(500_001, |_| false).unwrap();
    assert_eq!(retired.len(), 1);
    assert_eq!(retired[0].request, 1);
    assert!(watches.watches().is_empty());
}

#[test]
fn idle_admission_expires_at_equality_and_never_accepts_late_first_work() {
    let mut watches = registry();
    let owner = caller("App", "bus1", 1);
    watches.admit(1, 1, owner.clone(), helper()).unwrap();
    assert!(watches.settle_idle(30_000, |_| false).unwrap().is_empty());
    assert_eq!(
        watches.operation(30_001, &owner, helper()),
        Err(Failure::Missing)
    );
    assert_eq!(watches.settle_idle(30_001, |_| false).unwrap().len(), 1);
}

#[test]
fn operations_bind_exact_runtime_source_and_original_helper() {
    let mut watches = registry();
    let owner = caller("App", "bus1", 1);
    watches.admit(0, 1, owner.clone(), helper()).unwrap();
    assert_eq!(
        watches.operation(
            1,
            &owner,
            ProcessBirth {
                start_ticks: 201,
                ..helper()
            }
        ),
        Err(Failure::WrongHelper)
    );
    for other in [
        caller("App", "bus2", 1),
        caller("App", "bus1", 2),
        caller("Other", "bus1", 1),
    ] {
        assert_eq!(
            watches.operation(1, &other, helper()),
            Err(Failure::Missing)
        );
    }
    let mut changed = owner.clone();
    changed.source.recipe_digest = "b".repeat(64);
    assert_eq!(
        watches.operation(1, &changed, helper()),
        Err(Failure::SourceChanged)
    );
    assert_eq!(watches.operation(2, &owner, helper()).unwrap(), 1);
}

#[test]
fn broker_closure_revokes_only_its_exact_internal_registration() {
    let mut watches = registry();
    let one = caller("One", "bus1", 1);
    let two = caller("Two", "bus2", 2);
    watches.admit(0, 1, one.clone(), helper()).unwrap();
    watches.admit(0, 2, two.clone(), helper()).unwrap();
    assert!(watches.closed(999).is_none());
    assert_eq!(watches.closed(1).unwrap().caller, one);
    assert!(watches.closed(1).is_none());
    assert_eq!(watches.operation(1, &two, helper()).unwrap(), 2);
    assert_eq!(watches.reconcile(|_| false).len(), 1);
}

#[test]
fn owner_and_generation_watch_limits_leave_existing_registrations_intact() {
    let mut watches = registry();
    let one = caller("One", "bus1", 1);
    watches.admit(0, 1, one.clone(), helper()).unwrap();
    assert_eq!(
        watches.admit(0, 9, one.clone(), helper()),
        Err(Failure::Duplicate)
    );
    assert_eq!(
        watches.admit(0, 1, caller("Other", "other", 1), helper()),
        Err(Failure::Duplicate)
    );
    watches
        .admit(0, 2, caller("One", "bus2", 2), helper())
        .unwrap();
    assert_eq!(
        watches.admit(0, 3, caller("One", "bus3", 3), helper()),
        Err(Failure::OwnerCapacity)
    );
    watches
        .admit(0, 3, caller("Two", "bus3", 3), helper())
        .unwrap();
    watches
        .admit(0, 4, caller("Three", "bus4", 4), helper())
        .unwrap();
    assert_eq!(
        watches.admit(0, 5, caller("Four", "bus5", 5), helper()),
        Err(Failure::GenerationCapacity)
    );
    assert_eq!(watches.operation(1, &one, helper()).unwrap(), 1);
}

#[test]
fn accepted_reload_revalidates_retained_watches_and_rejected_reload_changes_nothing() {
    let mut previous = registry();
    previous
        .admit(10, 1, caller("One", "bus1", 1), helper())
        .unwrap();
    previous
        .admit(10, 2, caller("Two", "bus2", 2), helper())
        .unwrap();
    let before = previous.clone();
    let encoded = serde_json::to_vec(&previous).unwrap();
    let snapshot = serde_json::from_slice(&encoded).unwrap();
    let (accepted, retired) =
        WatchRegistry::restore(snapshot, 20, "session-monotonic-epoch", |watch| {
            watch.request == 1
        })
        .unwrap();
    assert_eq!(accepted.watches().len(), 1);
    assert_eq!(accepted.admission_deadline(), Some(30_010));
    assert_eq!(retired[0].request, 2);
    assert_eq!(previous, before);
    assert_eq!(
        WatchRegistry::restore(previous.clone(), 20, "other-epoch", |_| true).unwrap_err(),
        Failure::IncompatibleSnapshot
    );
    assert_eq!(previous, before);
}

#[test]
fn malformed_snapshot_and_clock_or_deadline_overflow_cannot_create_authority() {
    let mut watches = registry();
    let owner = caller("One", "bus1", 1);
    assert_eq!(
        watches.admit(0, 0, owner.clone(), helper()),
        Err(Failure::InvalidFacts)
    );
    assert_eq!(
        watches.admit(u64::MAX, 1, owner.clone(), helper()),
        Err(Failure::DeadlineOverflow)
    );
    watches.admit(10, 1, owner.clone(), helper()).unwrap();
    assert_eq!(
        watches.operation(9, &owner, helper()),
        Err(Failure::ClockMovedBackwards)
    );
    for mutate in [
        |s: &mut WatchRegistry| s.version = 2,
        |s: &mut WatchRegistry| s.watches[0].request = 0,
        |s: &mut WatchRegistry| s.watches[0].helper.start_ticks = 0,
        |s: &mut WatchRegistry| s.watches[0].grace_deadline_ms += 1,
        |s: &mut WatchRegistry| s.watches.push(s.watches[0].clone()),
    ] {
        let mut bad = watches.clone();
        mutate(&mut bad);
        assert_eq!(
            WatchRegistry::restore(bad, 20, "session-monotonic-epoch", |_| true).unwrap_err(),
            Failure::IncompatibleSnapshot
        );
    }
    assert_eq!(
        WatchRegistry::restore(watches.clone(), 9, "session-monotonic-epoch", |_| true)
            .unwrap_err(),
        Failure::IncompatibleSnapshot
    );
    let debug = format!("{watches:?} {:?}", watches.watches()[0]);
    assert!(
        !debug.contains("org.example") && !debug.contains("bus1") && !debug.contains("revision")
    );
}

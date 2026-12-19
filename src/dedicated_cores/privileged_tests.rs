use super::*;
use std::process::Command;

#[derive(Default)]
struct ServicedHierarchy {
    group: Option<String>,
    /// An explicit kernel membership overrides the ordinary launch fixture.
    /// A present key with no group represents a process that has ended.
    memberships: std::collections::BTreeMap<u32, Option<String>>,
    refuse: bool,
    changed_identity: bool,
    applications: Vec<ServiceApplication>,
    releases: Vec<ServiceRelease>,
    stale: Vec<String>,
    ended: Vec<String>,
    removed: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct ServiceApplication {
    pid: u32,
    start: u64,
    cpus: BTreeSet<u32>,
    between: BTreeSet<u32>,
    settled: BTreeSet<u32>,
}

#[derive(Debug, PartialEq, Eq)]
struct ServiceRelease {
    group: String,
    between: BTreeSet<u32>,
    settled: BTreeSet<u32>,
}

impl crate::dedicated_cores::Hierarchy for ServicedHierarchy {
    fn apply_serviced(
        &mut self,
        pid: u32,
        start: u64,
        cpus: &BTreeSet<u32>,
        between: &BTreeSet<u32>,
        settled: &BTreeSet<u32>,
    ) -> io::Result<String> {
        if self.refuse {
            return Err(io::Error::other("installed operation is broken"));
        }
        self.applications.push(ServiceApplication {
            pid,
            start,
            cpus: cpus.clone(),
            between: between.clone(),
            settled: settled.clone(),
        });
        if self.changed_identity {
            return Ok("/seeddesk-dedicated-cores-74".into());
        }
        let group = "/seeddesk-dedicated-cores-73".to_owned();
        self.group = Some(group.clone());
        Ok(group)
    }
    fn release_serviced(
        &mut self,
        group: &str,
        between: &BTreeSet<u32>,
        settled: &BTreeSet<u32>,
    ) -> io::Result<()> {
        if self.refuse {
            return Err(io::Error::other("installed release is broken"));
        }
        assert!(!between.is_empty() && !settled.is_empty());
        self.releases.push(ServiceRelease {
            group: group.to_owned(),
            between: between.clone(),
            settled: settled.clone(),
        });
        self.group = None;
        Ok(())
    }
    fn group_of(&self, pid: u32) -> io::Result<Option<String>> {
        if let Some(group) = self.memberships.get(&pid) {
            return Ok(group.clone());
        }
        Ok(self.group.clone().or_else(|| {
            Some(
                "/user.slice/user-1000.slice/session-2.scope/seeddesk-applications/launch-9"
                    .to_owned(),
            )
        }))
    }
    fn confine(&mut self, _: &str, _: &BTreeSet<u32>) -> io::Result<()> {
        panic!("CPU division is one service transaction")
    }
    fn remove(&mut self, group: &str) -> io::Result<()> {
        assert!(
            !self.stale.iter().any(|stale| stale == group),
            "service must finish before readback"
        );
        self.removed.push(group.into());
        Ok(())
    }
    fn end_all(&mut self, group: &str) -> io::Result<()> {
        if self.refuse {
            return Err(io::Error::other("installed recovery is broken"));
        }
        self.ended.push(group.into());
        self.stale.retain(|stale| stale != group);
        Ok(())
    }
    fn top_level_groups(&self) -> io::Result<Vec<String>> {
        Ok(self.stale.clone())
    }
}

fn cores_fixture() -> crate::dedicated_cores::DedicatedCores<ServicedHierarchy> {
    use crate::dedicated_cores::{CoreMap, DedicatedCores};
    let map = CoreMap::from_topology(
        (0..4)
            .map(|cpu| (BTreeSet::from([cpu]), (0..4).collect(), 1))
            .collect(),
        &BTreeSet::from([0]),
    )
    .unwrap();
    DedicatedCores::new(
        ServicedHierarchy::default(),
        map,
        "/seeddesk-background-work.service".into(),
    )
}

#[test]
fn installed_route_preserves_broker_planning_and_service_identity_without_legacy_writes() {
    use crate::dedicated_cores::CoresOutcome;
    let mut manager = cores_fixture();
    manager.hierarchy_mut().refuse = true;
    assert!(manager
        .dedicate(42, 77, 1)
        .unwrap_err()
        .detail
        .contains("installed operation"));
    assert_eq!(manager.answer(42, CoresOutcome::Failed).held, 0);
    manager.hierarchy_mut().refuse = false;
    assert_eq!(manager.dedicate(42, 77, 1).unwrap(), Some(1));
    assert_eq!(
        manager.dedication(1).unwrap().group,
        "/seeddesk-dedicated-cores-73"
    );
    assert_eq!(manager.answer(42, CoresOutcome::Applied).held, 1);
    manager.hierarchy_mut().refuse = true;
    assert!(manager.dedicate(43, 78, 2).is_err());
    assert_eq!(manager.answer(42, CoresOutcome::Applied).held, 1);
    assert_eq!(manager.background_cpus(), "2-3");
    manager.hierarchy_mut().refuse = false;
    assert_eq!(
        manager.dedicate(43, 78, 3).unwrap_err().outcome,
        CoresOutcome::NotThatMany
    );
    assert_eq!(manager.hierarchy().applications.len(), 1);
    manager.hierarchy_mut().changed_identity = true;
    assert!(manager
        .dedicate(43, 78, 2)
        .unwrap_err()
        .detail
        .contains("partition identity"));
    assert_eq!(
        manager.dedication(1).unwrap().group,
        "/seeddesk-dedicated-cores-73"
    );
    assert_eq!(manager.answer(42, CoresOutcome::Applied).held, 1);
    manager.hierarchy_mut().changed_identity = false;
    assert_eq!(manager.dedicate(43, 78, 2).unwrap(), None);
    assert_eq!(manager.answer(42, CoresOutcome::Applied).held, 2);
    assert_eq!(
        manager.hierarchy().applications,
        [
            ServiceApplication {
                pid: 42,
                start: 77,
                cpus: BTreeSet::from([1]),
                between: BTreeSet::from([2, 3]),
                settled: BTreeSet::from([2, 3])
            },
            ServiceApplication {
                pid: 43,
                start: 78,
                cpus: BTreeSet::from([1, 2]),
                between: BTreeSet::from([3]),
                settled: BTreeSet::from([3])
            },
            ServiceApplication {
                pid: 43,
                start: 78,
                cpus: BTreeSet::from([1, 2]),
                between: BTreeSet::from([3]),
                settled: BTreeSet::from([3])
            },
        ]
    );
    manager.hierarchy_mut().refuse = true;
    assert!(manager.ended(1).is_err());
    assert!(manager.dedication(1).is_some());
    manager.hierarchy_mut().refuse = false;
    manager.ended(1).unwrap();
    assert!(manager.dedication(1).is_none());
    assert_eq!(
        manager.hierarchy().releases,
        [ServiceRelease {
            group: "/seeddesk-dedicated-cores-73".into(),
            between: BTreeSet::from([3]),
            settled: BTreeSet::from([1, 2, 3])
        }]
    );
    assert_eq!(manager.background_cpus(), "1-3");
    manager.give_back(42).unwrap();
    manager.ended(1).unwrap();
    assert_eq!(
        manager.hierarchy().releases.len(),
        1,
        "released identity is forgotten once"
    );
}

#[test]
fn background_work_and_ended_processes_are_refused_before_service_mutation() {
    use crate::dedicated_cores::CoresOutcome;
    for (membership, outcome) in [
        (
            Some("/seeddesk-background-work.service"),
            CoresOutcome::BackgroundWork,
        ),
        (
            Some("/seeddesk-background-work.service/work"),
            CoresOutcome::BackgroundWork,
        ),
        (None, CoresOutcome::Gone),
    ] {
        let mut manager = cores_fixture();
        manager
            .hierarchy_mut()
            .memberships
            .insert(42, membership.map(str::to_owned));
        let refused = manager.dedicate(42, 77, 1).unwrap_err();
        assert_eq!(refused.outcome, outcome);
        assert!(manager.hierarchy().applications.is_empty());
        assert!(manager.hierarchy().releases.is_empty());
        assert_eq!(manager.dedications().count(), 0);
        assert_eq!(manager.background_cpus(), "1-3");
        manager.hierarchy_mut().memberships.remove(&42);
        assert_eq!(
            manager.dedicate(42, 77, 1).unwrap(),
            Some(1),
            "refusal consumes no dedication identity"
        );
    }
}

#[test]
fn giving_back_a_standing_dedication_releases_its_service_handle_once() {
    use crate::dedicated_cores::CoresOutcome;
    let mut manager = cores_fixture();
    assert_eq!(manager.dedicate(42, 77, 2).unwrap(), Some(1));
    let group = manager.dedication(1).unwrap().group.clone();
    manager
        .hierarchy_mut()
        .memberships
        .insert(43, Some(group.clone()));
    manager.hierarchy_mut().refuse = true;
    assert!(manager.give_back(43).is_err());
    assert_eq!(manager.answer(42, CoresOutcome::Applied).held, 2);
    assert!(manager.dedication(1).is_some());
    assert!(manager.hierarchy().releases.is_empty());
    manager.hierarchy_mut().refuse = false;
    manager.give_back(43).unwrap();
    assert_eq!(
        manager.hierarchy().releases,
        [ServiceRelease {
            group,
            between: BTreeSet::from([3]),
            settled: BTreeSet::from([1, 2, 3]),
        }]
    );
    assert!(manager.dedication(1).is_none());
    assert_eq!(manager.answer(42, CoresOutcome::Applied).held, 0);
    assert_eq!(manager.background_cpus(), "1-3");
    // Even a stale membership read cannot release the forgotten dedication.
    manager.give_back(43).unwrap();
    manager.ended(1).unwrap();
    assert_eq!(manager.hierarchy().releases.len(), 1);
}

#[test]
fn startup_recovers_only_numbered_dedications_through_the_installed_service() {
    use crate::dedicated_cores::end_every_group;
    let groups = ["/seeddesk-dedicated-cores-4", "/seeddesk-dedicated-cores-9"];
    let foreign = "/seeddesk-dedicated-cores-x";
    let mut hierarchy = ServicedHierarchy {
        stale: groups
            .iter()
            .copied()
            .chain([foreign])
            .map(str::to_owned)
            .collect(),
        ..ServicedHierarchy::default()
    };
    let recovered = end_every_group(&mut hierarchy);
    assert_eq!(
        recovered
            .iter()
            .map(|(group, _)| group.as_str())
            .collect::<Vec<_>>(),
        groups
    );
    assert!(recovered.iter().all(|(_, result)| result.is_ok()));
    assert_eq!(hierarchy.ended, groups);
    assert_eq!(hierarchy.removed, groups);
    assert_eq!(hierarchy.stale, [foreign]);
    hierarchy.stale.push(groups[0].into());
    hierarchy.refuse = true;
    let refused = end_every_group(&mut hierarchy);
    assert_eq!(refused.len(), 1);
    assert!(refused[0].1.is_err());
    assert_eq!(
        hierarchy.removed.len(),
        2,
        "failed service recovery grants no completed readback"
    );
    assert!(hierarchy.stale.iter().any(|group| group == groups[0]));
}

fn fixture(case: &str) {
    let output = Command::new("/usr/bin/python3")
        .args(["-I", "-B"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("root/tests/test_dedicated_cores.py"))
        .args(["--case", case])
        .output()
        .expect("run the independent root component fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn fixed_masks_and_service_handles_have_bounded_unambiguous_encodings() {
    let cpus = BTreeSet::from([0, 2]);
    let empty = BTreeSet::new();
    assert_eq!(
        masks([&cpus, &empty, &empty]).unwrap(),
        [2_u32, 0, 2, 0, 0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>()
    );
    assert!(masks([&(0..=4096).collect(), &empty, &empty]).is_err());
    assert_eq!(handle("/seeddesk-dedicated-cores-42").unwrap(), 42);
    for group in [
        "/seeddesk-dedicated-cores-0",
        "/seeddesk-dedicated-cores-1/child",
        "/system.slice/unit",
        "/seeddesk-dedicated-cores--1",
    ] {
        assert!(handle(group).is_err());
    }
    fixture("test_fixed_masks_and_service_handles_have_bounded_unambiguous_encodings");
}

#[test]
fn uncertain_resize_reads_back_before_adopting_or_restoring_the_plan() {
    let old = BTreeSet::from([1]);
    let new = BTreeSet::from([1, 2]);
    let background = BTreeSet::from([3]);
    assert_eq!(
        resize_readback(&new, &background, &old, &new, &background),
        ResizeReadback::Applied
    );
    assert_eq!(
        resize_readback(&old, &background, &old, &new, &background),
        ResizeReadback::Unchanged
    );
    assert_eq!(
        resize_readback(&BTreeSet::from([2]), &background, &old, &new, &background),
        ResizeReadback::Restore
    );
    assert_eq!(
        resize_readback(&new, &BTreeSet::from([0, 3]), &old, &new, &background),
        ResizeReadback::Restore
    );
}

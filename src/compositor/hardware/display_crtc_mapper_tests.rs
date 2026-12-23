use super::*;

#[test]
fn vanished_kernel_connectors_cannot_keep_or_reclaim_cached_allocations() {
    let cached = BTreeMap::from([("A", vec![1, 2]), ("B", vec![1, 2]), ("C", vec![1, 2])]);
    let mut assignments = BTreeMap::from([("A", 1), ("B", 2)]);
    assign(
        &mut assignments,
        &current_candidates(cached.clone(), &BTreeSet::from(["A", "C"])),
    );
    assert_eq!(assignments, BTreeMap::from([("A", 1), ("C", 2)]));
    // Reappearing hardware cannot steal the replacement's working binding.
    assign(
        &mut assignments,
        &current_candidates(cached, &BTreeSet::from(["A", "B", "C"])),
    );
    assert_eq!(assignments, BTreeMap::from([("A", 1), ("C", 2)]));
}

#[test]
fn disabled_connectors_release_capacity_without_moving_working_outputs() {
    let mut assignments = BTreeMap::from([("A", 1), ("B", 2)]);
    assign(
        &mut assignments,
        &BTreeMap::from([("A", vec![1, 2]), ("B", vec![1, 2]), ("C", vec![1, 2])]),
    );
    assert_eq!(assignments, BTreeMap::from([("A", 1), ("B", 2)]));
    // Deliberate B-disable/C-enable at capacity uses the freed real CRTC.
    assign(
        &mut assignments,
        &BTreeMap::from([("A", vec![1, 2]), ("C", vec![1, 2])]),
    );
    assert_eq!(assignments, BTreeMap::from([("A", 1), ("C", 2)]));
    // A physical reconnect does not steal a working connector's controller.
    assign(
        &mut assignments,
        &BTreeMap::from([("A", vec![1, 2]), ("B", vec![1, 2]), ("C", vec![1, 2])]),
    );
    assert_eq!(assignments, BTreeMap::from([("A", 1), ("C", 2)]));
    assign(
        &mut assignments,
        &BTreeMap::from([("A", vec![1, 2]), ("B", vec![1, 2])]),
    );
    assert_eq!(assignments, BTreeMap::from([("A", 1), ("B", 2)]));
}

#[test]
fn allocations_never_invent_encoder_support_or_share_a_controller() {
    let mut assignments = BTreeMap::new();
    assign(
        &mut assignments,
        &BTreeMap::from([("A", vec![1]), ("B", vec![1]), ("C", vec![2])]),
    );
    assert_eq!(assignments, BTreeMap::from([("A", 1), ("C", 2)]));
    assign(
        &mut assignments,
        &BTreeMap::from([("A", vec![]), ("B", vec![1]), ("C", vec![2])]),
    );
    assert_eq!(assignments, BTreeMap::from([("B", 1), ("C", 2)]));
}

#[test]
fn constrained_newcomers_can_rearrange_new_allocations_but_not_working_bindings() {
    let candidates = BTreeMap::from([("A", vec![1, 2]), ("B", vec![1])]);
    let mut assignments = BTreeMap::new();
    assign(&mut assignments, &candidates);
    assert_eq!(assignments, BTreeMap::from([("A", 2), ("B", 1)]));
    let mut assignments = BTreeMap::from([("A", 1)]);
    assign(&mut assignments, &candidates);
    assert_eq!(assignments, BTreeMap::from([("A", 1)]));
}

/// A laptop whose panel and dock share three pipes. A dock's MultiStream
/// ports are new connector objects each time it is plugged in.
#[test]
fn a_dock_returning_under_new_connectors_never_moves_the_panel() {
    const PANEL: u32 = 95;
    let pipes = [51, 72, 93].map(|raw| smithay::reexports::drm::control::from_u32(raw).unwrap());
    let candidates = |connectors: &[u32], order: [usize; 3]| {
        connectors
            .iter()
            .map(|&connector| (connector, order.map(|pipe| pipes[pipe]).to_vec()))
            .collect::<BTreeMap<u32, Vec<crtc::Handle>>>()
    };
    let distinct = |assignments: &BTreeMap<u32, crtc::Handle>| {
        assignments
            .values()
            .map(|crtc| u32::from(*crtc))
            .collect::<BTreeSet<_>>()
            .len()
    };
    let mut assignments = BTreeMap::new();
    assign(&mut assignments, &candidates(&[PANEL], [1, 0, 2]));
    assert_eq!(assignments, BTreeMap::from([(PANEL, pipes[1])]));
    assign(&mut assignments, &candidates(&[PANEL, 120, 121], [0, 1, 2]));
    assert_eq!(assignments[&PANEL], pipes[1]);
    assert_eq!(distinct(&assignments), 3);

    // Undocked while asleep: the scanner still remembers the ports.
    let remembered = candidates(&[PANEL, 120, 121], [0, 1, 2]);
    assign(
        &mut assignments,
        &current_candidates(remembered, &BTreeSet::from([PANEL])),
    );
    assert_eq!(assignments, BTreeMap::from([(PANEL, pipes[1])]));

    // Plugged in again, enumerated under other numbers below the panel's and
    // with the pipes listed the other way round; a third monitor has none left.
    for order in [[2, 1, 0], [0, 1, 2], [1, 2, 0]] {
        assign(&mut assignments, &candidates(&[31, 32, 33, PANEL], order));
        assert_eq!(assignments[&PANEL], pipes[1], "{order:?}");
        assert_eq!(
            assignments.keys().copied().collect::<Vec<_>>(),
            [31, 32, PANEL],
            "{order:?}"
        );
        assert_eq!(distinct(&assignments), 3, "{order:?}");
    }
    let docked = assignments.clone();
    assign(
        &mut assignments,
        &candidates(&[PANEL, 33, 32, 31], [0, 2, 1]),
    );
    assert_eq!(assignments, docked, "a reordered list moved a display");
}

/// A card that answers no enumeration, as one waking from sleep can.
struct SilentCard(std::fs::File);
impl AsFd for SilentCard {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl smithay::reexports::drm::Device for SilentCard {}
impl ControlDevice for SilentCard {
    fn resource_handles(
        &self,
    ) -> std::io::Result<smithay::reexports::drm::control::ResourceHandles> {
        Err(std::io::Error::from_raw_os_error(libc::EIO))
    }
}

#[test]
fn a_failed_enumeration_declares_no_connector_gone_and_disabling_frees_its_pipe() {
    let [panel, dock]: [connector::Handle; 2] =
        [95, 120].map(|raw| smithay::reexports::drm::control::from_u32(raw).unwrap());
    let pipe: crtc::Handle = smithay::reexports::drm::control::from_u32(51).unwrap();
    let mut mapper = DisplayCrtcMapper {
        assignments: BTreeMap::from([(u32::from(dock), pipe)]),
        present: Some(BTreeSet::from([u32::from(panel)])),
        ..Default::default()
    };
    assert!(mapper.connector_is_current(panel));
    assert!(!mapper.connector_is_current(dock));
    mapper.set_enabled(dock, false);
    assert!(mapper.is_disabled(dock));
    assert_eq!(mapper.crtc_for_connector(&dock), None);
    mapper.set_enabled(dock, true);
    assert!(!mapper.is_disabled(dock));
    assert_eq!(
        mapper.crtc_for_connector(&dock),
        None,
        "enabling waits for the next allocation"
    );

    let card = SilentCard(tempfile::tempfile().unwrap());
    mapper.map(&card, std::iter::empty());
    assert!(mapper.connector_is_current(panel));
    assert!(mapper.connector_is_current(dock));
}

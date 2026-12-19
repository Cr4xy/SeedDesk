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

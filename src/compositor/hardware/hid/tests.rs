use super::*;

#[test]
fn unchanged_grants_and_permanent_refusals_make_no_request() {
    let now = clock::behaviour();
    let file = crate::privileged_hid::pin(Path::new("/dev/null")).unwrap();
    let stamp = Stamp::of(&file.metadata().unwrap());
    let mut node = Node::new(
        file,
        SessionHidDevice {
            vendor: 1,
            product: 2,
        },
        stamp,
        now,
    );
    assert!(node.needs_grant(stamp, now, false));
    node.applied = true;
    node.retry = Retry::default();
    assert!(!node.needs_grant(stamp, now + Duration::from_secs(100), true));
    node.applied = false;
    node.retry.fail(now, true);
    assert!(!node.needs_grant(stamp, now + Duration::from_secs(100), true));
    let mut changed = stamp;
    changed.changed.1 += 1;
    assert!(node.needs_grant(changed, now, false));
    node.retry = Retry::pending(now); // a new declaration permits another attempt
    assert!(node.needs_grant(stamp, now, false));
}

#[test]
fn transient_retries_back_off_and_service_recovery_clears_the_delay() {
    let now = clock::behaviour();
    let mut retry = Retry::pending(now);
    for seconds in [2, 4, 8, 16, 30, 30] {
        retry.fail(now, false);
        assert!(!retry.due(now + Duration::from_secs(seconds - 1), false));
        assert!(retry.due(now + Duration::from_secs(seconds), false));
    }
    retry.recovered(now);
    assert!(retry.due(now, false));
    retry.fail(now, false);
    assert!(retry.due(now + Duration::from_secs(2), false));
    retry.fail(now, true);
    retry.recovered(now);
    assert!(!retry.due(now + Duration::from_secs(100), false));
}

#[test]
fn launch_override_stops_at_the_whole_reconcile_deadline() {
    let now = clock::behaviour();
    let mut retry = Retry::pending(now);
    retry.fail(now, false);
    let deadline = now + Duration::from_secs(1);
    let fence = LaunchFence {
        deadline,
        answer: mpsc::channel().0,
    };
    assert!(retry.due(now, fence.pending_at(now)));
    assert!(!retry.due(deadline, fence.pending_at(deadline)));
    assert!(!retry.due(deadline, false));
    retry.fail(now, true);
    assert!(!retry.due(now, fence.pending_at(now)));
}

#[test]
fn merge_session_hid_devices_deduplicates_preserving_order() {
    let first = SessionHidDevice {
        vendor: 0x1234,
        product: 0x0001,
    };
    let second = SessionHidDevice {
        vendor: 0xabcd,
        product: 0x0002,
    };
    let merged = merge_session_hid_devices(&[first], [first, second, second]);
    assert_eq!(merged, vec![first, second]);
}

#[test]
fn only_nodes_the_root_service_granted_are_published_for_app_sandboxes() {
    let now = clock::behaviour();
    // A vendor-defined light (one interface on usage page 0xFF00), which the
    // root service's check grants, and a node it refused.
    let light = SessionHidDevice {
        vendor: 0x4a7e,
        product: 0x02c1,
    };
    let node = |path: &str| {
        let file = crate::privileged_hid::pin(Path::new(path)).unwrap();
        let stamp = Stamp::of(&file.metadata().unwrap());
        Node::new(file, light, stamp, now)
    };
    let mut granted = node("/dev/null");
    granted.applied = true;
    let refused = node("/dev/zero");
    let grants = BTreeMap::from([
        (PathBuf::from("/dev/hidraw3"), granted),
        (PathBuf::from("/dev/hidraw4"), refused),
    ]);
    let published = GrantedHidNodes::default();
    assert!(published.snapshot().is_empty(), "nothing before the worker");
    published.replace(applied_nodes(&grants));
    let expected = HidNodeIdentity::of(&fs::metadata("/dev/null").unwrap());
    assert_eq!(published.snapshot(), BTreeSet::from([expected]));
    assert!(!published
        .snapshot()
        .contains(&HidNodeIdentity::of(&fs::metadata("/dev/zero").unwrap())));
}

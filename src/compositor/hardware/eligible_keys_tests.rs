use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    Physical,
    Virtual(u64),
    Remote(u64),
}

#[test]
fn intercepted_raw_hold_does_not_prevent_the_first_eligible_source() {
    let mut keys = EligibleKeys::default();
    // An intercepted physical Down has no native delivery entry.
    assert_eq!(keys.press(Source::Virtual(1), 30, 7), Press::First);
    assert_eq!(keys.release(Source::Physical, 30), Release::Unowned);
    assert_eq!(keys.release(Source::Virtual(1), 30), Release::Last(7));
}

#[test]
fn delayed_physical_acceptance_joins_an_existing_native_down_once() {
    let mut keys = EligibleKeys::default();
    assert_eq!(keys.press(Source::Virtual(1), 30, 7), Press::First);
    assert_eq!(keys.press(Source::Physical, 30, 7), Press::Shared);
    assert_eq!(keys.press(Source::Physical, 30, 7), Press::Duplicate);
    assert_eq!(keys.release(Source::Virtual(1), 30), Release::Shared);
    assert_eq!(keys.release(Source::Physical, 30), Release::Last(7));
    assert_eq!(keys.release(Source::Physical, 30), Release::Unowned);
}

#[test]
fn retiring_a_source_preserves_all_other_eligible_sources() {
    let mut keys = EligibleKeys::default();
    assert_eq!(keys.press(Source::Physical, 42, 7), Press::First);
    assert_eq!(keys.press(Source::Virtual(1), 42, 7), Press::Shared);
    assert_eq!(keys.press(Source::Remote(2), 42, 7), Press::Shared);
    assert_eq!(keys.press(Source::Remote(2), 30, 7), Press::First);
    assert_eq!(keys.retire_source(Source::Remote(2)), [(30, 7)]);
    assert!(keys.retire_source(Source::Virtual(1)).is_empty());
    assert_eq!(keys.release(Source::Physical, 42), Release::Last(7));
    assert!(keys.retire_source(Source::Remote(2)).is_empty());
}

#[test]
fn an_old_route_must_retire_before_admitting_a_new_route() {
    let mut keys = EligibleKeys::default();
    assert_eq!(keys.press(Source::Virtual(1), 30, 7), Press::First);
    assert_eq!(keys.press(Source::Virtual(2), 30, 8), Press::RouteChanged);
    assert_eq!(keys.release(Source::Virtual(2), 30), Release::Unowned);
    assert_eq!(keys.retire_source(Source::Virtual(1)), [(30, 7)]);
    assert_eq!(keys.press(Source::Virtual(2), 30, 8), Press::First);
    assert_eq!(keys.retire_source(Source::Virtual(2)), [(30, 8)]);
}

use super::{validate, Identities, MAX_BYTES};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn repeated_long_keys_keep_their_identity_and_distinct_full_keys_do_not_collide() {
    let prefix = "長いキー".repeat(1024);
    let first_key = format!("{prefix}/first");
    let second_key = format!("{prefix}/second");
    let mut identities = Identities::default();

    assert_eq!(identities.get(&first_key), None);
    let first = identities.intern(&first_key).unwrap();
    let second = identities.intern(&second_key).unwrap();
    assert_ne!(first, 0);
    assert_ne!(second, 0);
    assert_ne!(first, second);
    assert_eq!(identities.intern(&first_key.clone()), Some(first));
    assert_eq!(identities.get(&first_key), Some(first));
    assert_eq!(identities.get(&second_key), Some(second));
    assert_eq!(identities.get(&prefix), None);
    assert_eq!(identities.by_key.len(), 2);
}

#[test]
fn identities_are_not_recycled_across_registries_or_after_drop() {
    let mut first_registry = Identities::default();
    let first = first_registry.intern("same-key").unwrap();
    let mut second_registry = Identities::default();
    let second = second_registry.intern("same-key").unwrap();
    drop(first_registry);
    let mut replacement = Identities::default();
    let third = replacement.intern("same-key").unwrap();

    assert_eq!(BTreeSet::from([first, second, third]).len(), 3);
    assert!([first, second, third].into_iter().all(|id| id != 0));
    assert_eq!(second_registry.intern("same-key"), Some(second));
    assert_eq!(replacement.intern("same-key"), Some(third));
}

#[test]
fn lookup_and_repeated_admission_do_not_consume_an_identity() {
    let allocator = AtomicU64::new(0);
    let mut identities = Identities::default();

    assert_eq!(identities.get("first"), None);
    assert!(identities.by_key.is_empty());
    assert_eq!(allocator.load(Ordering::Relaxed), 0);
    assert_eq!(
        identities.intern_with_allocator("first", &allocator),
        Some(1)
    );
    assert_eq!(identities.get("missing"), None);
    assert_eq!(
        identities.intern_with_allocator("first", &allocator),
        Some(1)
    );
    assert_eq!(allocator.load(Ordering::Relaxed), 1);
    assert_eq!(
        identities.intern_with_allocator("second", &allocator),
        Some(2)
    );
}

#[test]
fn exhaustion_admits_the_last_identity_and_preserves_existing_keys() {
    let allocator = AtomicU64::new(u64::MAX - 2);
    let mut first = Identities::default();
    let mut second = Identities::default();

    assert_eq!(
        first.intern_with_allocator("before-last", &allocator),
        Some(u64::MAX - 1)
    );
    assert_eq!(
        first.intern_with_allocator("before-last", &allocator),
        Some(u64::MAX - 1)
    );
    assert_eq!(
        second.intern_with_allocator("last", &allocator),
        Some(u64::MAX)
    );
    for _ in 0..2 {
        assert_eq!(first.intern_with_allocator("rejected", &allocator), None);
        assert_eq!(second.intern_with_allocator("rejected", &allocator), None);
        assert_eq!(first.get("rejected"), None);
        assert_eq!(second.get("rejected"), None);
        assert_eq!(first.get("before-last"), Some(u64::MAX - 1));
        assert_eq!(
            first.intern_with_allocator("before-last", &allocator),
            Some(u64::MAX - 1)
        );
        assert_eq!(second.get("last"), Some(u64::MAX));
        assert_eq!(
            second.intern_with_allocator("last", &allocator),
            Some(u64::MAX)
        );
        assert_eq!(allocator.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(first.by_key.len(), 1);
        assert_eq!(second.by_key.len(), 1);
    }
    drop(first);
    let mut replacement = Identities::default();
    assert_eq!(
        replacement.intern_with_allocator("before-last", &allocator),
        None
    );
    assert!(replacement.by_key.is_empty());
}

#[test]
fn validation_accepts_exact_ascii_and_utf8_byte_bounds() {
    assert_eq!(MAX_BYTES, 128);
    let ascii = "a".repeat(MAX_BYTES);
    let utf8 = "é".repeat(MAX_BYTES / 2);
    let mut seen = BTreeSet::new();

    assert_eq!(validate("readable-control:7", &mut seen), Ok(()));
    assert_eq!(validate(&ascii, &mut seen), Ok(()));
    assert_eq!(validate(&utf8, &mut seen), Ok(()));
    assert_eq!(seen.len(), 3);
}

#[test]
fn validation_rejects_invalid_ids_without_admitting_them() {
    let oversized_ascii = "a".repeat(MAX_BYTES + 1);
    let oversized_utf8 = format!("{}a", "é".repeat(MAX_BYTES / 2));
    let mut seen = BTreeSet::new();

    for invalid in [
        "",
        oversized_ascii.as_str(),
        oversized_utf8.as_str(),
        "control\0id",
        "control\nid",
        "control\x7fid",
        "control\u{85}id",
    ] {
        assert_eq!(
            validate(invalid, &mut seen),
            Err("inventory control ID is empty, oversized, invalid, or duplicated")
        );
        assert!(seen.is_empty());
    }
}

#[test]
fn validation_rejects_duplicate_contents_in_the_same_scope() {
    let first = String::from("same-id");
    let duplicate = first.clone();
    let mut seen = BTreeSet::new();

    assert_eq!(validate(&first, &mut seen), Ok(()));
    assert_eq!(
        validate(&duplicate, &mut seen),
        Err("inventory control ID is empty, oversized, invalid, or duplicated")
    );
    assert_eq!(seen.len(), 1);
    assert_eq!(validate(&duplicate, &mut BTreeSet::new()), Ok(()));
}

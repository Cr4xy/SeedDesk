use super::*;

#[test]
fn newest_payload_owns_one_notification_and_cancel_does_not_lose_its_wake() {
    let slot = Slot::default();
    assert!(slot.replace(1));
    for value in 2..100 {
        assert!(!slot.replace(value));
    }
    assert_eq!(slot.take(), Some(99));
    assert!(slot.replace(100));
    slot.clear();
    assert!(!slot.replace(101));
    assert_eq!(slot.take(), Some(101));
    assert!(slot.replace(102));
    slot.clear();
    assert_eq!(slot.take(), None);
    assert!(slot.replace(103));
}

#[test]
fn replacement_drops_the_previous_payload_without_retaining_a_history() {
    struct Value(Arc<()>);
    let observed = Arc::new(());
    let slot = Slot::default();
    for _ in 0..100 {
        slot.replace(Value(Arc::clone(&observed)));
        assert_eq!(Arc::strong_count(&observed), 2);
    }
    let value = slot.take().unwrap();
    assert!(Arc::ptr_eq(&value.0, &observed));
    drop(value);
    assert_eq!(Arc::strong_count(&observed), 1);
}

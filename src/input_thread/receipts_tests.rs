use super::receipts::{kernel_input_id, InputConsumption, InputSource};
use crate::desktop_observation::{
    ObservedInputEvent, ObservedInputGeneration as Generation, ObservedInputKind as Kind,
    MAX_OBSERVED_INPUT_DEVICES, MAX_OBSERVED_INPUT_EVENTS,
};

fn admit(consumed: &mut InputConsumption, event: ObservedInputEvent) -> Option<u64> {
    let serial = consumed.receive(event);
    if event.kind == Kind::PointerMotion {
        if let Some(serial) = serial {
            consumed.queue_motion(serial);
        }
    }
    serial
}

fn connected() -> (InputSource, InputConsumption) {
    let mut source = InputSource::default();
    let mut consumed = InputConsumption::default();
    let arrival = source.added(1, "device", Some(123), Some(456));
    assert_eq!(admit(&mut consumed, arrival), Some(1));
    consumed.routed(1, Generation::NotRequired);
    (source, consumed)
}

#[test]
fn source_delivery_and_an_early_reply_do_not_complete_unrouted_input() {
    let (mut source, mut consumed) = connected();
    let motion = source
        .event(1, "device", Some(100), Kind::PointerMotion)
        .unwrap();
    admit(&mut consumed, motion);
    let early = consumed.begin_generation();
    consumed.finish_generation(early, true);
    assert_eq!(consumed.watermark().unwrap().serial, 1);
    assert!(!consumed.observation().unwrap().events[1].broker_routed);
    consumed.routed_motion(true);
    consumed.finish_generation(early, true);
    assert_eq!(consumed.watermark().unwrap().serial, 1);
    let actual = consumed.begin_generation();
    consumed.finish_generation((actual.0, actual.1 + 1), true);
    assert_eq!(consumed.watermark().unwrap().serial, 1);
    consumed.finish_generation(actual, true);
    assert_eq!(consumed.watermark().unwrap().serial, motion.serial);
}

#[test]
fn motion_acknowledgement_before_actual_queue_admission_changes_no_receipt() {
    let (mut source, mut consumed) = connected();
    let motion = source
        .event(1, "device", Some(100), Kind::PointerMotion)
        .unwrap();
    consumed.receive(motion);
    consumed.routed_motion(false);
    let observed = consumed.observation().unwrap();
    assert!(!observed.events[1].broker_routed);
    assert!(!observed.devices[0].broker_routed);
    assert_eq!(observed.settled.unwrap().serial, 1);
    consumed.queue_motion(motion.serial);
    consumed.routed_motion(false);
    assert_eq!(consumed.watermark().unwrap().serial, motion.serial);
}

#[test]
fn later_routing_and_later_generation_cannot_skip_held_earlier_work() {
    let (mut source, mut consumed) = connected();
    for micros in [100, 200] {
        let event = source
            .event(1, "device", Some(micros), Kind::PointerMotion)
            .unwrap();
        admit(&mut consumed, event);
        consumed.routed_motion(true);
        let request = consumed.begin_generation();
        if micros == 200 {
            consumed.finish_generation(request, true);
        }
    }
    assert_eq!(consumed.watermark().unwrap().serial, 1);
    consumed.finish_generation((1, 1), true);
    assert_eq!(consumed.watermark().unwrap().serial, 3);
}

#[test]
fn failed_generation_stays_failed_after_duplicate_success() {
    let (mut source, mut consumed) = connected();
    admit(
        &mut consumed,
        source
            .event(1, "device", Some(100), Kind::PointerMotion)
            .unwrap(),
    );
    consumed.routed_motion(true);
    let request = consumed.begin_generation();
    consumed.finish_generation(request, false);
    consumed.finish_generation(request, true);
    consumed.routed(2, Generation::Applied);
    assert_eq!(consumed.watermark().unwrap().serial, 1);
    assert_eq!(
        consumed.observation().unwrap().events[1].generation,
        Generation::Failed
    );
}

#[test]
fn removal_and_reused_kernel_number_do_not_reuse_an_incarnation() {
    let (mut source, mut consumed) = connected();
    let removed = source.removed(1, "device").unwrap();
    admit(&mut consumed, removed);
    consumed.routed(removed.serial, Generation::NotRequired);
    assert!(source.event(1, "device", Some(100), Kind::Key).is_none());
    let replacement = source.added(1, "device", Some(123), Some(457));
    assert_ne!(replacement.device_incarnation, removed.device_incarnation);
    admit(&mut consumed, replacement);
    consumed.routed(replacement.serial, Generation::NotRequired);
    let mut stale = source.event(1, "device", Some(200), Kind::Key).unwrap();
    stale.device_incarnation = removed.device_incarnation;
    assert_eq!(admit(&mut consumed, stale), None);
    assert!(consumed.watermark().is_none());
}

#[test]
fn an_old_epoch_reply_cannot_complete_the_next_epochs_request() {
    let (mut source, mut consumed) = connected();
    admit(
        &mut consumed,
        source
            .event(1, "device", Some(100), Kind::PointerMotion)
            .unwrap(),
    );
    consumed.routed_motion(true);
    let old = consumed.begin_generation();
    let new = source
        .event(2, "device", Some(100), Kind::PointerMotion)
        .unwrap();
    admit(&mut consumed, new);
    consumed.routed_motion(true);
    let current = consumed.begin_generation();
    consumed.finish_generation(old, true);
    assert!(consumed.watermark().is_none());
    consumed.finish_generation(current, true);
    assert_eq!(consumed.watermark().unwrap().source_epoch, 2);
}

#[test]
fn missing_reordered_or_repeated_serials_never_certify_a_prefix() {
    for delivered in [[3, 2], [2, 2]] {
        let (mut source, mut consumed) = connected();
        let mut event = source.event(1, "device", Some(100), Kind::Key).unwrap();
        for serial in delivered {
            event.serial = serial;
            admit(&mut consumed, event);
            consumed.routed(serial, Generation::Applied);
        }
        assert!(consumed.watermark().is_none());
        assert!(!consumed.observation().unwrap().ordered);
    }
}

#[test]
fn bounded_history_does_not_lose_a_large_deferred_motion_batch() {
    let (mut source, mut consumed) = connected();
    for micros in 0..MAX_OBSERVED_INPUT_EVENTS as u64 * 8 {
        let event = source
            .event(1, "device", Some(micros), Kind::PointerMotion)
            .unwrap();
        admit(&mut consumed, event);
    }
    let observation = consumed.observation().unwrap();
    assert_eq!(observation.events.len(), MAX_OBSERVED_INPUT_EVENTS);
    assert!(observation.history_truncated);
    assert!(observation.ordered);
    assert_eq!(consumed.watermark().unwrap().serial, 1);
    consumed.routed_motion(true);
    let request = consumed.begin_generation();
    let later = source.event(1, "device", Some(10000), Kind::Key).unwrap();
    admit(&mut consumed, later);
    consumed.routed(later.serial, Generation::Applied);
    assert_eq!(consumed.watermark().unwrap().serial, 1);
    consumed.finish_generation(request, true);
    assert_eq!(consumed.watermark().unwrap().serial, later.serial);
}

#[test]
fn failure_custody_survives_diagnostic_eviction() {
    let (mut source, mut consumed) = connected();
    let failed = source.event(1, "device", Some(100), Kind::Key).unwrap();
    admit(&mut consumed, failed);
    consumed.routed(failed.serial, Generation::Failed);
    for micros in 0..MAX_OBSERVED_INPUT_EVENTS as u64 * 2 {
        let event = source
            .event(1, "device", Some(micros + 200), Kind::Key)
            .unwrap();
        admit(&mut consumed, event);
        consumed.routed(event.serial, Generation::Applied);
    }
    assert!(consumed.observation().unwrap().history_truncated);
    assert_eq!(consumed.watermark().unwrap().serial, 1);
    consumed.routed(failed.serial, Generation::Applied);
    assert_eq!(consumed.watermark().unwrap().serial, 1);
}

#[test]
fn an_owned_devices_latest_receipt_survives_unrelated_input_history() {
    let (mut source, mut consumed) = connected();
    let other = source.added(1, "other", Some(456), Some(789));
    admit(&mut consumed, other);
    consumed.routed(other.serial, Generation::Applied);
    let target = source
        .event(1, "device", Some(100), Kind::PointerMotion)
        .unwrap();
    admit(&mut consumed, target);
    consumed.routed_motion(true);
    let request = consumed.begin_generation();
    for micros in 0..MAX_OBSERVED_INPUT_EVENTS as u64 * 2 {
        let event = source.event(1, "other", Some(micros), Kind::Key).unwrap();
        admit(&mut consumed, event);
        consumed.routed(event.serial, Generation::Applied);
    }
    let latest = |consumed: &InputConsumption| {
        consumed
            .observation()
            .unwrap()
            .devices
            .into_iter()
            .find(|record| record.event.device_incarnation == target.device_incarnation)
            .unwrap()
    };
    assert!(consumed
        .observation()
        .unwrap()
        .events
        .iter()
        .all(|record| record.event != target));
    assert_eq!(latest(&consumed).event, target);
    assert_eq!(latest(&consumed).generation, Generation::Pending);
    assert_eq!(consumed.watermark().unwrap().serial, other.serial);
    consumed.finish_generation(request, true);
    assert_eq!(latest(&consumed).generation, Generation::Applied);
    assert!(consumed.watermark().unwrap().serial > target.serial);
}

#[test]
fn device_capacity_refuses_new_admission_without_evicting_active_receipts() {
    let (mut source, mut consumed) = connected();
    for number in 1..MAX_OBSERVED_INPUT_DEVICES * 2 {
        let event = source.added(
            1,
            &format!("other-{number}"),
            Some(number as u64 + 500),
            Some(number as u64 + 900),
        );
        admit(&mut consumed, event);
        consumed.routed(event.serial, Generation::Applied);
    }
    let observed = consumed.observation().unwrap();
    assert_eq!(observed.devices.len(), MAX_OBSERVED_INPUT_DEVICES);
    assert!(observed
        .devices
        .iter()
        .any(|record| record.event.device_incarnation == 1));
    assert!(observed
        .devices
        .iter()
        .all(|record| record.event.device_incarnation <= MAX_OBSERVED_INPUT_DEVICES as u64));
    let removed = source.removed(1, "other-1").unwrap();
    admit(&mut consumed, removed);
    consumed.routed(removed.serial, Generation::Applied);
    let next = source.added(1, "replacement", Some(999), Some(1000));
    admit(&mut consumed, next);
    consumed.routed(next.serial, Generation::Applied);
    let observed = consumed.observation().unwrap();
    assert!(observed.devices.iter().any(|record| record.event == next));
    assert!(observed
        .devices
        .iter()
        .any(|record| record.event == removed));
    assert!(observed
        .devices
        .iter()
        .any(|record| record.event.device_incarnation == 1));
}

#[test]
fn source_device_ordinal_distinguishes_equal_timestamps_and_rejects_a_gap() {
    let (mut source, mut consumed) = connected();
    let first = source.event(1, "device", Some(100), Kind::Key).unwrap();
    admit(&mut consumed, first);
    consumed.routed(first.serial, Generation::Applied);
    let second = source.event(1, "device", Some(100), Kind::Key).unwrap();
    assert_eq!(second.device_serial, first.device_serial + 1);
    admit(&mut consumed, second);
    consumed.routed(second.serial, Generation::Applied);
    let mut missing = source.event(1, "device", Some(100), Kind::Key).unwrap();
    missing.device_serial += 1;
    assert!(admit(&mut consumed, missing).is_none());
    assert!(consumed.watermark().is_none());
}

#[test]
fn original_kernel_input_parent_distinguishes_a_reused_evdev_minor() {
    use std::path::Path;
    let old_path = Path::new("/sys/devices/virtual/input/input0/event7");
    let replacement_path = Path::new("/sys/devices/virtual/input/input99/event7");
    assert_eq!(kernel_input_id(old_path), Some(0));
    assert_eq!(kernel_input_id(replacement_path), Some(99));
    for bad in [
        "/sys/dev/char/13:71",
        "/sys/input/event7",
        "/sys/inputx/event7",
        "/sys/input-1/event7",
        "/sys/input99/eventx",
        "/sys/input99/event7/child",
    ] {
        assert_eq!(kernel_input_id(Path::new(bad)), None);
    }
    let mut source = InputSource::default();
    let old = source.added(1, "reused", Some(123), kernel_input_id(old_path));
    let removed = source.removed(1, "reused").unwrap();
    let replacement = source.added(1, "reused", Some(123), kernel_input_id(replacement_path));
    // Delivery can be delayed until after replacement. Each envelope keeps
    // its original allocation; consulting the replacement is never needed.
    let mut consumed = InputConsumption::default();
    for event in [old, removed, replacement] {
        admit(&mut consumed, event);
        consumed.routed(event.serial, Generation::Applied);
    }
    assert_ne!(old.kernel_input_id, replacement.kernel_input_id);
    assert_ne!(old.device_incarnation, replacement.device_incarnation);
    assert_eq!(removed.kernel_input_id, old.kernel_input_id);
}

#[test]
fn receipt_wire_carries_no_device_name_path_or_key_payload() {
    let (source, consumed) = connected();
    drop(source);
    let wire = serde_json::to_value(consumed.observation().unwrap()).unwrap();
    let event = &wire["events"][0]["event"];
    assert_eq!(event.as_object().unwrap().len(), 8);
    assert_eq!(event["kind"], "device_added");
    for forbidden in ["name", "path", "key", "code", "value", "text"] {
        assert!(event.get(forbidden).is_none());
    }
}

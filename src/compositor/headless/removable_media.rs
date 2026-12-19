//! Production removable-service schedules against the owned private peer.
//! These tests prove service/generation integration, never USB enumeration,
//! kernel mount effects, polkit authorization or disk-image integrity.

use super::removable_services::{PendingCall, RemovableServices, BLOCK, DRIVE, MOUNT};
use super::*;
use seeddesk_core::removable_devices_protocol as wire;

fn start(automatic_mount: bool) -> (HeadlessSession, RemovableServices) {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display().application(launches::StandIn::file_explorer()),
    );
    let mut service = RemovableServices::start(&mut session);
    service.preferences(&mut session, automatic_mount);
    (session, service)
}

fn arrival(
    service: &mut RemovableServices,
    session: &mut HeadlessSession,
    mounted: bool,
) -> wire::Volume {
    let publication = service.publish_arrival(mounted);
    let consumed = service.consume(session, publication);
    let snapshot = service.snapshot(session);
    assert_eq!(consumed.service, snapshot.service);
    assert!(snapshot.revision >= consumed.revision);
    assert_eq!(snapshot.volumes.len(), 1);
    snapshot.volumes[0].clone()
}

fn reviewed_scope(
    service: &mut RemovableServices,
    session: &mut HeadlessSession,
    drive: &wire::Attachment,
) -> wire::RemovalScope {
    let snapshot = service.snapshot(session);
    let found = snapshot
        .drives
        .iter()
        .find(|found| &found.attachment == drive)
        .unwrap();
    wire::removal_scope(found, &snapshot.volumes, &snapshot.drives)
}

/// The fixture owns one notice. A stale or foreign receipt cannot authorize
/// any input, even though every notification action has the same private label.
fn open_actions(session: &mut HeadlessSession, expected: &wire::Arrival) -> Option<Vec<String>> {
    let generation = session.generation_state();
    let items = generation["notifications"]["items"].as_array()?;
    let [record] = items.as_slice() else {
        return None;
    };
    let origin = &record["origin"];
    let arrival: wire::Arrival = serde_json::from_value(origin["arrival"].clone()).ok()?;
    let key = &record["notification"]["key"];
    if origin["kind"] != "removable_arrival"
        || arrival != *expected
        || record["active"] != true
        || key["instance"].as_str() != Some(expected.drive.service.as_str())
        || key["id"].as_u64() != Some(u64::from(expected.notice))
    {
        return None;
    }
    let actions = record["notification"]["actions"]
        .as_array()?
        .iter()
        .map(|action| action["key"].as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    (actions.iter().filter(|key| key.as_str() == "open").count() == 1).then_some(actions)
}

fn control_rectangle(node: &WidgetInventoryNode) -> SceneRect {
    let [span] = node.region.spans.as_slice() else {
        panic!("a notification control must have one complete rectangular region");
    };
    assert!(span.coverage > 0);
    span.rectangle
}

fn press_open(session: &mut HeadlessSession, arrival: &wire::Arrival) {
    let mut inventory = session.inventory();
    let declared = open_actions(session, arrival)
        .expect("only the exact retained arrival can authorize this press");
    if inventory
        .all(|node| node.role == "panel" && node.label == "Notification center")
        .is_empty()
    {
        let (_, bell) = inventory.one("the notification center", |node| {
            node.role == "button" && node.label.starts_with("Notifications")
        });
        session.click(centre(bell));
        inventory = session.inventory();
    }
    assert_eq!(open_actions(session, arrival), Some(declared.clone()));
    let (center, _) = inventory.one("the notification center", |node| {
        node.role == "panel" && node.label == "Notification center"
    });
    let (_, row) = inventory.one("the exact arrival's sole notification row", |node| {
        node.role == "list_item" && node.label == "Notification"
    });
    assert!(inventory.descends_from(row, center));
    let row = control_rectangle(row);
    // User-provided notification text stays redacted. Bind the actual generic
    // buttons to this exact owned record and its declared left-to-right order.
    assert!(inventory
        .all(|node| node.role == "button" && node.label == "Open")
        .is_empty());
    let mut buttons =
        inventory.all(|node| node.role == "button" && node.label == "Notification action");
    assert_eq!(
        buttons.len(),
        declared.len(),
        "all declared actions are visible"
    );
    buttons.sort_by_key(|(_, node)| control_rectangle(node).x);
    for (_, button) in &buttons {
        assert!(inventory.descends_from(button, center));
        assert!(button.interaction.enabled && button.interaction.supports_press);
        let rectangle = control_rectangle(button);
        assert!(rectangle.width > 0 && rectangle.height > 0);
        assert!(
            rectangle.x >= row.x
                && rectangle.y >= row.y
                && rectangle.right() <= row.right()
                && rectangle.bottom() <= row.bottom(),
            "each complete action region belongs to the exact notification row"
        );
    }
    for pair in buttons.windows(2) {
        let left = control_rectangle(pair[0].1);
        let right = control_rectangle(pair[1].1);
        assert_eq!((left.y, left.height), (right.y, right.height));
        assert!(left.right() <= i64::from(right.x));
    }
    let open = declared.iter().position(|key| key == "open").unwrap();
    let point = centre(buttons[open].1);
    session.click(point);
}

fn has_answer(session: &mut HeadlessSession, arrival: &wire::Arrival) -> bool {
    // A fresh generation event folds the completed worker answer into the
    // shell. Reading the broker's earlier state alone cannot cause that fold.
    let _ = session.ui_inventory();
    session.generation_state()["notifications"]["items"]
        .as_array()
        .is_some_and(|items| {
            items.iter().any(|record| {
                let origin = &record["origin"];
                origin["kind"] == "removable_answer"
                    && serde_json::from_value::<wire::NoticeIdentity>(origin["notice"].clone())
                        .is_ok_and(|notice| notice == arrival.identity())
            })
        })
}

#[test]
fn consumed_arrival_mounts_once_does_not_open_and_replug_is_a_fresh_decision() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut service) = start(true);
    let before = session.launches().len();
    let empty = service.snapshot(&mut session);
    let not_published =
        wire::Attachment::new(&empty.service, "drives/OwnedStick/volume-fixture-volume", 2);
    assert!(
        service
            .consumed_arrival(&mut session, &not_published, before)
            .is_none(),
        "no receipt exists before an arrival reaches the consumer"
    );

    service.pause();
    let publication = service.publish_arrival(false);
    session.settle();
    let stopped_at = session.clock().elapsed();
    assert!(
        service
            .consumed_arrival(&mut session, &not_published, before)
            .is_none(),
        "publication while the service is stopped cannot prove consumption or no auto-open"
    );
    assert_eq!(
        session.clock().elapsed(),
        stopped_at,
        "the same active generation observation needs no passage of behavior time"
    );
    service.resume();
    service.consume(&mut session, publication);
    let first = service.snapshot(&mut session).volumes[0].clone();
    assert_eq!(
        first.attachment, not_published,
        "the negative control names the same eventual arrival"
    );
    let mount = service.next_method(&mut session, "Mount");
    assert_eq!(mount.identity().path, BLOCK);
    assert!(format!("{:?}", mount.body()).contains("auth.no_user_interaction"));
    // Behavioral time can pass while transport remains explicitly held.
    session.clock().advance(Duration::from_secs(120));
    assert_eq!(service.fence(&mut session).operations, 1);
    let publication = service.publish_mount(true);
    service.consume(&mut session, publication);
    service.reply(mount);
    service.idle(&mut session);
    let first_consumed = service.wait_arrival(&mut session, &first.attachment, before);
    service.assert_no_auto_open(&mut session, &first_consumed);

    let unmount = PendingCall::begin(wire::Request::Unmount {
        volume: first.attachment.clone(),
    });
    let method = service.next_method(&mut session, "Unmount");
    let publication = service.publish_mount(false);
    service.consume(&mut session, publication);
    service.reply(method);
    assert!(unmount.finish(&mut session).error.is_none());
    service.idle(&mut session);
    // A second unmounted watch update is positively consumed, with every
    // automatic dispatch finished, before asserting no second Mount.
    let publication = service.publish_mount(false);
    service.consume(&mut session, publication);
    service.idle(&mut session);
    assert_eq!(
        service
            .ledger()
            .iter()
            .map(|call| call.member.as_str())
            .collect::<Vec<_>>(),
        ["Mount", "Unmount"]
    );

    let publication = service.publish_removal();
    service.consume(&mut session, publication);
    let stale = PendingCall::begin(wire::Request::Mount {
        volume: first.attachment.clone(),
    })
    .finish(&mut session);
    assert!(stale
        .error
        .as_deref()
        .is_some_and(|message| message.contains("no longer connected")));
    let second = arrival(&mut service, &mut session, false);
    assert!(second.attachment.same_hardware(&first.attachment));
    assert_ne!(second.attachment, first.attachment);
    let mount = service.next_method(&mut session, "Mount");
    let publication = service.publish_mount(true);
    service.consume(&mut session, publication);
    service.reply(mount);
    service.idle(&mut session);
    let consumed = service.wait_arrival(&mut session, &second.attachment, before);
    service.assert_no_auto_open(&mut session, &consumed);
    assert_eq!(service.ledger().len(), 3);
    assert!(
        open_actions(&mut session, &first_consumed.arrival).is_none(),
        "the former arrival cannot authorize input on the replacement's generic actions"
    );
    // Positive control for the very same launch ledger: an explicit press
    // on the accepted arrival opens the peer's returned mount directory.
    press_open(&mut session, &consumed.arrival);
    session.wait_for("the explicit Open reaching the launch ledger", |session| {
        let _ = session.ui_inventory();
        session.launches().len() == before + 1
    });
    let launch = session.launches().last().unwrap().started().unwrap();
    assert_eq!(launch.application_id, "file-explorer");
    assert!(launch
        .parameters
        .values()
        .any(|value| value == MOUNT.as_bytes()));
    service.retire();
}

#[test]
fn a_held_unmount_cannot_power_off_a_replugged_incarnation() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut service) = start(false);
    let first = arrival(&mut service, &mut session, true);
    let request = PendingCall::begin(wire::Request::Remove {
        drive: first.drive.clone(),
        action: wire::Removal::SafelyRemove,
        scope: reviewed_scope(&mut service, &mut session, &first.drive),
    });
    let unmount = service.next_method(&mut session, "Unmount");
    let publication = service.publish_removal();
    service.consume(&mut session, publication);
    let second = arrival(&mut service, &mut session, true);
    assert_ne!(first.drive, second.drive);
    service.reply(unmount);
    let reply = request.finish(&mut session);
    let error = reply
        .error
        .expect("the old request must stop before PowerOff");
    assert!(
        error.contains("Unmounted") && error.contains("connection changed"),
        "{error}"
    );
    assert!(
        !error.contains("Nothing was changed"),
        "earlier completed work must remain explicit"
    );
    service.idle(&mut session);
    assert_eq!(service.ledger().len(), 1);

    // The new identity does authorize the complete sequence, including the
    // unmounted refresh that historically raced an automatic remount.
    let request = PendingCall::begin(wire::Request::Remove {
        drive: second.drive.clone(),
        action: wire::Removal::SafelyRemove,
        scope: reviewed_scope(&mut service, &mut session, &second.drive),
    });
    let unmount = service.next_method(&mut session, "Unmount");
    let publication = service.publish_mount(false);
    service.consume(&mut session, publication);
    service.reply(unmount);
    let power_off = service.next_method(&mut session, "PowerOff");
    assert_eq!(power_off.identity().path, DRIVE);
    let publication = service.publish_removal();
    service.consume(&mut session, publication);
    service.reply(power_off);
    let reply = request.finish(&mut session);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    assert!(reply.message.unwrap().contains("ready to remove"));
    service.idle(&mut session);
    assert_eq!(service.ledger().len(), 3);
    service.retire();
}

#[test]
fn a_late_mount_reply_never_opens_the_replacement_device() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut service) = start(false);
    let before = session.launches().len();
    let first = arrival(&mut service, &mut session, false);
    let consumed = service.wait_arrival(&mut session, &first.attachment, before);
    press_open(&mut session, &consumed.arrival);
    let mount = service.next_method(&mut session, "Mount");
    let publication = service.publish_removal();
    service.consume(&mut session, publication);
    let second = arrival(&mut service, &mut session, true);
    service.wait_arrival(&mut session, &second.attachment, before);
    session.clock().advance(Duration::from_secs(120));
    assert_eq!(service.fence(&mut session).operations, 1);
    service.reply(mount);
    service.idle(&mut session);
    session.wait_for(
        "the old Open's terminal failure consumed by the generation",
        |session| has_answer(session, &consumed.arrival),
    );
    assert_eq!(session.launches().len(), before);
    assert_eq!(service.ledger().len(), 1);
    service.retire();
}

#[test]
fn a_replaced_volume_on_the_same_reader_stops_the_old_removal() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut service) = start(false);
    let first = arrival(&mut service, &mut session, true);
    let request = PendingCall::begin(wire::Request::Remove {
        drive: first.drive.clone(),
        action: wire::Removal::SafelyRemove,
        scope: reviewed_scope(&mut service, &mut session, &first.drive),
    });
    let unmount = service.next_method(&mut session, "Unmount");
    let publication = service.publish_volume_removal();
    service.consume(&mut session, publication);
    let publication = service.publish_volume(true);
    service.consume(&mut session, publication);
    let second = service.snapshot(&mut session).volumes[0].clone();
    assert_eq!(
        first.drive, second.drive,
        "the card reader never disconnected"
    );
    assert_ne!(
        first.attachment, second.attachment,
        "the block path now names another arrival"
    );
    service.reply(unmount);
    let reply = request.finish(&mut session);
    assert!(reply
        .error
        .as_deref()
        .is_some_and(|error| error.contains("connection changed")));
    assert!(reply.message.is_none());
    service.idle(&mut session);
    assert_eq!(
        service.ledger().len(),
        1,
        "the original removal cannot power off the new card"
    );
    service.retire();
}

#[test]
fn a_reply_lost_after_mutation_is_not_replayed_on_a_restarted_udisks_peer() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut service) = start(false);
    let first = arrival(&mut service, &mut session, false);
    let request = PendingCall::begin(wire::Request::Open {
        volume: first.attachment,
    });
    let _lost = service.next_method(&mut session, "Mount");
    let publication = service.publish_mount(true);
    service.consume(&mut session, publication);
    service.replace_peer();
    let reply = request.finish(&mut session);
    let error = reply
        .error
        .as_deref()
        .expect("losing the result is an uncertain outcome");
    assert!(error.contains("confirming the result"), "{error}");
    assert!(
        !error.contains("nothing was changed"),
        "the peer published the completed mount before its reply was lost"
    );
    assert!(reply.opened.is_none());
    service.await_reconnected(&mut session);
    service.idle(&mut session);
    let snapshot = service.snapshot(&mut session);
    assert!(snapshot.management.unwrap().available());
    assert!(snapshot.volumes[0].state.mounted());
    assert_eq!(
        service.ledger().len(),
        1,
        "lost replies never authorize a retry"
    );
    service.retire();
}

#[test]
fn a_late_poweroff_reply_does_not_report_the_replacement_ready_to_remove() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut service) = start(false);
    let first = arrival(&mut service, &mut session, false);
    let request = PendingCall::begin(wire::Request::Remove {
        drive: first.drive.clone(),
        action: wire::Removal::SafelyRemove,
        scope: reviewed_scope(&mut service, &mut session, &first.drive),
    });
    let power_off = service.next_method(&mut session, "PowerOff");
    let publication = service.publish_removal();
    service.consume(&mut session, publication);
    arrival(&mut service, &mut session, false);
    service.reply(power_off);
    let reply = request.finish(&mut session);
    assert!(reply.message.is_none());
    assert!(reply
        .error
        .as_deref()
        .is_some_and(|error| error.contains("connection changed")));
    service.idle(&mut session);
    assert_eq!(service.ledger().len(), 1);
    service.retire();
}

#[test]
fn a_refused_automatic_mount_is_decided_once_until_a_person_asks_again() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut service) = start(true);
    let first = arrival(&mut service, &mut session, false);
    let mount = service.next_method(&mut session, "Mount");
    service.refuse(mount, "held open by the owned peer");
    service.idle(&mut session);
    let snapshot = service.snapshot(&mut session);
    assert!(snapshot.volumes[0].failure.is_some());
    let publication = service.publish_mount(false);
    service.consume(&mut session, publication);
    service.idle(&mut session);
    assert_eq!(service.ledger().len(), 1);
    let request = PendingCall::begin(wire::Request::Mount {
        volume: first.attachment,
    });
    let mount = service.next_method(&mut session, "Mount");
    let publication = service.publish_mount(true);
    service.consume(&mut session, publication);
    service.reply(mount);
    assert!(request.finish(&mut session).error.is_none());
    service.idle(&mut session);
    assert_eq!(service.ledger().len(), 2);
    service.retire();
}

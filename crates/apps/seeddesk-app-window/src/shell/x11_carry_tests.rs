use super::super::DropWish;
use super::*;

#[test]
fn prepared_x11_drag_has_no_legacy_payload_quota() {
    let content = seeddesk_app_ui::clipboard::PreparedContent::prepare(vec![(
        "text/uri-list",
        vec![b'x'; seeddesk_app_ui::clipboard::MAX_PICTURE_BYTES + 1],
    )])
    .unwrap();
    let mut drag = Drag::prepared(content, DndAction::Copy);
    assert!(offerable(&drag));
    drag.prepared = false;
    assert!(!offerable(&drag), "legacy validation is preserved");
    drop(drag);
    crate::owned_work::finish_retirements_for_test();
}

fn outgoing() -> Outgoing {
    Outgoing {
        origin: WindowId::from_serial(1),
        window: 11,
        drag: Drag::new(
            vec![("text/uri-list".to_owned(), b"file:///tmp/a".to_vec())],
            DndAction::Copy,
        ),
        types: vec![900],
        icon: None,
        target: Some(Target {
            window: 12,
            delivery: 12,
            version: 5,
        }),
        position: (10, 20),
        sent_position: (10, 20),
        requested: DndAction::Copy,
        sent_action: DndAction::Copy,
        time: 1,
        awaiting: true,
        accepted: DndAction::empty(),
        released: false,
        dropped: false,
        deadline: None,
    }
}

#[test]
fn releasing_before_the_last_status_never_drops_at_an_unconfirmed_position() {
    let mut outgoing = outgoing();
    outgoing.released = true;
    outgoing.position = (20, 30);
    assert_eq!(outgoing.status(DndAction::Copy), StatusNext::Position);
    outgoing.sent_position = outgoing.position;
    outgoing.awaiting = true;
    assert_eq!(outgoing.status(DndAction::Copy), StatusNext::Drop);
    assert_eq!(outgoing.accepted, DndAction::Copy);
}
#[test]
fn receivers_cannot_choose_move_for_a_copy_only_source_or_claim_a_failed_drop() {
    let mut outgoing = outgoing();
    outgoing.status(DndAction::Move);
    assert!(outgoing.accepted.is_empty());
    assert_eq!(outgoing.finished(true, DndAction::Move), DragEnd::Cancelled);
    assert_eq!(
        outgoing.finished(false, DndAction::Copy),
        DragEnd::Cancelled
    );
    outgoing.status(DndAction::Copy);
    assert_eq!(
        outgoing.finished(true, DndAction::Copy),
        DragEnd::Finished(DndAction::Copy)
    );
}
#[test]
fn completion_cannot_change_a_negotiated_copy_into_a_move() {
    let mut outgoing = outgoing();
    outgoing.drag.actions = DndAction::Copy | DndAction::Move;
    outgoing.status(DndAction::Copy);
    assert_eq!(outgoing.finished(true, DndAction::Move), DragEnd::Cancelled);
    assert_eq!(
        outgoing.finished(true, DndAction::Copy),
        DragEnd::Finished(DndAction::Copy)
    );
    outgoing.drag.actions |= DndAction::Ask;
    outgoing.status(DndAction::Ask);
    assert_eq!(
        outgoing.finished(true, DndAction::Move),
        DragEnd::Finished(DndAction::Move)
    );
}
#[test]
fn a_drop_wish_needs_an_offered_format_and_an_allowed_action() {
    let offered = vec!["text/uri-list".to_owned()];
    let wish = DropWish {
        format: "text/uri-list".to_owned(),
        actions: DndAction::Copy,
        preferred: DndAction::Copy,
    };
    assert_eq!(
        negotiated(Some(&wish), &offered, DndAction::Move),
        DndAction::Copy
    );
    assert_eq!(
        negotiated(Some(&wish), &[], DndAction::Copy),
        DndAction::empty()
    );
    assert_eq!(
        negotiated(None, &offered, DndAction::Copy),
        DndAction::empty()
    );
}

#[test]
fn drag_modifiers_change_only_permitted_actions_and_need_a_new_status() {
    assert_eq!(
        requested(DndAction::Copy | DndAction::Move, 1),
        DndAction::Move
    );
    assert_eq!(
        requested(DndAction::Copy | DndAction::Move, 4),
        DndAction::Copy
    );
    assert!(requested(DndAction::Copy, 1).is_empty());
    let mut outgoing = outgoing();
    outgoing.drag.actions = DndAction::Copy | DndAction::Move;
    outgoing.requested = DndAction::Move;
    outgoing.released = true;
    assert_eq!(outgoing.status(DndAction::Copy), StatusNext::Position);
}

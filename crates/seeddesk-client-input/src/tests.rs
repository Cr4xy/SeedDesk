use super::*;
#[test]
fn ownership_cancel_and_secondary_contacts_cannot_click() {
    let mut contacts = Contacts::default();
    assert_eq!(contacts.down(1, 3, (2., 3.), 7, 1, false).len(), 2);
    assert!(contacts.down(2, 4, (9., 8.), 8, 1, false).is_empty());
    assert_eq!(contacts.motion(3, (90., 80.), 2)[0].target, 1);
    let cancelled = contacts.cancel_target(1);
    assert!(matches!(cancelled[0].kind, PointerEventKind::Leave { .. }));
    assert!(contacts.up(3, 9, 3).is_empty());
    assert!(contacts.motion(4, (4., 4.), 4).is_empty());
    assert!(contacts.up(4, 10, 5).is_empty());
    assert_eq!(contacts.down(2, 4, (9., 8.), 11, 6, false).len(), 2);
    assert_eq!(contacts.up(4, 12, 7).len(), 2);
}
#[test]
fn rich_contact_never_emulates_a_pointer() {
    let mut contacts = Contacts::default();
    assert!(contacts.down(1, 3, (2., 3.), 7, 1, true).is_empty());
    assert!(contacts.motion(3, (4., 5.), 2).is_empty());
    assert!(contacts.up(3, 8, 3).is_empty());
}
#[test]
fn tool_tip_and_barrel_union_is_source_owned_and_cancel_never_releases() {
    let mut tools = ToolPointers::default();
    tools.proximity(1, 10, Some((3., 4.)));
    tools.proximity(2, 20, Some((30., 40.)));
    assert_eq!(tools.button(1, BTN_LEFT, true, 4, 1, false).len(), 2);
    assert!(tools.tip(1, true, Some(5), 2, false).is_empty());
    assert!(tools.button(1, BTN_LEFT, false, 6, 3, false).is_empty());
    assert!(tools.button(2, BTN_RIGHT, true, 7, 4, false).is_empty());
    assert!(tools.cancel_id(2).is_empty());
    let cancelled = tools.cancel_id(1);
    assert_eq!(cancelled.len(), 1);
    assert!(matches!(cancelled[0].kind, PointerEventKind::Leave { .. }));
    assert!(!tools.owns_pointer());
}

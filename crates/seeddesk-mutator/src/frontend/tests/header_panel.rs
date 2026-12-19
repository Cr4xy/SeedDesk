//! Narrow windows fold header controls behind a compact toggle that opens an overlay panel on
//! hover, click/tap, or keyboard, exposing toggle, panel state, and controls to screen readers.
//! Wide windows keep controls inline.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use seeddesk_client_input::Touch;

/// The tall window the Mutator stands in on a phone-shaped display.
const NARROW: (u32, u32) = (540, 560);

fn narrow_chat() -> HeadlessMutator {
    let mut window = HeadlessMutator::open();
    let chat = window.store_started_chat("0000000000000000000000000000f01d", "Fold me.");
    window.mutator.select_chat(chat);
    window.resize(NARROW.0, NARROW.1);
    window.focus();
    window
}

fn toggle(window: &HeadlessMutator) -> Area {
    window
        .mutator
        .header_toggle_area_now()
        .expect("a narrow header has a compact control")
}

fn panel(window: &HeadlessMutator) -> Area {
    window
        .mutator
        .header_panel_area_now()
        .expect("a narrow header has a panel")
}

fn conversation(window: &HeadlessMutator) -> (f64, f64) {
    let panel = panel(window);
    (
        f64::from(window.mutator.sidebar_width + 20),
        f64::from(panel.y + panel.height + 40),
    )
}

fn inventory_button<'a>(
    nodes: &'a [seeddesk_core::widget_inspection::WidgetInventoryNode],
    label: &str,
) -> Option<&'a seeddesk_core::widget_inspection::WidgetInventoryNode> {
    nodes
        .iter()
        .find(|node| node.role == "button" && node.label == label)
}

#[test]
fn a_narrow_header_gives_the_conversation_the_room_its_controls_took() {
    seeddesk_test_seal::seal_test!();
    let mut window = narrow_chat();
    let header = HeaderLayout::new(window.mutator.sidebar_width, window.mutator.width);
    let collapsed = header
        .collapsed
        .expect("the narrow header folds its controls");
    assert_eq!(
        header.bottom,
        HeaderLayout::new(window.mutator.sidebar_width, 1800).bottom,
        "the narrow header is no taller than a wide one"
    );
    assert!(
        header.information_top.is_none(),
        "the branch and path lines stand beside the compact control"
    );
    assert_eq!(collapsed.toggle.y, header_action_top());
    assert_eq!(
        collapsed.toggle.x + collapsed.toggle.width,
        i32::try_from(window.mutator.width).unwrap() - HEADER_ACTION_RIGHT
    );
    for (index, slot) in header.controls.iter().enumerate() {
        assert!(
            slot.x >= collapsed.panel.x
                && slot.y >= collapsed.panel.y
                && slot.x + slot.width <= collapsed.panel.x + collapsed.panel.width
                && slot.y + slot.height <= collapsed.panel.y + collapsed.panel.height,
            "slot {index} {slot:?} stands outside the panel {:?}",
            collapsed.panel
        );
        for other in &header.controls[index + 1..] {
            assert!(
                slot.x + slot.width <= other.x
                    || other.x + other.width <= slot.x
                    || slot.y + slot.height <= other.y
                    || other.y + other.height <= slot.y,
                "{slot:?} overlaps {other:?}"
            );
        }
    }
    assert!(collapsed.panel.y > collapsed.toggle.y + collapsed.toggle.height);

    window.draw();
    assert!(!window.mutator.header_panel_shown());
    assert_eq!(
        window
            .mutator
            .resolve_click_target(middle(collapsed.toggle)),
        Some(ClickTarget::HeaderActions)
    );
    let point_slot = window.mutator.header_point_area_now();
    assert_ne!(
        window.mutator.resolve_click_target(middle(point_slot)),
        Some(ClickTarget::PointAtWidget),
        "a closed panel's control answered a press"
    );
    assert!(
        window.mutator.point_trigger_area().is_none(),
        "the desktop holds presses for a Point at… nobody can see"
    );
}

#[test]
fn the_pointer_resting_on_the_compact_control_opens_the_panel_until_it_leaves() {
    seeddesk_test_seal::seal_test!();
    let mut window = narrow_chat();
    let toggle = toggle(&window);
    window.point_at(middle(toggle));
    assert!(window.mutator.header_panel_shown());
    let point = window.mutator.header_point_area_now();
    window.point_at(middle(point));
    assert!(window.mutator.header_panel_shown());
    assert_eq!(
        window.mutator.resolve_click_target(middle(point)),
        Some(ClickTarget::PointAtWidget)
    );
    assert_eq!(
        window.mutator.point_trigger_area(),
        Some(point),
        "the desktop holds presses on the Point at… the panel shows"
    );
    // The panel's own room keeps a press from what stands behind it.
    let panel = panel(&window);
    let gap = (f64::from(panel.x) + 3.0, f64::from(panel.y) + 3.0);
    assert_eq!(
        window.mutator.resolve_click_target(gap),
        Some(ClickTarget::HeaderActionsPanel)
    );
    window.point_at(conversation(&window));
    assert!(
        !window.mutator.header_panel_shown(),
        "the panel stayed after the pointer left it"
    );
}

#[test]
fn a_press_or_a_tap_pins_the_panel_and_a_control_in_it_acts_and_puts_it_away() {
    seeddesk_test_seal::seal_test!();
    let mut window = narrow_chat();
    let toggle = toggle(&window);

    // A click pins the panel: it stays when the pointer goes, and the next
    // click elsewhere puts it away and does what it does there.
    window.click(middle(toggle));
    assert!(window.mutator.header_panel_shown());
    window.point_at(conversation(&window));
    assert!(
        window.mutator.header_panel_shown(),
        "a pinned panel followed the pointer"
    );
    window.click(conversation(&window));
    assert!(!window.mutator.header_panel_shown());

    // A click on the compact control of a pinned panel closes it under the
    // pointer, and the pointer resting there does not open it again.
    window.click(middle(toggle));
    assert!(window.mutator.header_panel_shown());
    window.click(middle(toggle));
    assert!(!window.mutator.header_panel_shown());
    window.point_at(middle(toggle));
    assert!(!window.mutator.header_panel_shown());
    window.point_at(conversation(&window));

    let tap = |window: &mut HeadlessMutator, at: (f64, f64)| {
        window.mutator.touch_input(Touch::Down {
            id: 1,
            serial: 1,
            time: 1,
            position: at,
        });
        window.mutator.touch_input(Touch::Up {
            id: 1,
            serial: 2,
            time: 2,
        });
        window.settle();
    };
    tap(&mut window, middle(toggle));
    assert!(
        window.mutator.header_panel_shown(),
        "a tap did not open the panel"
    );
    let changes = window
        .mutator
        .ring_controls()
        .into_iter()
        .find(|control| control.target == ClickTarget::OpenChangedFiles)
        .expect("the open panel offers Changes");
    assert!(
        changes.area.y > toggle.y + toggle.height,
        "Changes stands in the panel below the compact control"
    );
    tap(&mut window, middle(changes.area));
    assert!(
        window.mutator.changed_files.is_some(),
        "Changes in the panel did not open the changed files"
    );
    assert!(
        !window.mutator.header_panel_shown(),
        "the panel outlived its control's press"
    );
}

#[test]
fn the_keyboard_opens_walks_and_closes_the_panel() {
    seeddesk_test_seal::seal_test!();
    let mut window = narrow_chat();
    window.press_key(Keysym::F6, None);
    walk_ring_to(&mut window, ClickTarget::HeaderActions);
    assert!(
        !window.mutator.header_panel_shown(),
        "standing on the compact control alone opened the panel"
    );

    window.press_key(Keysym::Return, None);
    assert!(window.mutator.header_panel_shown());
    assert_eq!(ring_target(&window), Some(ClickTarget::HeaderActions));
    window.press_key(Keysym::Tab, None);
    let first = ring_target(&window).expect("the ring stands somewhere");
    assert!(
        window.mutator.is_folding_header_control(first),
        "Tab from the open control went to {first:?}, not into its panel"
    );
    let header = window.mutator.presented_header();
    let area = window
        .mutator
        .key_ring
        .as_ref()
        .and_then(|ring| ring.control.as_ref())
        .expect("a ring control")
        .area;
    assert!(
        header
            .collapsed
            .unwrap()
            .panel
            .contains(middle(area).0, middle(area).1),
        "the ring stands outside the panel"
    );

    window.press_key(Keysym::Escape, None);
    assert!(!window.mutator.header_panel_shown());
    assert_eq!(ring_target(&window), Some(ClickTarget::HeaderActions));

    window.press_key(Keysym::Down, None);
    assert!(window.mutator.header_panel_shown());
    let inside = ring_target(&window).expect("the ring stands somewhere");
    assert!(window.mutator.is_folding_header_control(inside));

    walk_ring_to(&mut window, ClickTarget::OpenChangedFiles);
    window.press_key(Keysym::Return, None);
    assert!(window.mutator.changed_files.is_some());
    assert!(!window.mutator.header_panel_shown());
    assert_eq!(ring_target(&window), Some(ClickTarget::HeaderActions));
}

#[test]
fn readers_see_the_compact_control_its_state_and_the_controls_it_opens() {
    seeddesk_test_seal::seal_test!();
    let mut window = narrow_chat();
    window.draw();
    let closed = window.mutator.window_inventory().nodes;
    let actions = inventory_button(&closed, "Actions").expect("the compact control is listed");
    assert!(actions.interaction.interactive);
    assert_eq!(actions.interaction.expanded, Some(false));
    assert!(
        inventory_button(&closed, "Point at...").is_none(),
        "a closed panel's controls are listed"
    );

    window.click(middle(toggle(&window)));
    window.draw();
    let open = window.mutator.window_inventory().nodes;
    let actions = inventory_button(&open, "Actions").expect("the compact control is listed");
    assert_eq!(actions.interaction.expanded, Some(true));
    for label in ["Point at...", "Take Over...", "Changes"] {
        assert!(
            inventory_button(&open, label).is_some(),
            "the open panel's {label} is not listed"
        );
    }

    let named = |window: &HeadlessMutator, at: (f64, f64)| {
        window
            .mutator
            .widget_inspection_payload(at)
            .nodes
            .last()
            .map(|node| node.label.clone())
    };
    assert_eq!(
        named(&window, middle(toggle(&window))).as_deref(),
        Some("Actions")
    );
    let point = window.mutator.header_point_area_now();
    assert_eq!(
        named(&window, middle(point)).as_deref(),
        Some("Point at...")
    );

    // A waiting offer is named on the compact control, so it is never hidden
    // from a reader.
    assert_eq!(
        crate::header_toggle_name(Some("Try this version")),
        "Actions: Try this version"
    );
}

#[test]
fn a_wide_window_keeps_every_control_in_its_header() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chat = window.store_started_chat("0000000000000000000000000000f01e", "Stay wide.");
    window.mutator.select_chat(chat);
    for width in [crate::INITIAL_WIDTH, 1800] {
        window.resize(width, 720);
        window.draw();
        let header = HeaderLayout::new(window.mutator.sidebar_width, width);
        assert!(header.collapsed.is_none(), "{width}: the header folded");
        assert!(window.mutator.header_toggle_area_now().is_none());
        let nodes = window.mutator.window_inventory().nodes;
        assert!(inventory_button(&nodes, "Actions").is_none());
        assert!(inventory_button(&nodes, "Point at...").is_some());
        let point = window.mutator.header_point_area_now();
        assert_eq!(
            window.mutator.resolve_click_target(middle(point)),
            Some(ClickTarget::PointAtWidget)
        );
        window.point_at(middle(point));
        assert!(!window.mutator.header_panel_shown());
    }
}

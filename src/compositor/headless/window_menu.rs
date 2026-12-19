//! Client contributions travel over the real Wayland extension, through the
//! generation's chip, window list and menu input, and back to their own client.
//! The VM keeps composed menu pixels, changed-row scanout and installed-client close.

use super::probe::*;
use super::*;

fn inventory(session: &mut HeadlessSession) -> Inventory {
    session.inventory()
}

fn open_menu(session: &mut HeadlessSession, title: &str) {
    let ui = inventory(session);
    let chip = centre(
        ui.one("the program's grouped bar chip", |node| {
            node.role == "window_button"
        })
        .1,
    );
    session.move_pointer(chip);
    let ui = inventory(session);
    let (list, _) = ui.one("the chip's window list", |node| {
        node.role == "menu" && node.label == "Window list"
    });
    let row = centre(
        ui.one("the target window's list row", |node| {
            node.role == "list_item" && node.label == title && ui.descends_from(node, list)
        })
        .1,
    );
    session.secondary_click(row);
    inventory(session).one("the target window's menu", |node| {
        node.role == "menu" && node.label == "Window menu"
    });
}

fn entry(session: &mut HeadlessSession, label: &str) -> crate::model::Point {
    let ui = inventory(session);
    let (menu, _) = ui.one("the window menu", |node| {
        node.role == "menu" && node.label == "Window menu"
    });
    centre(
        ui.one(label, |node| {
            node.role == "menu_item" && node.label == label && ui.descends_from(node, menu)
        })
        .1,
    )
}

fn activations(probe: &Probe) -> Vec<(usize, u32)> {
    probe
        .state
        .events
        .iter()
        .filter_map(|event| match event {
            ProbeEvent::WindowMenuActivated { window, tag } => Some((*window, *tag)),
            _ => None,
        })
        .collect()
}

fn logical(node: &WidgetInventoryNode) -> Rect {
    assert_eq!(
        node.region.spans.len(),
        1,
        "a menu control is one complete rectangle"
    );
    let span = &node.region.spans[0];
    assert!(span.coverage > 0);
    let unit = crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
    for coordinate in [
        span.rectangle.x,
        span.rectangle.y,
        span.rectangle.width,
        span.rectangle.height,
    ] {
        assert_eq!(coordinate % unit, 0, "menu geometry is pixel-aligned");
    }
    Rect {
        x: span.rectangle.x / unit,
        y: span.rectangle.y / unit,
        width: span.rectangle.width / unit,
        height: span.rectangle.height / unit,
    }
}

#[test]
fn a_grouped_chip_and_its_committed_window_menu_keep_the_exact_logical_geometry() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    // Use a known app_id with a launch recipe so the Pin row is contributed.
    let app_id = crate::shell_protocol::MUTATOR_CLIENT_APP_ID;
    let mut first = session.connect_as(ProbeIdentity::new("mutator", 1));
    first.create_window_declaring(&mut session, "First menu client", app_id, (600, 400));
    let mut second = session.connect_as(ProbeIdentity::new("mutator", 2));
    let window =
        second.create_window_declaring(&mut session, "Second menu client", app_id, (500, 300));
    let menu = second.window_menu(window);
    let labels = [
        "New chat",
        "Attach safe diagnostics",
        "Attach recent SeedDesk logs…",
        "Merge manager",
        "Settings",
        "Archived chats",
    ];
    for (tag, label) in labels.iter().enumerate() {
        menu.add_entry(u32::try_from(tag + 1).unwrap(), (*label).to_owned());
    }
    menu.commit();
    session.roundtrip(&mut second);
    session.move_pointer(crate::model::Point { x: 640.0, y: 100.0 });
    let ui = inventory(&mut session);
    let chip = ui
        .one("the grouped Mutator chip", |node| {
            node.role == "window_button"
        })
        .1;
    let resting = logical(chip);
    assert_eq!(
        resting.width, 35,
        "an unhovered chip carries only its mark and padding"
    );
    let hover = centre(chip);
    let bar = logical(ui.one("the bottom bar", |node| node.role == "bar").1);
    assert_eq!(bar.y, 800 - 34);
    session.move_pointer(hover);
    let ui = inventory(&mut session);
    let opened = logical(
        ui.one("the hovered chip", |node| node.role == "window_button")
            .1,
    );
    assert_eq!(
        opened.x, resting.x,
        "hover must not move the chip's leading edge"
    );
    assert_eq!(opened.width, 168);
    let (list_index, list) = ui.one("the grouped window list", |node| {
        node.role == "menu" && node.label == "Window list"
    });
    let listed = logical(list);
    assert_eq!(listed.x, resting.x);
    assert_eq!(listed.bottom(), bar.y);
    assert_eq!(listed.height, 2 * 6 + 2 * 30);
    let rows = ui.all(|node| node.role == "list_item" && ui.descends_from(node, list_index));
    assert_eq!(rows.len(), 2);
    let target = ui
        .one("the second window's exact row", |node| {
            node.role == "list_item"
                && node.label == "Second menu client"
                && ui.descends_from(node, list_index)
        })
        .1;
    let target_rect = logical(target);
    assert_eq!(target_rect.height, 30);
    assert_eq!(target_rect.bottom(), listed.bottom() - 6);
    let pressed = centre(target);
    session.secondary_click(pressed);
    let ui = inventory(&mut session);
    let (menu_index, panel) = ui.one("the target window menu", |node| {
        node.role == "menu" && node.label == "Window menu"
    });
    let panel = logical(panel);
    assert_eq!(panel.x, pressed.x as i32 + 2);
    assert_eq!(panel.bottom(), pressed.y as i32 - 2);
    assert_eq!(panel.height, 2 * 6 + 20 * 30 + 3 * 7);
    let rows = ui.all(|node| node.role == "menu_item" && ui.descends_from(node, menu_index));
    assert_eq!(rows.len(), 20);
    let desktop_labels = [
        "Pin",
        "Minimize",
        "Maximize",
        "Fullscreen",
        "Keep above other windows",
        "Show on all desktops",
        "Send to the scratchpad",
        "Make a tab of the window before",
        "Always open this program like this",
        "Always automatically start like this",
        "Move to desktop 2",
        "Move to desktop 3",
        "Move to desktop 4",
        "Close",
    ];
    for (index, label) in labels.iter().chain(desktop_labels.iter()).enumerate() {
        let row = logical(
            ui.one(label, |node| {
                node.role == "menu_item"
                    && node.label == *label
                    && ui.descends_from(node, menu_index)
            })
            .1,
        );
        let dividers = i32::from(index >= labels.len())
            + i32::from(index >= labels.len() + 10)
            + i32::from(*label == "Close");
        assert_eq!(
            row.y,
            panel.y + 6 + i32::try_from(index).unwrap() * 30 + dividers * 7
        );
        assert_eq!(row.height, 30);
    }

    // A later UI turn and an uncommitted replacement cannot change what the
    // menu offers. Commit is the boundary, independently of observer delay.
    menu.clear();
    for (tag, label) in labels[..5]
        .iter()
        .chain(std::iter::once(&"Working chats"))
        .enumerate()
    {
        menu.add_entry(u32::try_from(tag + 1).unwrap(), (*label).to_owned());
    }
    session.roundtrip(&mut second);
    entry(&mut session, "Archived chats");
    assert!(inventory(&mut session)
        .all(|node| node.role == "menu_item" && node.label == "Working chats")
        .is_empty());
    menu.commit();
    session.roundtrip(&mut second);
    entry(&mut session, "Working chats");
    let ui = inventory(&mut session);
    assert_eq!(
        logical(
            ui.one("the replaced menu", |node| node.role == "menu"
                && node.label == "Window menu")
                .1
        ),
        panel
    );
    assert!(ui
        .all(|node| node.role == "menu_item" && node.label == "Archived chats")
        .is_empty());
    assert!(
        activations(&second).is_empty(),
        "observing a committed row must not activate it"
    );
}

#[test]
fn contributed_tags_reach_only_the_declaring_window_and_redeclarations_replace_the_menu() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut first = session.connect_as(ProbeIdentity::new("mutator", 1));
    let first_window =
        first.create_window_of(&mut session, "First menu client", "Mutator", (600, 400));
    let first_menu = first.window_menu(first_window);
    first_menu.add_entry(17, "Other client's action".to_owned());
    first_menu.commit();
    session.roundtrip(&mut first);

    let mut second = session.connect_as(ProbeIdentity::new("mutator", 2));
    let second_window =
        second.create_window_of(&mut session, "Second menu client", "Mutator", (500, 300));
    let menu = second.window_menu(second_window);
    menu.add_entry(17, "Archived chats".to_owned());
    menu.commit();
    session.roundtrip(&mut second);
    first.forget_events(&mut session);
    second.forget_events(&mut session);

    open_menu(&mut session, "Second menu client");
    let pick = entry(&mut session, "Archived chats");
    session.click(pick);
    session.roundtrip(&mut second);
    session.roundtrip(&mut first);
    assert_eq!(
        activations(&second),
        [(second_window, 17)],
        "the picked tag must reach its declaring window"
    );
    assert!(
        activations(&first).is_empty(),
        "another client offering the same tag received the pick"
    );
    assert!(
        inventory(&mut session)
            .all(|node| node.role == "menu")
            .is_empty(),
        "picking a contributed entry must close its menu"
    );

    menu.clear();
    menu.add_entry(29, "Working chats".to_owned());
    session.roundtrip(&mut second);
    open_menu(&mut session, "Second menu client");
    entry(&mut session, "Archived chats");
    assert!(inventory(&mut session)
        .all(|node| node.role == "menu_item" && node.label == "Working chats")
        .is_empty());

    // Replace while open: the actual generation must consume the new
    // declaration, remove the old row and send the current tag on a pick.
    menu.commit();
    session.roundtrip(&mut second);
    let pick = entry(&mut session, "Working chats");
    assert!(inventory(&mut session)
        .all(|node| node.role == "menu_item" && node.label == "Archived chats")
        .is_empty());
    session.click(pick);
    session.roundtrip(&mut second);
    session.roundtrip(&mut first);
    assert_eq!(
        activations(&second),
        [(second_window, 17), (second_window, 29)],
        "the redeclared entry must deliver its current tag exactly once"
    );
    assert!(activations(&first).is_empty());

    // Withdrawing the contributions leaves the desktop's own menu intact.
    menu.clear();
    menu.commit();
    session.roundtrip(&mut second);
    open_menu(&mut session, "Second menu client");
    entry(&mut session, "Close");
    let ui = inventory(&mut session);
    assert!(ui
        .all(|node| node.role == "menu_item"
            && matches!(
                node.label.as_str(),
                "Working chats" | "Archived chats" | "Other client's action"
            ))
        .is_empty());
    session.roundtrip(&mut second);
    assert_eq!(
        activations(&second),
        [(second_window, 17), (second_window, 29)]
    );
    assert!(!first.state.windows[first_window].close_requested);
    assert!(!second.state.windows[second_window].close_requested);
}

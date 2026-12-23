//! Whole-window network configuration integration.
use crate::page::PageId;
use crate::test_support::{open_page_window, page_mut};
use seeddesk_app_ui::inventory::Value as WidgetValue;
use seeddesk_app_window::shell::test::{TestWindow, CTRL, SHIFT};
use seeddesk_settings_connections::pages::network::configuration_ui::test_support::window_sheet as sheet;
use seeddesk_settings_connections::pages::network::configuration_ui::test_support::*;
use seeddesk_settings_connections::pages::network::{
    app::App,
    client, configuration as c,
    configuration_app::{Action, CloseState},
    layout,
    profile_client::{Command, Operation, SaveReceipt},
    theme, NetworkPage,
};
use smithay_client_toolkit::seat::keyboard::Keysym;

#[track_caller]
fn settings_window(network: App) -> TestWindow<crate::Settings> {
    open_page_window(
        1280,
        800,
        PageId::Network,
        Box::new(NetworkPage::for_test(network)),
        true,
    )
}

#[track_caller]
fn window_app(window: &mut TestWindow<crate::Settings>) -> &mut App {
    page_mut::<NetworkPage>(window, PageId::Network).app_mut()
}

#[track_caller]
fn tab_until_visible(window: &mut TestWindow<crate::Settings>, id: &str, repaint: bool) {
    let limit = sheet(window_app(window)).items.len();
    for _ in 0..limit {
        let laid = sheet(window_app(window));
        if !laid.visible(laid.find(id).unwrap()).is_empty() {
            break;
        }
        window.key(Keysym::Tab);
        if repaint {
            window.repaint();
        }
    }
}

#[test]
fn actual_settings_window_routes_toolbar_pointer_fields_tabs_and_escape_through_network_page() {
    use window_app as app;

    let mut h = Editor::new();
    h.app.close_configuration();
    let mut window = settings_window(h.app);
    let page = crate::shell::layout::page(&window.app_mut().shell);
    let toolbar = layout::compute(app(&mut window)).toolbar.configure;
    let at = point(toolbar.offset(page.x, page.y));
    window.click(at.0, at.1);
    assert!(app(&mut window).configuration_open());
    assert!(app(&mut window).configuration.profiles.selected.is_none());
    let row_id = format!("profile-row:{}", profile_key(&identity()));
    let laid = sheet(app(&mut window));
    let at = point(
        laid.visible(laid.find(&row_id).unwrap())
            .offset(page.x, page.y),
    );
    window.click(at.0, at.1);
    assert_eq!(
        app(&mut window).configuration.profiles.selected.as_ref(),
        Some(&identity()),
        "the first real window click selects before loading"
    );
    // This page has no service worker. Even its definite load failure must
    // retain the chosen row and publish the actual selection to observers.
    assert!(matches!(
        app(&mut window)
            .configuration
            .profiles
            .operation(&identity(), Operation::Load),
        seeddesk_settings_connections::pages::network::profile_state::Progress::Failed(
            c::Failure::Unavailable
        )
    ));
    let current = inventory_for(app(&mut window));
    let row = current
        .nodes
        .iter()
        .find(|node| {
            node.control_id
                == published_control_id(app(&mut window).configuration_ui.as_ref(), &row_id)
        })
        .unwrap();
    assert_eq!(row.interaction.selected, Some(true));
    window.repaint();

    app(&mut window).configuration_action(Action::Reload {
        profile: identity(),
        discard: true,
    });
    let commands = app(&mut window).asked();
    let [client::Command::Profile(command)] = commands.as_slice() else {
        panic!("reload did not dispatch exactly one profile command");
    };
    assert!(matches!(command, Command::Load { .. }));
    // Load an already configured address: changing the first character must
    // exercise the clean-to-dirty layout transition, not an earlier button edit.
    let mut loaded = snapshot();
    let mut draft = c::Draft::from_snapshot(&loaded);
    for edit in [
        c::Edit::Method(c::Family::V4, c::Method::Manual),
        c::Edit::AddAddress(c::Family::V4),
        c::Edit::Address(c::Family::V4, 0, "192.0.2.2/24".into()),
        c::Edit::Method(c::Family::V6, c::Method::Disabled),
    ] {
        draft.edit(edit).unwrap();
    }
    loaded.settings = draft.patched(&loaded).unwrap();
    app(&mut window).configuration_event(c::Event::Loaded {
        token: command.token(),
        result: Ok(loaded),
    });
    assert_eq!(
        app(&mut window).configuration.close_state(),
        CloseState::Clean
    );
    let address = profile("field.ipv4.address.0");
    // Follow the actual observer's Tab-until-visible path, then click the
    // visible part. Tab may have revealed only the preceding control.
    tab_until_visible(&mut window, &address, false);
    // The body's edge may still cut through it there; the keys reaching it show it whole.
    for _ in 0..sheet(app(&mut window)).items.len() {
        let panel = app(&mut window).configuration_ui.as_ref().unwrap();
        if panel.focused.as_deref() == Some(address.as_str()) {
            break;
        }
        window.key(Keysym::Tab);
    }
    let laid = sheet(app(&mut window));
    let area = laid.visible(laid.find(&address).unwrap());
    assert_eq!(
        area,
        laid.find(&address).unwrap().area,
        "Tab reveals the initial address completely"
    );
    assert!(area.bottom() >= laid.body.bottom() - theme::line_height());
    let at = point(area.offset(page.x, page.y));
    window.click(at.0, at.1).chord(CTRL, Keysym::a);
    assert_eq!(
        app(&mut window)
            .configuration_ui
            .as_ref()
            .unwrap()
            .field(&address)
            .unwrap()
            .selection(),
        (0, "192.0.2.2/24".len())
    );
    window.repaint();
    let mut accepted = String::new();
    for character in "192.0.2.10/24".chars() {
        accepted.push(character);
        window.type_text(&character.to_string());
        window.repaint();
        let app = app(&mut window);
        let panel = app.configuration_ui.as_ref().unwrap();
        let field = &panel.field(&address).unwrap();
        assert_eq!(panel.focused.as_deref(), Some(address.as_str()));
        assert_eq!(field.text(), accepted);
        assert_eq!(field.caret(), accepted.len());
        assert_eq!(field.selection(), (accepted.len(), accepted.len()));
        assert_eq!(
            app.configuration
                .profiles
                .editor()
                .unwrap()
                .draft
                .ipv4
                .addresses[0]
                .cidr,
            accepted
        );
        let laid = sheet(app);
        assert!(
            laid.find(&profile("dirty")).is_some(),
            "the first edit inserts the dirty marker above the editor"
        );
        let item = laid.find(&address).unwrap();
        assert_eq!(
            laid.visible(item),
            item.area,
            "typing moved the focused address out of the painted body"
        );
        let current = inventory_for(app);
        assert!(current.nodes_complete);
        let node = current
            .nodes
            .iter()
            .find(|node| {
                node.control_id == published_control_id(app.configuration_ui.as_ref(), &address)
            })
            .expect("the focused address must remain in the current visible inventory");
        assert_eq!(node.interaction.focused, Some(true));
        let Some(WidgetValue::Text {
            text,
            complete,
            selection,
        }) = &node.value
        else {
            panic!("address has no text facet")
        };
        assert_eq!(text, &accepted);
        assert!(*complete);
        assert_eq!(
            selection.map(|selection| (selection.anchor, selection.cursor)),
            Some((accepted.len(), accepted.len()))
        );
    }
    // A refresh must leave a person's deliberate scroll alone, even while a
    // field retains focus and a selection. Typing again may reveal it.
    window.chord(SHIFT, Keysym::Left);
    let selected = app(&mut window)
        .configuration_ui
        .as_ref()
        .unwrap()
        .field(&address)
        .unwrap()
        .display_selection();
    assert_eq!(
        selected,
        (accepted.len() - 1, accepted.len(), accepted.len() - 1)
    );
    window.move_to(at.0, at.1).wheel(20, false);
    let scrolled = sheet(app(&mut window)).offset;
    assert!(sheet(app(&mut window))
        .visible(sheet(app(&mut window)).find(&address).unwrap())
        .is_empty());
    app(&mut window).configuration_event(c::Event::Inventory(Ok(inventory())));
    window.repaint();
    assert_eq!(sheet(app(&mut window)).offset, scrolled);
    assert_eq!(
        app(&mut window)
            .configuration_ui
            .as_ref()
            .unwrap()
            .field(&address)
            .unwrap()
            .display_selection(),
        selected
    );
    window.type_text("8");
    window.repaint();
    let edited = app(&mut window);
    let field = &edited
        .configuration_ui
        .as_ref()
        .unwrap()
        .field(&address)
        .unwrap();
    assert_eq!(field.text(), "192.0.2.10/28");
    let end = "192.0.2.10/28".len();
    assert_eq!(field.selection(), (end, end));
    let laid = sheet(edited);
    let item = laid.find(&address).unwrap();
    assert_eq!(
        laid.visible(item),
        item.area,
        "typing resumes in sight after deliberate scrolling"
    );
    assert!(inventory_for(edited)
        .nodes
        .iter()
        .any(|node| node.control_id
            == published_control_id(edited.configuration_ui.as_ref(), &address)));

    // Reproduce the real guest's next action: Add route publishes both the
    // destination and its caption. Validate the actual visible payload, not
    // just the shorter interactive field ID.
    for id in [
        profile("ipv4.add-route"),
        profile("field.ipv4.route.0.destination"),
    ] {
        tab_until_visible(&mut window, &id, false);
        let laid = sheet(app(&mut window));
        let area = laid.visible(laid.find(&id).unwrap());
        assert!(!area.is_empty(), "route control is reachable");
        let at = point(area.offset(page.x, page.y));
        window.click(at.0, at.1);
        window.repaint();
        inventory_for(app(&mut window));
    }
    assert_eq!(
        app(&mut window)
            .configuration
            .profiles
            .editor()
            .unwrap()
            .draft
            .ipv4
            .routes
            .len(),
        1
    );

    let id = profile("field.name");
    tab_until_visible(&mut window, &id, false);
    let laid = sheet(app(&mut window));
    let area = laid.visible(laid.find(&id).unwrap()).offset(page.x, page.y);
    let at = point(area);
    window
        .click(at.0, at.1)
        .chord(CTRL, Keysym::a)
        .type_text("Window typed name");
    assert_eq!(
        app(&mut window)
            .configuration
            .profiles
            .editor()
            .unwrap()
            .draft
            .name,
        "Window typed name"
    );
    assert_eq!(
        app(&mut window)
            .configuration_ui
            .as_ref()
            .unwrap()
            .field(&id)
            .unwrap()
            .text(),
        "Window typed name"
    );
    window.key(Keysym::Tab).chord(SHIFT, Keysym::ISO_Left_Tab);
    assert_eq!(
        app(&mut window)
            .configuration_ui
            .as_ref()
            .unwrap()
            .focused
            .as_deref(),
        Some(id.as_str())
    );
    window.key(Keysym::Escape);
    assert!(!app(&mut window).configuration_open());
    window.repaint();
}

#[test]
fn actual_settings_window_tabs_from_conflicted_address_to_reload_with_visible_focus() {
    use window_app as app;

    let mut h = Editor::loaded();
    for edit in [
        c::Edit::Method(c::Family::V4, c::Method::Manual),
        c::Edit::AddAddress(c::Family::V4),
        c::Edit::Address(c::Family::V4, 0, "192.0.2.22/24".into()),
        c::Edit::Method(c::Family::V6, c::Method::Disabled),
    ] {
        h.edit(edit);
    }
    h.click(&profile("save"));
    let command = h.commands().remove(0);
    let Command::Save {
        snapshot, draft, ..
    } = &command
    else {
        panic!("expected Save")
    };
    let saved = c::Snapshot {
        settings: draft.patched(snapshot).unwrap(),
        version: snapshot.version + 1,
        ..snapshot.as_ref().clone()
    };
    h.app.configuration_event(c::Event::Saved {
        token: command.token(),
        result: Ok(SaveReceipt {
            identity: identity(),
            snapshot: Some(saved.clone()),
        }),
    });
    let mut current = inventory();
    current.profiles[0].version = Some(saved.version);
    h.app
        .configuration_event(c::Event::Inventory(Ok(current.clone())));
    assert_eq!(h.app.configuration.close_state(), CloseState::Clean);
    assert!(matches!(
        h.app
            .configuration
            .profiles
            .operation(&identity(), Operation::Save),
        seeddesk_settings_connections::pages::network::profile_state::Progress::Succeeded
    ));
    let mut window = settings_window(h.app);
    let (width, height) = crate::shell::layout::minimum_window();
    window.resize(width as i32, height as i32);
    let page = crate::shell::layout::page(&window.app_mut().shell);
    let address = profile("field.ipv4.address.0");
    let reload = profile("reload-discard");
    tab_until_visible(&mut window, &address, true);
    let laid = sheet(app(&mut window));
    let at = point(
        laid.visible(laid.find(&address).unwrap())
            .offset(page.x, page.y),
    );
    window.click(at.0, at.1);
    window.repaint();
    assert!(sheet(app(&mut window)).footer_text.contains("Saved"));
    window.chord(CTRL, Keysym::a).type_text("192.0.2.55/24");
    window.repaint();
    assert_eq!(
        app(&mut window)
            .configuration_ui
            .as_ref()
            .unwrap()
            .focused
            .as_deref(),
        Some(address.as_str())
    );
    assert_eq!(
        app(&mut window)
            .configuration
            .profiles
            .editor()
            .unwrap()
            .draft
            .ipv4
            .addresses[0]
            .cidr,
        "192.0.2.55/24"
    );

    // GetSecrets can advance NM's VersionId without changing the saved address.
    // Supply that completed inventory, allowing the installed page's normal
    // configuration_sync during receipt and paint to clear the disabled focus.
    current.profiles[0].version = Some(saved.version + 1);
    window.with(|settings, _| {
        settings
            .shell
            .page_mut::<seeddesk_settings_connections::pages::network::NetworkPage>(
                crate::page::PageId::Network,
            )
            .unwrap()
            .app_mut()
            .configuration_event(c::Event::Inventory(Ok(current.clone())));
    });
    window.repaint();
    assert!(
        app(&mut window)
            .configuration
            .profiles
            .editor()
            .unwrap()
            .conflict
    );
    assert!(app(&mut window)
        .configuration_ui
        .as_ref()
        .unwrap()
        .focused
        .is_none());
    let laid = sheet(app(&mut window));
    assert!(!laid.find(&address).unwrap().enabled());
    assert_eq!(
        app(&mut window)
            .configuration_ui
            .as_ref()
            .unwrap()
            .field(&address)
            .unwrap()
            .text(),
        "192.0.2.55/24"
    );
    assert!(
        laid.visible(laid.find(&reload).unwrap()).is_empty(),
        "exercise scrolling to Reload"
    );

    let mut previous = None;
    let mut reached = false;
    let mut sequence = Vec::new();
    for _ in 0..=laid.items.len() {
        window.key(Keysym::Tab);
        let frame = window.repaint();
        let payload = crate::shell::inspect::inventory(&mut window.app_mut().shell, 1024).unwrap();
        assert_eq!(payload["nodes_complete"], true);
        let nodes = payload["nodes"].as_array().unwrap();
        assert_eq!(payload["nodes_total"].as_u64(), Some(nodes.len() as u64));
        validate_inventory(&payload);
        let focused: Vec<_> = nodes
            .iter()
            .filter(|node| node["interaction"]["focused"] == true)
            .collect();
        assert_eq!(
            focused.len(),
            1,
            "one visible focus after each Tab; sequence {sequence:?}"
        );
        let focused = focused[0];
        let id = focused["control_id"]
            .as_str()
            .expect("published focus has an identity");
        let interaction: seeddesk_app_ui::inventory::Interaction =
            serde_json::from_value(focused["interaction"].clone()).unwrap();
        assert!(interaction.enabled && interaction.interactive && interaction.supports_press);
        assert_ne!(
            Some(id),
            previous.as_deref(),
            "each real Tab changes the visible focused ID"
        );
        previous = Some(id.to_owned());
        sequence.push(id.to_owned());
        let laid = sheet(app(&mut window));
        let raw = app(&mut window)
            .configuration_ui
            .as_ref()
            .unwrap()
            .focused
            .as_ref()
            .unwrap()
            .clone();
        let item = laid.find(&raw).unwrap();
        let visible = laid.visible(item);
        assert!(!visible.is_empty());
        assert_eq!(
            Some(id.to_owned()),
            published_control_id(app(&mut window).configuration_ui.as_ref(), &raw)
        );
        let area = visible.offset(page.x, page.y);
        let region: seeddesk_app_ui::inventory::Region =
            serde_json::from_value(focused["region"].clone()).unwrap();
        assert!(region.is_rect(area.x, area.y, area.width, area.height));
        assert!(
            frame.colours(area).len() > 1,
            "focused region is actually painted"
        );
        if raw == reload {
            assert_eq!(visible, item.area, "Reload is fully in the painted body");
            assert!(frame.holds(area, seeddesk_app_widgets::theme::field_edge_focused()));
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab did not reach Reload: {sequence:?}");
    eprintln!("conflict-to-Reload focus sequence: {sequence:?}");
    let laid = sheet(app(&mut window));
    let at = point(
        laid.visible(laid.find(&reload).unwrap())
            .offset(page.x, page.y),
    );
    window.move_to(at.0, at.1).press(272);
    // The real pointer admission captures the exact raw identity and discard
    // action. No service worker is installed, so release must report its Load
    // failure; it must not reconnect or mutate the retained draft.
    assert!(pressed_reload(app(&mut window), &identity()));
    window.release(272);
    assert!(matches!(
        app(&mut window)
            .configuration
            .profiles
            .operation(&identity(), Operation::Load),
        seeddesk_settings_connections::pages::network::profile_state::Progress::Failed(
            c::Failure::Unavailable
        )
    ));
    window.repaint();
}

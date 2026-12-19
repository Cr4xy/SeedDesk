//! Vendored input regressions through the real broker and a Wayland client.
use super::probe::*;
use super::*;

#[test]
fn touch_cancel_after_a_sent_frame_clears_contacts_without_another_frame() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut client = session.connect();
    let window = client.create_window(&mut session, "Touch target", (600, 400), None);
    let position = middle(session.client_rectangle(session.window_id("Touch target")));
    let (time, _) = session.input_time();
    for slot in [1, 2] {
        session.inject_frame(vec![
            InputMessage::TouchDown {
                slot: Some(slot).into(),
                position,
                time,
                press_sequence: session.runtime.wayland.physical_activity.number_press(),
            },
            InputMessage::TouchFrame,
        ]);
    }
    session.roundtrip(&mut client);
    assert_eq!(
        client
            .state
            .events
            .iter()
            .filter(|e| matches!(e, ProbeEvent::TouchDown { window: w, .. } if *w == window))
            .count(),
        2
    );
    client.forget_events(&mut session);
    session.inject_frame(vec![InputMessage::TouchCancel]);
    session.roundtrip(&mut client);
    assert_eq!(
        client
            .state
            .events
            .iter()
            .filter(|e| matches!(e, ProbeEvent::TouchCancel))
            .count(),
        1
    );
    assert!(!client
        .state
        .events
        .iter()
        .any(|e| matches!(e, ProbeEvent::TouchFrame)));
    client.forget_events(&mut session);
    session.inject_frame(vec![
        InputMessage::TouchMotion {
            slot: Some(1).into(),
            position,
            time,
        },
        InputMessage::TouchUp {
            slot: Some(2).into(),
            time,
        },
        InputMessage::TouchFrame,
    ]);
    session.roundtrip(&mut client);
    assert!(!client.state.events.iter().any(|e| matches!(
        e,
        ProbeEvent::TouchMotion { .. } | ProbeEvent::TouchUp { .. } | ProbeEvent::TouchFrame
    )));
    session.inject_frame(vec![
        InputMessage::TouchDown {
            slot: Some(1).into(),
            position,
            time,
            press_sequence: session.runtime.wayland.physical_activity.number_press(),
        },
        InputMessage::TouchFrame,
    ]);
    session.roundtrip(&mut client);
    assert!(client
        .state
        .events
        .iter()
        .any(|e| matches!(e, ProbeEvent::TouchDown { id: 1, .. })));
    client.forget_events(&mut session);
    session.inject_frame(vec![
        InputMessage::TouchUp {
            slot: Some(1).into(),
            time,
        },
        InputMessage::TouchCancel,
    ]);
    session.roundtrip(&mut client);
    assert_eq!(
        client
            .state
            .events
            .iter()
            .filter(|e| matches!(e, ProbeEvent::TouchCancel))
            .count(),
        1
    );
    assert!(!client
        .state
        .events
        .iter()
        .any(|e| matches!(e, ProbeEvent::TouchFrame)));
}

#[test]
fn xdg_output_for_a_retired_virtual_output_is_inert_and_the_broker_keeps_serving() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1024, 768),
    ]);
    let mut client = session.connect();
    client.create_window(&mut session, "Surviving client", (400, 300), None);
    let retained = client.independent_output_binding("Virtual-2");
    session.roundtrip(&mut client);
    let index = *session
        .runtime
        .virtual_outputs
        .iter()
        .find(|(_, output)| output.output.name() == "Virtual-2")
        .unwrap()
        .0;
    let retired = session.runtime.virtual_outputs.remove(&index).unwrap();
    let weak = retired.output.downgrade();
    if let Some(global) = retired.global.clone() {
        session
            .runtime
            .wayland
            .display_handle
            .remove_global::<WaylandState>(global);
    }
    drop(retired);
    session.runtime.rebuild_output_layout().unwrap();
    assert!(weak.upgrade().is_none());
    let xdg = client.xdg_output_for(&retained);
    session.roundtrip(&mut client);
    assert!(session.broker_running());
    xdg.destroy();
    session.roundtrip(&mut client);
    client.create_window(&mut session, "Later request", (300, 200), None);
    let _ = session.window_id("Later request");
}

#[test]
fn non_utf8_x11_atom_logging_keeps_serving_later_window_manager_requests() {
    seeddesk_test_seal::seal_test!();
    use super::{launches::StandIn, x_probe::InputModel};
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .capture_logs()
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, mut terminal, display) = session.open_terminal();
    let mut program = session.x_connect(display);
    let window = program.create_window(&mut session, "Atom probe", (480, 320), InputModel::Passive);
    program.send_non_utf8_client_message(&mut session, window);
    program.request_fullscreen(&mut session, window);
    session.x_wait(
        &mut program,
        "fullscreen after the arbitrary atom message",
        |session, program| program.state(session, window).fullscreen,
    );
    assert_eq!(
        session.client_rectangle(session.window_id("Atom probe")),
        session.layout()[0]
    );
    assert!(session.broker_running());
    session.roundtrip(&mut terminal);
    let defined = program.intern_message_atom(&mut session);
    for (atom, fullscreen) in [(0, false), (defined, true)] {
        let baseline = session.logged("x11_unhandled_client_message").len();
        program.send_raw_client_message(&mut session, window, atom);
        program.set_fullscreen(&mut session, window, fullscreen);
        session.x_wait(
            &mut program,
            "the later fullscreen transition",
            |session, program| {
                program.state(session, window).fullscreen == fullscreen
                    && session.logged("x11_unhandled_client_message")[baseline..]
                        .iter()
                        .any(|record| record["atom"] == atom && record["level"] == "DEBUG")
            },
        );
        assert!(session.broker_running());
        session.roundtrip(&mut terminal);
    }
}

fn publish_selection(session: &HeadlessSession, mime: &str) {
    set_data_device_selection(
        &session.runtime.wayland.display_handle,
        &session.runtime.wayland.seat,
        vec![mime.to_owned()],
        ClipboardSelection::Composed(Arc::new(BTreeMap::from([(
            mime.to_owned(),
            Arc::new(ClipboardPayload::from(b"retained clipboard".to_vec())),
        )]))),
    );
}

#[test]
fn clearing_keyboard_focus_stops_clipboard_offers() {
    seeddesk_test_seal::seal_test!();
    check_focus_clear_clipboard_offers(false);
}

#[test]
fn protecting_the_session_stops_clipboard_offers() {
    seeddesk_test_seal::seal_test!();
    check_focus_clear_clipboard_offers(true);
}

fn check_focus_clear_clipboard_offers(protect: bool) {
    use smithay::reexports::wayland_server::Resource;
    let mut session =
        HeadlessSession::start_with(HeadlessStart::default_display().power_services());
    let (mut old, _) = session.open_window("Old focus", (500, 400));
    session.click_window_titled("Old focus");
    session.roundtrip(&mut old);
    assert!(session.runtime.wayland.keyboard.is_focused());
    publish_selection(&session, "application/x-before-clear");
    session.roundtrip(&mut old);
    assert!(old.state.data.selection.is_some());
    old.state.data.selection = None;
    if protect {
        session.power_services.as_ref().unwrap().lock_login();
        session.wait_for("session protection", |session| {
            session.runtime.wayland.desktop_appearance.lock_screen
        });
    } else {
        session.runtime.wayland.synchronize_window_focus(None);
    }
    assert!(!session.runtime.wayland.keyboard.is_focused());
    assert!(session.runtime.wayland.clipboard_focus.is_none());
    publish_selection(&session, "application/x-after-clear");
    session.roundtrip(&mut old);
    assert!(
        old.state.data.selection.is_none(),
        "old client received an offer without keyboard focus"
    );
    if protect {
        session.power_services.as_ref().unwrap().unlock_login();
        session.wait_for("session unlock", |session| {
            !session.runtime.wayland.desktop_appearance.lock_screen
        });
    }
    let mut next = session.connect();
    next.create_window(&mut session, "Next focus", (500, 400), None);
    let next_window = session.window_id("Next focus");
    let surface = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == next_window)
        .unwrap()
        .shell
        .surface()
        .unwrap();
    let next_client = surface.client().unwrap().id();
    // Clear canonical focus too, or the broker's next loop turn may restore its recorded focus.
    session.runtime.wayland.synchronize_window_focus(None);
    session.roundtrip(&mut next);
    next.state.data.selection = None;
    session
        .runtime
        .wayland
        .synchronize_window_focus(Some(next_window));
    assert_eq!(session.runtime.wayland.focused_window, Some(next_window));
    assert_eq!(
        session.runtime.wayland.clipboard_focus.as_ref(),
        Some(&next_client)
    );
    session.roundtrip(&mut next);
    assert_eq!(session.runtime.wayland.focused_window, Some(next_window));
    assert_eq!(
        session.runtime.wayland.clipboard_focus.as_ref(),
        Some(&next_client)
    );
    assert_eq!(
        next.state.data.selection.as_ref().unwrap().1,
        ["application/x-after-clear"]
    );
    publish_selection(&session, "application/x-next-focus");
    session.roundtrip(&mut next);
    assert_eq!(
        next.state.data.selection.as_ref().unwrap().1,
        ["application/x-next-focus"]
    );
}

#[test]
fn disconnect_without_data_device_release_drops_its_user_data_and_preserves_other_clients() {
    seeddesk_test_seal::seal_test!();
    use smithay::reexports::wayland_server::Resource;
    let mut session = HeadlessSession::start_default();
    let mut departing = session.connect();
    departing.create_window(&mut session, "Departing", (500, 400), None);
    let surface = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == session.window_id("Departing"))
        .unwrap()
        .shell
        .surface()
        .unwrap();
    let client = surface.client().unwrap();
    let device = client.object_from_protocol_id::<smithay::reexports::wayland_server::protocol::wl_data_device::WlDataDevice>(
        &session.runtime.wayland.display_handle, departing.data_device_id()).unwrap();
    let data = Arc::downgrade(device.object_data().unwrap());
    drop(device);
    drop(surface);
    drop(client);
    assert!(data.upgrade().is_some());
    let mut survivor = session.connect();
    survivor.create_window(&mut session, "Survivor", (500, 400), None);
    departing.disconnect(&mut session);
    session.wait_for("disconnected data device destruction", |_| {
        data.upgrade().is_none()
    });
    session.click_window_titled("Survivor");
    publish_selection(&session, "application/x-survivor");
    session.roundtrip(&mut survivor);
    assert_eq!(
        survivor.state.data.selection.as_ref().unwrap().1,
        ["application/x-survivor"]
    );
}

#[test]
fn excessive_subsurface_nesting_refuses_only_its_client_and_explains_why() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    let mut healthy = session.connect();
    healthy.create_window(&mut session, "Healthy client", (400, 300), None);
    let mut nested = session.connect_as(ProbeIdentity::new("editor", 1));
    let window = nested.create_window(&mut session, "Nested client", (400, 300), None);
    let mut parent = nested.window_surface(window);
    let mut roles = Vec::new();
    for _ in 0..256 {
        let child = nested.create_surface();
        roles.push(nested.subsurface(&child, &parent));
        parent = child;
    }
    session.roundtrip(&mut nested);
    let before = session.logged("subsurface_nesting_limit_exceeded").len();
    let child = nested.create_surface();
    roles.push(nested.subsurface(&child, &parent));
    let error = session.protocol_refusal(&mut nested);
    assert_eq!(error.object_interface, "wl_subcompositor");
    assert_eq!(error.code, 0);
    let journal = session.logged("subsurface_nesting_limit_exceeded");
    assert_eq!(journal.len(), before + 1);
    assert_eq!(journal.last().unwrap()["application"], "editor");
    session.roundtrip(&mut healthy);
    healthy.create_window(&mut session, "Later healthy request", (300, 200), None);
    let _ = session.window_id("Later healthy request");
    let inventory = session.ui_inventory();
    assert!(
        inventory
            .sources
            .iter()
            .flat_map(|source| &source.nodes)
            .any(|node| node.role == "panel" && node.label == "Notification popup"),
        "the refusal notice is visible"
    );
    let generation = session.generation_state();
    let notifications = &generation["notifications"];
    let records = notifications["items"]
        .as_array()
        .expect("the notification history is exported");
    assert_eq!(records.len(), 1);
    let notification = &records[0]["notification"];
    assert_eq!(notification["summary"], "Application was closed");
    assert_eq!(
        notification["body"],
        "editor was closed because it nested its surfaces deeper than SeedDesk supports."
    );
    assert_eq!(
        notifications["popups"],
        serde_json::json!([notification["key"]]),
        "the visible popup belongs to the named refusal notice"
    );
    assert!(session.broker_running());
}

#[test]
fn a_popup_parent_cycle_refuses_only_its_client_before_any_commit() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut healthy = session.connect();
    let window = healthy.create_window(&mut session, "Healthy popup parent", (400, 300), None);
    let popup = healthy.create_popup(
        &mut session,
        window,
        Rect {
            x: 5,
            y: 5,
            width: 10,
            height: 10,
        },
        (80, 40),
    );
    healthy.create_popup_on(
        &mut session,
        ProbeSurface::Popup(popup),
        Rect {
            x: 2,
            y: 2,
            width: 3,
            height: 3,
        },
        (40, 20),
        None,
    );
    // Null and roleless non-self parents retain their existing construction
    // behavior. None of these raw constructors sends a commit or buffer.
    let (_root_surface, root) = healthy.raw_xdg_surface();
    let (_null_surface, null) = healthy.raw_xdg_surface();
    let _null_popup = healthy.raw_popup(&null, None);
    let (_child_surface, child) = healthy.raw_xdg_surface();
    let _child_popup = healthy.raw_popup(&child, Some(&root));
    session.roundtrip(&mut healthy);

    for longer in [false, true] {
        let mut malformed = session.connect();
        let (_surface, xdg) = malformed.raw_xdg_surface();
        let (_parent_surface, parent) = malformed.raw_xdg_surface();
        let _parent_popup = longer.then(|| malformed.raw_popup(&parent, Some(&xdg)));
        session.roundtrip(&mut malformed);
        let _popup = malformed.raw_popup(&xdg, Some(if longer { &parent } else { &xdg }));
        let error = session.protocol_refusal(&mut malformed);
        assert_eq!(error.object_interface, "xdg_wm_base");
        assert_eq!(error.code, 3);
        session.roundtrip(&mut healthy);
        assert!(session.broker_running());
    }
    healthy.create_window(
        &mut session,
        "Healthy request after popup refusal",
        (300, 200),
        None,
    );
    let _ = session.window_id("Healthy request after popup refusal");
}

fn start_x_session() -> (HeadlessSession, Probe, u32, super::x_probe::XProbe) {
    use super::launches::StandIn;
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .capture_logs()
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, terminal, display) = session.open_terminal();
    let program = session.x_connect(display);
    (session, terminal, display, program)
}

fn sync_xwm_via_fullscreen(
    session: &mut HeadlessSession,
    program: &mut super::x_probe::XProbe,
    window: u32,
    fullscreen: bool,
) {
    program.set_fullscreen(session, window, fullscreen);
    session.x_wait(
        program,
        "later window manager request to take effect",
        |session, program| program.state(session, window).fullscreen == fullscreen,
    );
}

fn window_surface_id(
    session: &HeadlessSession,
    title: &str,
) -> Option<smithay::reexports::wayland_server::backend::ObjectId> {
    use smithay::reexports::wayland_server::Resource;
    session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.shell.title() == title)
        .and_then(|record| record.shell.surface())
        .map(|surface| surface.id())
}

#[test]
fn forged_x11_pairing_messages_leave_unpaired_surfaces_empty_and_windows_intact() {
    seeddesk_test_seal::seal_test!();
    use super::x_probe::InputModel;
    let (mut session, mut terminal, display, mut program) = start_x_session();
    let a = program.create_window(&mut session, "Pairing A", (400, 300), InputModel::Passive);
    let b = program.create_window(&mut session, "Pairing B", (400, 300), InputModel::Passive);
    let surface_a = window_surface_id(&session, "Pairing A").expect("window A has a surface");
    let surface_b = window_surface_id(&session, "Pairing B").expect("window B has a surface");

    let atoms = program.intern_all(&mut session, &["WL_SURFACE_SERIAL", "WL_SURFACE_ID"]);
    let [wl_surface_serial, wl_surface_id] = atoms[..] else {
        unreachable!("two atoms interned");
    };
    for serial in 10_000u32..10_100 {
        program.send_client_message_data(&mut session, b, wl_surface_serial, [serial, 0, 0, 0, 0]);
    }
    program.send_client_message_data(&mut session, b, wl_surface_id, [999, 0, 0, 0, 0]);
    sync_xwm_via_fullscreen(&mut session, &mut program, a, true);

    assert_eq!(
        super::x11_clipboard::xwm_on(&session, display).unpaired_surface_count(),
        0,
        "client-sent pairing messages left entries in unpaired_surfaces"
    );
    assert_eq!(window_surface_id(&session, "Pairing A"), Some(surface_a));
    assert_eq!(window_surface_id(&session, "Pairing B"), Some(surface_b));

    let _c = program.create_window(&mut session, "Pairing C", (360, 240), InputModel::Passive);
    assert!(window_surface_id(&session, "Pairing C").is_some());
    session.roundtrip(&mut terminal);
    assert!(session.broker_running());
}

#[test]
fn forged_x11_map_notify_does_not_grow_net_client_list() {
    seeddesk_test_seal::seal_test!();
    use super::x_probe::InputModel;
    use smithay::reexports::x11rb::protocol::xproto::{MapNotifyEvent, MAP_NOTIFY_EVENT};
    let (mut session, mut terminal, _display, mut program) = start_x_session();
    let a = program.create_window(&mut session, "List A", (400, 300), InputModel::Passive);
    let frame = program.window_frame(&mut session, a);
    let root = program.root();
    let list_before = program.net_client_list(&mut session);
    assert!(list_before.contains(&a));

    let forged: [u8; 32] = MapNotifyEvent {
        response_type: MAP_NOTIFY_EVENT,
        sequence: 0,
        event: root,
        window: frame,
        override_redirect: false,
    }
    .into();
    for _ in 0..10 {
        program.send_raw_event_to_root(&mut session, forged);
    }
    sync_xwm_via_fullscreen(&mut session, &mut program, a, true);

    assert_eq!(
        program.net_client_list(&mut session),
        list_before,
        "client-sent MapNotify changed _NET_CLIENT_LIST"
    );
    session.roundtrip(&mut terminal);
    assert!(session.broker_running());
}

#[test]
fn forged_x11_create_notify_manages_no_window_and_logs_nothing() {
    seeddesk_test_seal::seal_test!();
    use super::x_probe::InputModel;
    use smithay::reexports::x11rb::protocol::xproto::{CreateNotifyEvent, CREATE_NOTIFY_EVENT};
    let (mut session, mut terminal, _display, mut program) = start_x_session();
    let a = program.create_window(&mut session, "Create A", (400, 300), InputModel::Passive);
    let child = program.create_unmapped_child(&mut session, a);
    let bogus_window: u32 = 0x00ff_fffe;
    let root = program.root();
    session.settle();
    let windows_before = session.runtime.wayland.windows.len();
    let log_lines_before = session.captured_logs().lines().count();

    for window in [child, bogus_window] {
        let forged: [u8; 32] = CreateNotifyEvent {
            response_type: CREATE_NOTIFY_EVENT,
            sequence: 0,
            parent: root,
            window,
            x: 0,
            y: 0,
            width: 100,
            height: 100,
            border_width: 0,
            override_redirect: false,
        }
        .into();
        program.send_raw_event_to_root(&mut session, forged);
    }
    sync_xwm_via_fullscreen(&mut session, &mut program, a, true);

    assert_eq!(
        session.runtime.wayland.windows.len(),
        windows_before,
        "client-sent CreateNotify created a broker window record"
    );
    let logs = session.captured_logs();
    let child_s = child.to_string();
    let bogus_s = bogus_window.to_string();
    for line in logs.lines().skip(log_lines_before) {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let target = record["target"].as_str().unwrap_or("");
        if !target.contains("xwm") {
            continue;
        }
        let level = record["level"].as_str().unwrap_or("");
        assert!(
            level != "WARN" && level != "ERROR",
            "forged CreateNotify caused an xwm warning/error: {line}"
        );
        assert!(
            !line.contains("CreateNotify") && !line.contains(&child_s) && !line.contains(&bogus_s),
            "forged CreateNotify produced an xwm log line: {line}"
        );
    }
    session.roundtrip(&mut terminal);
    assert!(session.broker_running());
}

#[test]
fn icccm_client_sent_unmap_notify_and_configure_request_still_work() {
    seeddesk_test_seal::seal_test!();
    use super::x_probe::{InputModel, XEvent};
    use smithay::reexports::x11rb::{
        protocol::xproto::{
            ConfigWindow, ConfigureRequestEvent, StackMode, UnmapNotifyEvent,
            CONFIGURE_REQUEST_EVENT, UNMAP_NOTIFY_EVENT,
        },
        NONE,
    };
    let (mut session, mut terminal, _display, mut program) = start_x_session();
    let a = program.create_window(&mut session, "Conv A", (400, 300), InputModel::Passive);
    let b = program.create_window(&mut session, "Conv B", (400, 300), InputModel::Passive);
    let root = program.root();

    // ICCCM 4.1.4: a client-sent UnmapNotify to the root withdraws window B
    // even without unmapping it.
    let withdraw: [u8; 32] = UnmapNotifyEvent {
        response_type: UNMAP_NOTIFY_EVENT,
        sequence: 0,
        event: root,
        window: b,
        from_configure: false,
    }
    .into();
    program.send_raw_event_to_root(&mut session, withdraw);
    session.wait_for(
        "ICCCM withdrawal to remove window B from the desktop",
        |s| {
            !s.runtime
                .wayland
                .windows
                .iter()
                .any(|record| record.shell.title() == "Conv B")
        },
    );

    // ICCCM 4.1.5: a client-sent ConfigureRequest to the root gets a
    // synthetic ConfigureNotify answer from the window manager.
    let mark = program.mark();
    let configure: [u8; 32] = ConfigureRequestEvent {
        response_type: CONFIGURE_REQUEST_EVENT,
        stack_mode: StackMode::ABOVE,
        sequence: 0,
        parent: root,
        window: a,
        sibling: NONE,
        x: 0,
        y: 0,
        width: 420,
        height: 310,
        border_width: 0,
        value_mask: ConfigWindow::WIDTH | ConfigWindow::HEIGHT,
    }
    .into();
    program.send_raw_event_to_root(&mut session, configure);
    session.x_wait(
        &mut program,
        "a ConfigureNotify answer to a client-sent ConfigureRequest",
        |_, program| {
            program
                .since(mark)
                .iter()
                .any(|event| matches!(event, XEvent::Configured { window, .. } if *window == a))
        },
    );
    session.roundtrip(&mut terminal);
    assert!(session.broker_running());
}

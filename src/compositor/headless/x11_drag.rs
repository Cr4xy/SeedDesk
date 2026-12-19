//! Controlled X producers speak XDND to the persistent bridge; recipients use
//! real Wayland offers and selection pipes. No toolkit or VM timing assertion.
use super::{launches::StandIn, probe::*, x_probe::*, *};
use ::wayland_client::protocol::wl_data_device_manager::DndAction;

#[test]
fn x11_source_file_drag_reaches_a_wayland_launch_and_reports_finished() {
    seeddesk_test_seal::seal_test!();
    transfer("text/uri-list", b"file:///tmp/one%20file\r\n", 0, false);
}

#[test]
fn x11_source_text_drag_streams_incrementally_to_a_wayland_launch() {
    seeddesk_test_seal::seal_test!();
    transfer(
        "text/plain;charset=utf-8",
        &b"selected text\n".repeat(12000),
        1024,
        false,
    );
}

#[test]
fn x11_source_cancel_keeps_the_real_release_and_never_drops() {
    seeddesk_test_seal::seal_test!();
    transfer(
        "text/plain;charset=utf-8",
        b"cancel this selection",
        0,
        true,
    );
}

fn transfer(mime: &str, payload: &[u8], chunk: usize, cancel: bool) {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::single("Virtual-1", 1600, 1000)
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, _terminal, display) = session.open_terminal();
    let mut source = session.x_connect(display);
    source.incr_chunk = chunk;
    let owner = source.create_window(
        &mut session,
        "X drag source",
        (1200, 200),
        InputModel::Passive,
    );
    let mut target = session.connect_as(ProbeIdentity::new("mutator", 2));
    target.create_window(&mut session, "Native drag target", (300, 800), None);
    // The pointer rests where it presses, so the X server must hold the
    // window where the desktop placed it first (see await_placed_on_server).
    let source_id = session.window_id("X drag source");
    let target_id = session.window_id("Native drag target");
    source.await_placed_on_server(&mut session, owner, source_id);
    let sr = session.client_rectangle(source_id);
    let tr = session.client_rectangle(target_id);
    let outside = |a: Rect, b: Rect| {
        [
            (a.x + 8, a.y + 8),
            (a.x + a.width - 8, a.y + 8),
            (a.x + 8, a.y + a.height - 8),
            (a.x + a.width - 8, a.y + a.height - 8),
        ]
        .into_iter()
        .find(|(x, y)| *x < b.x || *x >= b.x + b.width || *y < b.y || *y >= b.y + b.height)
        .map(|(x, y)| point(f64::from(x), f64::from(y)))
        .expect("each peer has an uncovered part")
    };
    session.move_pointer(outside(sr, tr));
    session.button(true);
    session.x_wait(&mut source, "the X producer receives its physical press", |_, source|
        source.events.iter().any(|event| matches!(event, XEvent::ButtonPress { window, button:1, .. } if *window == owner)));
    let drag = source.begin_drag(&mut session, owner, mime, payload);
    session.wait_for(
        "the X source's real Enter/Position starts the broker drag",
        |session| session.runtime.wayland.active_drag.is_some(),
    );
    session.move_pointer(outside(tr, sr));
    session.roundtrip(&mut target);
    let (offer, mimes) = target
        .state
        .data
        .drag_offer
        .clone()
        .expect("the Wayland recipient got an offer");
    assert_eq!(mimes, [mime]);
    offer.accept(0, Some(mime.to_owned()));
    offer.set_actions(DndAction::Copy, DndAction::Copy);
    session.roundtrip(&mut target);
    session.x_wait(&mut source, "the source receives accepted action", |_, source|
        source.events.iter().any(|event| matches!(event, XEvent::DragMessage { type_, data } if *type_ == drag.status && data[0] == drag.proxy && data[1] & 1 != 0)));
    let releases = source
        .events
        .iter()
        .filter(|e| matches!(e, XEvent::ButtonRelease { .. }))
        .count();
    if cancel {
        assert!(session.runtime.cancel_active_drag());
        session.roundtrip(&mut target);
        assert!(target.state.data.drag_entered.is_none());
        assert!(!target.state.data.dropped);
        source.sync(&mut session);
        assert_eq!(
            source
                .events
                .iter()
                .filter(|e| matches!(e, XEvent::ButtonRelease { .. }))
                .count(),
            releases,
            "cancellation invented a physical release"
        );
    }
    session.button(false);
    session.x_wait(&mut source, "the actual release still reaches the X source", |_, source|
        source.events.iter().filter(|e| matches!(e, XEvent::ButtonRelease { window, button:1, .. } if *window == owner)).count() > releases);
    session.roundtrip(&mut target);
    if cancel {
        assert!(!target.state.data.dropped);
        assert_eq!(
            session.runtime.wayland.focused_window,
            Some(source_id),
            "cancelling an X11 source drag keeps focus on the source window"
        );
    } else {
        assert!(target.state.data.dropped);
        assert_eq!(
            session.runtime.wayland.focused_window,
            Some(target_id),
            "dropping an X11 source drag onto a Wayland window focuses it"
        );
        source.drop_drag(&mut session, &drag);
        let (mut reader, writer) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        offer.receive(mime.to_owned(), writer.as_fd());
        drop(writer);
        session.roundtrip(&mut target);
        let mut received = Vec::new();
        session.wait_for(
            "the actual X selection reaches the Wayland receive pipe",
            |session| {
                source.sync(session);
                let mut bytes = [0; 4096];
                loop {
                    match reader.read(&mut bytes) {
                        Ok(0) => return true,
                        Ok(count) => received.extend_from_slice(&bytes[..count]),
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return false,
                        Err(error) => panic!("read the drop: {error}"),
                    }
                }
            },
        );
        assert_eq!(received, payload);
        assert_eq!(source.incr_requests > 0, chunk > 0);
        offer.finish();
        session.roundtrip(&mut target);
        session.x_wait(&mut source, "the original X source receives exact success", |_, source|
            source.events.iter().any(|event| matches!(event, XEvent::DragMessage { type_, data } if *type_ == drag.finished && data[0] == drag.proxy && data[1] == 1)));
    }
    offer.destroy();
    source.clear_drag(&mut session, &drag);
    let bridge = session.runtime.wayland.xwayland[0]
        .drag_bridge
        .as_ref()
        .unwrap()
        .client
        .clone();
    target.state.data.dropped = false;
    session.move_pointer(outside(sr, tr));
    session.button(true);
    let next = source.begin_drag(&mut session, owner, mime, b"next drag");
    session.wait_for("the same bridge starts another exact drag", |session| {
        session.runtime.wayland.active_drag.is_some()
    });
    session.move_pointer(outside(tr, sr));
    session.roundtrip(&mut target);
    assert!(session.runtime.cancel_active_drag());
    session.button(false);
    session.roundtrip(&mut target);
    source.clear_drag(&mut session, &next);
    assert!(!target.state.data.dropped);
    assert_eq!(
        session.runtime.wayland.xwayland[0]
            .drag_bridge
            .as_ref()
            .unwrap()
            .client,
        bridge,
        "a second gesture replaced the persistent bridge"
    );
    assert_eq!(
        session.runtime.wayland.xwayland.len(),
        1,
        "a gesture created a second X server"
    );
    session.wait_for("the source drag and its icon retire", |session| {
        session.runtime.wayland.active_drag.is_none()
    });
}

#[test]
fn an_x11_file_drag_crosses_two_existing_private_launch_servers() {
    seeddesk_test_seal::seal_test!();
    cross_launch_drop(false);
}

#[test]
fn destroying_the_x11_destination_after_drop_retires_its_exact_offer() {
    seeddesk_test_seal::seal_test!();
    cross_launch_drop(true);
}

fn cross_launch_drop(destroy_destination: bool) {
    use smithay::reexports::x11rb::{
        connection::Connection as _,
        protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, PropMode},
        wrapper::ConnectionExt as _,
        CURRENT_TIME,
    };
    const MIME: &str = "text/uri-list";
    const PAYLOAD: &[u8] = b"file:///tmp/cross-launch.txt\r\n";
    let mut session = HeadlessSession::start_with(
        HeadlessStart::single("Virtual-1", 1600, 1000)
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_, _first_terminal, first) = session.open_terminal();
    let (_, _second_terminal, second) = session.open_terminal();
    assert_ne!(first, second);
    let mut source = session.x_connect(first);
    let sw = source.create_window(
        &mut session,
        "Cross source",
        (1200, 200),
        InputModel::Passive,
    );
    let mut target = session.x_connect(second);
    let tw = target.create_window(
        &mut session,
        "Cross target",
        (300, 800),
        InputModel::Passive,
    );
    let atoms = session.x_call(
        &mut target,
        "the controlled X destination's atoms",
        |connection| {
            [
                "XdndAware",
                "XdndEnter",
                "XdndPosition",
                "XdndStatus",
                "XdndDrop",
                "XdndFinished",
                "XdndActionCopy",
                "XdndSelection",
                MIME,
                "SEEDDESK_HEADLESS_DRAG_READ",
            ]
            .iter()
            .map(|name| {
                Ok(connection
                    .intern_atom(false, name.as_bytes())?
                    .reply()?
                    .atom)
            })
            .collect::<anyhow::Result<Vec<_>>>()
        },
    );
    let aware = atoms[0];
    session.x_call(
        &mut target,
        "the X destination advertises XDND",
        move |connection| {
            connection
                .change_property32(PropMode::REPLACE, tw, aware, AtomEnum::ATOM, &[5])?
                .check()?;
            connection.flush()?;
            Ok(())
        },
    );
    // Each launch's X server holds its window where the desktop placed it
    // before the pointer rests there (see await_placed_on_server).
    let (source_id, target_id) = (
        session.window_id("Cross source"),
        session.window_id("Cross target"),
    );
    source.await_placed_on_server(&mut session, sw, source_id);
    target.await_placed_on_server(&mut session, tw, target_id);
    let sr = session.client_rectangle(source_id);
    let tr = session.client_rectangle(target_id);
    session.move_pointer(point(f64::from(sr.x + sr.width - 8), f64::from(sr.y + 8)));
    session.button(true);
    session.x_wait(&mut source, "the cross-launch source receives its real press", |_, source|
        source.events.iter().any(|event| matches!(event, XEvent::ButtonPress { window, button:1, .. } if *window == sw)));
    let drag = source.begin_drag(&mut session, sw, MIME, PAYLOAD);
    session.wait_for("the X source enters the broker's drag", |s| {
        s.runtime.wayland.active_drag.is_some()
    });
    session.move_pointer(point(f64::from(tr.x + 8), f64::from(tr.y + tr.height - 8)));
    session.x_wait(
        &mut target,
        "the other private launch receives an XDND position",
        |_, target| {
            target.events.iter().any(
                |event| matches!(event, XEvent::DragMessage { type_, .. } if *type_ == atoms[2]),
            )
        },
    );
    let endpoint = target
        .events
        .iter()
        .find_map(|event| match event {
            XEvent::DragMessage { type_, data } if *type_ == atoms[1] => Some(data[0]),
            _ => None,
        })
        .expect("the destination received Enter before Position");
    let status = atoms[3];
    let copy = atoms[6];
    session.x_call(
        &mut target,
        "the X destination accepts the real source",
        move |connection| {
            connection.send_event(
                false,
                endpoint,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(32, endpoint, status, [tw, 1, 0, 0, copy]),
            )?;
            connection.flush()?;
            Ok(())
        },
    );
    session.x_wait(&mut source, "acceptance crosses back to the originating server", |_, source|
        source.events.iter().any(|event| matches!(event, XEvent::DragMessage { type_, data } if *type_ == drag.status && data[1] & 1 != 0)));
    session.button(false);
    source.drop_drag(&mut session, &drag);
    session.x_wait(
        &mut target,
        "the X destination receives physical Drop",
        |_, target| {
            target.events.iter().any(
                |event| matches!(event, XEvent::DragMessage { type_, .. } if *type_ == atoms[4]),
            )
        },
    );
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(target_id),
        "dropping across X servers focuses the receiving X11 window"
    );
    if destroy_destination {
        session.x_call(
            &mut target,
            "destroy the exact dropped-on X window",
            move |connection| {
                connection.destroy_window(tw)?.check()?;
                connection.flush()?;
                Ok(())
            },
        );
        session.x_wait(&mut source, "target destruction retires the retained offer without a success", |_, source|
            source.events.iter().any(|event| matches!(event, XEvent::DragMessage { type_, data } if *type_ == drag.finished && data[0] == drag.proxy && data[1] == 0)));
        assert!(!source.events.iter().any(|event| matches!(event, XEvent::DragMessage { type_, data } if *type_ == drag.finished && data[1] == 1)));
        source.clear_drag(&mut session, &drag);
        assert_eq!(
            session.runtime.wayland.xwayland.len(),
            2,
            "the destination launch survives its one destroyed window"
        );
        return;
    }
    let (selection, mime, property) = (atoms[7], atoms[8], atoms[9]);
    session.x_call(
        &mut target,
        "the real X destination requests the file list",
        move |connection| {
            connection.convert_selection(tw, selection, mime, property, CURRENT_TIME)?;
            connection.flush()?;
            Ok(())
        },
    );
    session.x_wait(&mut target, "both translators carry the source selection", |session, target| {
        source.sync(session);
        target.events.iter().any(|event| matches!(event, XEvent::SelectionNotify { requestor, target, property:Some(p) } if *requestor == tw && *target == mime && *p == property))
    });
    let bytes = session.x_call(
        &mut target,
        "the X recipient reads its exact payload",
        move |connection| {
            Ok(connection
                .get_property(true, tw, property, AtomEnum::ANY, 0, 1024)?
                .reply()?
                .value)
        },
    );
    assert_eq!(bytes, PAYLOAD);
    let finished = atoms[5];
    session.x_call(
        &mut target,
        "the X recipient reports completion",
        move |connection| {
            connection.send_event(
                false,
                endpoint,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(32, endpoint, finished, [tw, 1, copy, 0, 0]),
            )?;
            connection.flush()?;
            Ok(())
        },
    );
    session.x_wait(&mut source, "the original source receives cross-launch completion", |_, source|
        source.events.iter().any(|event| matches!(event, XEvent::DragMessage { type_, data } if *type_ == drag.finished && data[0] == drag.proxy && data[1] == 1)));
    source.clear_drag(&mut session, &drag);
    assert_eq!(session.runtime.wayland.xwayland.len(), 2);
}

#[test]
fn a_wayland_file_drop_onto_an_x11_window_focuses_and_raises_it() {
    use smithay::reexports::x11rb::{
        connection::Connection as _,
        protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, PropMode},
        wrapper::ConnectionExt as _,
    };
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::single("Virtual-1", 1600, 1000)
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, _terminal, display) = session.open_terminal();
    let mut browser = session.x_connect(display);
    let bw = browser.create_window(
        &mut session,
        "X browser target",
        (300, 800),
        InputModel::Passive,
    );
    let browser_id = session.window_id("X browser target");
    let atoms = session.x_call(&mut browser, "the X browser's XDND atoms", |connection| {
        [
            "XdndAware",
            "XdndEnter",
            "XdndPosition",
            "XdndStatus",
            "XdndDrop",
            "XdndActionCopy",
        ]
        .iter()
        .map(|name| {
            Ok(connection
                .intern_atom(false, name.as_bytes())?
                .reply()?
                .atom)
        })
        .collect::<anyhow::Result<Vec<_>>>()
    });
    let aware = atoms[0];
    session.x_call(
        &mut browser,
        "the X browser advertises XDND",
        move |connection| {
            connection
                .change_property32(PropMode::REPLACE, bw, aware, AtomEnum::ATOM, &[5])?
                .check()?;
            connection.flush()?;
            Ok(())
        },
    );
    let mut files = session.connect_as(ProbeIdentity::new("file-explorer", 2));
    let files_window = files.create_window(&mut session, "Files", (1200, 200), None);
    let files_id = session.window_id("Files");
    browser.await_placed_on_server(&mut session, bw, browser_id);
    session.wait_for(
        "the X server's persistent drag bridge attaches its surface",
        |session| {
            session.runtime.wayland.xwayland[0]
                .drag_bridge
                .as_ref()
                .and_then(|bridge| bridge.surface.as_ref())
                .is_some()
        },
    );
    let fr = session.client_rectangle(files_id);
    let br = session.client_rectangle(browser_id);
    let outside = |a: Rect, b: Rect| {
        [
            (a.x + 12, a.y + 12),
            (a.x + a.width - 12, a.y + 12),
            (a.x + 12, a.y + a.height - 12),
            (a.x + a.width - 12, a.y + a.height - 12),
        ]
        .into_iter()
        .find(|(x, y)| *x < b.x || *x >= b.x + b.width || *y < b.y || *y >= b.y + b.height)
        .map(|(x, y)| point(f64::from(x), f64::from(y)))
        .expect("each window has an uncovered corner")
    };

    // Refused drop onto the X11 browser leaves focus on Files.
    session.move_pointer(outside(fr, br));
    session.button(true);
    session.roundtrip(&mut files);
    assert_eq!(session.runtime.wayland.focused_window, Some(files_id));
    let press = files
        .last_press()
        .expect("the press reached the file manager");
    files.start_drag(
        &mut session,
        files_window,
        press,
        b"file:///tmp/x11-refused.txt\n",
    );
    session.move_pointer(outside(br, fr));
    session.x_wait(
        &mut browser,
        "the X browser receives XDND position for the refused drag",
        |_, browser| {
            browser.events.iter().any(
                |event| matches!(event, XEvent::DragMessage { type_, .. } if *type_ == atoms[2]),
            )
        },
    );
    session.button(false);
    session.roundtrip(&mut files);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(files_id),
        "a refused drop onto an X11 window never steals focus"
    );

    // Accepted drop onto the X11 browser focuses and raises it.
    browser.events.clear();
    files.state.data.source_action = None;
    session.move_pointer(outside(fr, br));
    session.button(true);
    session.roundtrip(&mut files);
    assert_eq!(session.runtime.wayland.focused_window, Some(files_id));
    let press = files
        .last_press()
        .expect("the second press reached the file manager");
    files.start_drag(
        &mut session,
        files_window,
        press,
        b"file:///tmp/x11-accepted.txt\n",
    );
    session.move_pointer(outside(br, fr));
    session.x_wait(
        &mut browser,
        "the X browser receives XDND enter and position",
        |_, browser| {
            browser.events.iter().any(
                |event| matches!(event, XEvent::DragMessage { type_, .. } if *type_ == atoms[2]),
            )
        },
    );
    let endpoint = browser
        .events
        .iter()
        .find_map(|event| match event {
            XEvent::DragMessage { type_, data } if *type_ == atoms[1] => Some(data[0]),
            _ => None,
        })
        .expect("the X browser received XdndEnter before XdndPosition");
    let status = atoms[3];
    let copy = atoms[5];
    session.x_call(
        &mut browser,
        "the X browser accepts the file drag",
        move |connection| {
            connection.send_event(
                false,
                endpoint,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(32, endpoint, status, [bw, 1, 0, 0, copy]),
            )?;
            connection.flush()?;
            Ok(())
        },
    );
    session.wait_for(
        "the Wayland file source observes the X11 acceptance",
        |session| {
            session.roundtrip(&mut files);
            files.state.data.source_action == Some(DndAction::Copy.bits())
        },
    );
    session.button(false);
    session.x_wait(
        &mut browser,
        "the X browser receives XdndDrop",
        |_, browser| {
            browser.events.iter().any(
                |event| matches!(event, XEvent::DragMessage { type_, .. } if *type_ == atoms[4]),
            )
        },
    );
    session.roundtrip(&mut files);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(browser_id),
        "dropping a file onto an X11 window focuses it"
    );
    assert_eq!(
        session.runtime.wayland.windows.last().map(|w| w.id),
        Some(browser_id),
        "dropping a file onto an X11 window raises it"
    );
}

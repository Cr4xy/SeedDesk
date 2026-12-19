//! What the desktop does between programs, end to end on a headless session:
//! the broker's data devices, xdg-activation, toplevel lifetimes and shell
//! inlays, the real generation's focus policy, title bars and bar, and real
//! Wayland clients driven by the person's presses and keys.
//!
//! These are the compositor's halves of what the Mutator VM layer's
//! `conversation` and `lifecycle` cases asserted with a live Mutator — a file
//! dragged in from another program, a picture pasted from another program's
//! copy, a program the Mutator opened taking the keyboard and handing it back
//! when it closes or dies, and the Mutator's tray icon. The Mutator's own
//! halves run against its headless window (`crates/seeddesk-mutator`,
//! `frontend::tests::hosted`), whose desk plays the compositor exactly as
//! these tests show the broker does.

use super::probe::*;
use super::*;

const DESKTOP: (u16, u16) = (1600, 1000);

fn start() -> HeadlessSession {
    HeadlessSession::start_single("Virtual-1", DESKTOP.0, DESKTOP.1)
}

fn contains(rectangle: Rect, point: crate::model::Point) -> bool {
    point.x >= f64::from(rectangle.x)
        && point.y >= f64::from(rectangle.y)
        && point.x < f64::from(rectangle.x) + f64::from(rectangle.width)
        && point.y < f64::from(rectangle.y) + f64::from(rectangle.height)
}

fn uncovered(below: Rect, above: Rect) -> crate::model::Point {
    let inset = 24.0;
    let (left, top) = (f64::from(below.x) + inset, f64::from(below.y) + inset);
    let right = f64::from(below.x) + f64::from(below.width) - inset;
    let bottom = f64::from(below.y) + f64::from(below.height) - inset;
    [(left, top), (right, top), (left, bottom), (right, bottom)]
        .into_iter()
        .map(|(x, y)| crate::model::Point { x, y })
        .find(|point| !contains(above, *point))
        .expect("the front window covers the one behind it entirely")
}

fn keyboard_windows(probe: &Probe) -> Vec<usize> {
    probe
        .state
        .events
        .iter()
        .filter_map(|event| match event {
            ProbeEvent::KeyboardEnter { window } => Some(*window),
            _ => None,
        })
        .collect()
}

fn has_keyboard(probe: &Probe, window: usize) -> bool {
    probe.has_keyboard(window)
}

#[test]
fn a_person_drags_a_file_from_one_program_into_another() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut files = session.connect_as(ProbeIdentity::new("file-explorer", 1));
    // A wide, short file manager across a tall, narrow chat: each keeps
    // somewhere the other never covers, whichever is in front.
    let files_window = files.create_window(&mut session, "Files", (1200, 200), None);
    let (mut chat, chat_window) =
        session.open_window_as(ProbeIdentity::new("mutator", 2), "Chat", (300, 800));
    session.raise("Chat");
    let chat_rectangle = session.client_rectangle(session.window_id("Chat"));
    let files_rectangle = session.client_rectangle(session.window_id("Files"));

    session.move_pointer(uncovered(files_rectangle, chat_rectangle));
    session.button(true);
    session.roundtrip(&mut files);
    let press = files
        .last_press()
        .expect("the press reached the file manager");
    let payload = b"file:///tmp/seeddesk-dnd%20payload.txt\n";
    files.start_drag(&mut session, files_window, press, payload);

    session.move_pointer(uncovered(chat_rectangle, files_rectangle));
    session.roundtrip(&mut chat);
    assert_eq!(
        chat.state.data.drag_entered,
        Some(chat_window),
        "the drag never entered the chat"
    );
    let offered = chat
        .state
        .data
        .drag_offer
        .as_ref()
        .map(|(_, mime_types)| mime_types.clone());
    assert_eq!(offered, Some(vec!["text/uri-list".to_owned()]));
    assert!(
        !chat.state.data.dropped,
        "the drag dropped before the button was released"
    );
    chat.accept_drag(&mut session, 0);
    session.roundtrip(&mut files);
    assert_eq!(
        files.state.data.source_action,
        Some(wl_data_device_manager_copy()),
        "the source was not told the target chose a copy"
    );

    session.button(false);
    session.roundtrip(&mut chat);
    assert!(
        chat.state.data.dropped,
        "the release dropped nothing on the chat"
    );
    let received = chat.receive_drop(&mut session, &mut files);
    assert_eq!(received, payload);
    session.roundtrip(&mut files);
    assert_eq!(files.state.data.source_requests, ["text/uri-list"]);
    assert!(
        files.state.data.source_dropped,
        "the source never heard its drop was performed"
    );
    assert!(
        files.state.data.source_finished,
        "the source never heard the drop finished"
    );
    assert!(!files.state.data.source_cancelled);
}

fn wl_data_device_manager_copy() -> u32 {
    ::wayland_client::protocol::wl_data_device_manager::DndAction::Copy.bits()
}

#[test]
fn a_copy_is_held_by_the_desktop_and_offered_to_whichever_program_gets_the_keyboard() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut snip, snip_window) =
        session.open_window_as(ProbeIdentity::new("screen-snip", 1), "Snip", (500, 400));
    let (mut chat, chat_window) =
        session.open_window_as(ProbeIdentity::new("mutator", 2), "Chat", (500, 400));

    let press = session.focus_window(&mut snip, "Snip");
    assert!(has_keyboard(&snip, snip_window));
    let picture = b"\x89PNG\r\n\x1a\nnot really a picture";
    snip.set_selection(&mut session, press, "image/png", picture);
    session.wait_for_clipboard_backup(
        &mut snip,
        "the desktop to retain the copy without canceling its owner",
    );
    assert!(!snip.state.data.source_cancelled);
    assert_eq!(
        snip.state.data.source_requests,
        ["image/png"],
        "the desktop did not read the copy exactly once"
    );
    session.roundtrip(&mut chat);
    assert!(
        chat.state.data.selection.is_none(),
        "a program without the keyboard was offered the copy"
    );

    session.raise_and_click(&mut chat, "Chat");
    assert!(has_keyboard(&chat, chat_window));
    let offered = chat
        .state
        .data
        .selection
        .as_ref()
        .map(|(_, mime_types)| mime_types.clone())
        .expect("the program given the keyboard was offered the copy");
    assert_eq!(offered.first().map(String::as_str), Some("image/png"));
    assert_eq!(chat.read_selection(&mut session, &mut snip), picture);

    snip.disconnect(&mut session);
    let (mut later, later_window) =
        session.open_window_as(ProbeIdentity::new("paint", 3), "Paint", (500, 400));
    session.raise_and_click(&mut later, "Paint");
    assert!(has_keyboard(&later, later_window));
    assert_eq!(
        later.read_selection(&mut session, &mut chat),
        picture,
        "the copy did not outlive the program that made it"
    );
}

/// The first selection offer must also reach a client that creates its data
/// device after receiving the keyboard. No later focus change rescues a
/// missing offer, and the source has already disconnected.
#[test]
fn a_focused_client_gets_the_retained_copy_when_it_creates_its_data_device_late() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut source, _) = session.open_window_as(
        ProbeIdentity::new("screen-snip", 1),
        "Clipboard source",
        (500, 400),
    );
    session.click_window_titled("Clipboard source");
    session.roundtrip(&mut source);
    let serial = source
        .last_press()
        .expect("the source received the copying press");
    let payload = b"retained before the recipient exists";
    source.set_selection(&mut session, serial, "text/plain;charset=utf-8", payload);
    session.wait_for_clipboard_backup(&mut source, "the original copy to be retained");
    assert!(!source.state.data.source_cancelled);
    assert_eq!(
        source.state.data.source_requests,
        ["text/plain;charset=utf-8"]
    );
    source.disconnect(&mut session);

    let mut recipient = session.connect_with_deferred_data_device(ProbeIdentity::new("paint", 2));
    let window = recipient.create_window(&mut session, "Late clipboard", (500, 400), None);
    session.raise_and_click(&mut recipient, "Late clipboard");
    assert!(has_keyboard(&recipient, window));
    assert!(recipient.state.data.selection.is_none());
    recipient.create_data_device(&mut session);
    assert!(has_keyboard(&recipient, window));
    assert!(
        recipient.state.data.selection.is_some(),
        "creating the data device missed the held selection"
    );
    // The second peer pumps no selection source: it never owned these bytes.
    let mut unrelated = session.connect();
    assert_eq!(
        recipient.read_selection(&mut session, &mut unrelated),
        payload
    );
    assert_eq!(session.clock().elapsed(), Duration::ZERO);
}

/// Guards the VM lab SSH clipboard-reader timeout case: an unlaunched window gets neither focus nor
/// selection while a maximized app holds the keyboard (only attention), and receives the copy once
/// Alt+Tab focuses it.
#[test]
fn a_program_nobody_launched_is_offered_the_copy_once_alt_tab_hands_it_the_keyboard() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut calculator, calculator_window) = session.open_window_as(
        ProbeIdentity::new("calculator", 1),
        "Calculator",
        (700, 500),
    );
    calculator.maximize(&mut session, calculator_window);
    calculator.draw(&mut session, calculator_window);
    session.click_window_titled("Calculator");
    session.roundtrip(&mut calculator);
    assert!(has_keyboard(&calculator, calculator_window));
    let press = calculator
        .last_press()
        .expect("the press reached the calculator");
    let answer = b"3.49856169933";
    calculator.set_selection(&mut session, press, "text/plain;charset=utf-8", answer);
    session.wait_for_clipboard_backup(
        &mut calculator,
        "the desktop to retain the calculator's copy",
    );
    assert!(!calculator.state.data.source_cancelled);

    let mut reader = session.connect();
    let reader_window = reader.create_window(
        &mut session,
        "SeedDesk VM clipboard exchange",
        (160, 80),
        None,
    );
    session.roundtrip(&mut reader);
    assert!(
        !keyboard_windows(&reader).contains(&reader_window),
        "a window nobody launched took the keyboard from the application in use"
    );
    assert!(
        reader.state.data.selection.is_none(),
        "a program without the keyboard was offered the copy"
    );
    assert!(has_keyboard(&calculator, calculator_window));

    session.chord(&[keys::ALT], keys::TAB);
    session.roundtrip(&mut reader);
    assert!(
        has_keyboard(&reader, reader_window),
        "Alt+Tab did not walk the keyboard to the window asking for attention"
    );
    let offered = reader
        .state
        .data
        .selection
        .as_ref()
        .map(|(_, mime_types)| mime_types.clone())
        .expect("the program given the keyboard was offered no copy");
    assert!(
        offered
            .iter()
            .any(|mime| mime == "text/plain;charset=utf-8"),
        "the copy was offered without the form it was made in: {offered:?}"
    );
    assert_eq!(reader.read_selection(&mut session, &mut calculator), answer);

    reader.close_window(&mut session, reader_window);
    session.roundtrip(&mut calculator);
    assert!(
        has_keyboard(&calculator, calculator_window),
        "the application in use did not get the keyboard back"
    );
}

#[test]
fn a_window_opened_on_a_press_takes_the_keyboard_and_gives_it_back_when_it_goes() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut chat, chat_window) =
        session.open_window_as(ProbeIdentity::new("mutator", 1), "Chat", (700, 500));
    let chat_rectangle = session.client_rectangle(session.window_id("Chat"));
    session.click(middle(chat_rectangle));
    session.roundtrip(&mut chat);
    assert!(has_keyboard(&chat, chat_window));

    let (stray, stray_window) = session.open_window("Stray", (300, 200));
    session.roundtrip(&mut chat);
    assert!(
        !keyboard_windows(&stray).contains(&stray_window),
        "a window nobody asked for took the keyboard"
    );
    assert!(
        has_keyboard(&chat, chat_window),
        "an unrequested window took the chat's keyboard"
    );

    session.click(middle(chat_rectangle));
    session.roundtrip(&mut chat);
    let press = chat.last_press().expect("the press reached the chat");
    let token = chat.activation_token(&mut session, chat_window, press);
    let mut files = session.connect_as(ProbeIdentity::new("file-explorer", 3));
    let files_window = files.create_unmapped_window(&mut session, "Files", (600, 400), None);
    files.activate(&mut session, files_window, &token);
    files.draw(&mut session, files_window);
    session.roundtrip(&mut chat);
    assert!(
        has_keyboard(&files, files_window),
        "the requested window did not take the keyboard"
    );
    assert!(!has_keyboard(&chat, chat_window));

    session.chord(&[keys::ALT], keys::F4);
    session.roundtrip(&mut files);
    assert!(
        files.state.windows[files_window].close_requested,
        "Alt+F4 asked nothing"
    );
    files.close_window(&mut session, files_window);
    session.roundtrip(&mut chat);
    assert!(
        has_keyboard(&chat, chat_window),
        "closing the opened window kept the keyboard"
    );

    session.click(middle(chat_rectangle));
    session.roundtrip(&mut chat);
    let press = chat.last_press().expect("the press reached the chat");
    let token = chat.activation_token(&mut session, chat_window, press);
    let crashing = files.create_unmapped_window(&mut session, "Files again", (600, 400), None);
    files.activate(&mut session, crashing, &token);
    files.draw(&mut session, crashing);
    assert!(has_keyboard(&files, crashing));
    let crashing_id = session.window_id("Files again");
    files.disconnect(&mut session);
    session.roundtrip(&mut chat);
    assert!(
        has_keyboard(&chat, chat_window),
        "a dead program's window kept the keyboard"
    );
    assert!(
        !session
            .runtime
            .wayland
            .windows
            .iter()
            .any(|record| record.id == crashing_id && record.shell.alive()),
        "the dead program's window outlived it"
    );
    drop(stray);
}

#[test]
fn a_tray_icon_is_given_a_box_on_the_bar_and_drawn_at_exactly_that_size() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut mutator = session.connect_as(ProbeIdentity::new("mutator", 1));
    let icon = mutator.offer_inlay(&mut session, "tray_icon");
    session.roundtrip(&mut mutator);
    let (width, height) = mutator.state.inlays[icon]
        .size
        .expect("the shell configured the tray icon");
    assert!(
        width > 0 && height > 0,
        "the shell found no room for a tray icon"
    );
    let placement = session.runtime.wayland.inlays[0]
        .placement
        .expect("the generation placed the tray icon");
    assert_eq!((placement.width, placement.height), (width, height));
    let inventory = session.inventory();
    let tray = logical(
        inventory
            .one("the status tray", |node| {
                node.role == "toolbar" && node.label == "Status tray"
            })
            .1,
    );
    let notifications = logical(
        inventory
            .one("the notifications button", |node| {
                node.role == "button" && node.label == "Notifications"
            })
            .1,
    );
    assert!(
        placement.x >= tray.x
            && placement.y >= tray.y
            && placement.x + placement.width <= notifications.x
            && placement.y + placement.height <= tray.y + tray.height,
        "the tray icon's box {placement:?} is not in the tray {tray:?} left of {notifications:?}"
    );
    assert!(!session.runtime.wayland.inlays[0].mapped);
    mutator.draw_inlay(&mut session, icon);
    assert!(
        session.runtime.wayland.inlays[0].mapped,
        "the drawn icon was not shown"
    );
}

/// Guards a parallel-test race where a sibling test's fork-before-exec inherits probe socket FDs:
/// closing only the probe's FD kept the client alive (no EOF) and left closed windows lingering
/// under load.
#[test]
fn a_program_that_disconnects_is_gone_while_a_fork_holds_its_socket() {
    seeddesk_test_seal::seal_test!();
    use std::io::{Read, Write};
    use std::os::unix::process::CommandExt;

    let mut session = HeadlessSession::start_default();
    let (probe, _) =
        session.open_window_as(ProbeIdentity::new("text-editor", 1), "Leaving", (400, 300));
    let window = session.window_id("Leaving");

    let (mut forked, forked_writer) = std::io::pipe().expect("a pipe for the fork's word");
    let (release_reader, release) = std::io::pipe().expect("a pipe to release the fork");
    // Forked child inherits the write fd, so EOF won't wake it; send a byte on drop instead.
    struct Release(std::io::PipeWriter);
    impl Drop for Release {
        fn drop(&mut self) {
            let _ = self.0.write_all(&[1]);
        }
    }
    let release = Release(release);
    // Both ends the child uses belong to the thread that starts it, so a
    // child that never started closes them and nothing here waits forever.
    let child = std::thread::spawn(move || {
        let forked_descriptor = forked_writer.as_raw_fd();
        let release_descriptor = release_reader.as_raw_fd();
        let mut command = std::process::Command::new("/bin/true");
        // SAFETY: the closure makes only async-signal-safe calls — write and
        // read — on descriptors that stay open until the child executes.
        unsafe {
            command.pre_exec(move || {
                let mut byte = [0u8];
                libc::write(forked_descriptor, byte.as_ptr().cast(), 1);
                libc::read(release_descriptor, byte.as_mut_ptr().cast(), 1);
                Ok(())
            });
        }
        let status = command.status();
        drop((forked_writer, release_reader));
        status.expect("run the held child")
    });
    let mut word = [0u8];
    forked
        .read_exact(&mut word)
        .expect("the child forked with this process's descriptors");

    probe.disconnect(&mut session);
    let standing = session
        .runtime
        .wayland
        .windows
        .iter()
        .any(|record| record.id == window && record.shell.alive());

    drop(release);
    assert!(child.join().expect("the held child").success());
    assert!(
        !standing,
        "a program that disconnected kept its window while another program's fork held its socket"
    );
}

fn live_windows_of(
    session: &HeadlessSession,
    application: &str,
) -> Vec<(u64, Option<DesktopApplicationInstance>)> {
    session
        .runtime
        .wayland
        .windows
        .iter()
        .filter(|record| {
            record.shell.alive()
                && record.mapped
                && record.application.as_deref() == Some(application)
        })
        .map(|record| (record.id, record.application_instance))
        .collect()
}

/// Compositor half of Mutator's guardian replacing a killed frontend under the same launch (client
/// dies while launch survives); Mutator's own hosted headless test covers draft/chat recovery.
#[test]
fn a_dead_programs_window_is_retired_and_its_replacement_under_the_same_launch_takes_its_place() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = Some(DesktopApplicationInstance::Launch { serial: 1 });
    let bar_buttons = |session: &mut HeadlessSession| {
        session
            .inventory()
            .all(|node| node.role == "window_button" && node.label == "Mutator window")
            .len()
    };

    let (frontend, _) =
        session.open_window_as(ProbeIdentity::new("mutator", 1), "Mutator", (900, 600));
    let dead = session.window_id("Mutator");
    assert_eq!(live_windows_of(&session, "mutator"), [(dead, launch)]);
    assert_eq!(bar_buttons(&mut session), 1);

    frontend.disconnect(&mut session);
    assert!(
        live_windows_of(&session, "mutator").is_empty()
            && !session
                .runtime
                .wayland
                .windows
                .iter()
                .any(|record| record.id == dead),
        "the dead program's window outlived it"
    );
    assert_eq!(
        bar_buttons(&mut session),
        0,
        "the bar still names the dead program's window"
    );

    let (mut replacement, window) =
        session.open_window_as(ProbeIdentity::new("mutator", 1), "Mutator", (900, 600));
    let replaced = session.window_id("Mutator");
    assert_ne!(replaced, dead, "the replacement was given the dead window");
    assert_eq!(
        live_windows_of(&session, "mutator"),
        [(replaced, launch)],
        "the launch does not stand for exactly its replacement window"
    );
    assert_eq!(
        bar_buttons(&mut session),
        1,
        "the bar does not name the replacement exactly once"
    );
    session.click_window(replaced);
    session.roundtrip(&mut replacement);
    assert!(
        has_keyboard(&replacement, window),
        "the person's press did not give the replacement the keyboard"
    );
}

#[test]
fn a_window_that_publishes_no_inventory_is_an_unsupported_source_that_proves_nothing_absent() {
    use crate::widget_inspection::UiInventorySourceStatus;
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let before = session.ui_inventory();
    assert!(
        before.complete && before.sources_complete,
        "the desktop's own inventory is incomplete before any program: {before:#?}"
    );
    assert!(before.sources.iter().all(|source| source.window.is_none()));

    let (program, _) = session.open_window("Says nothing", (400, 300));
    let window = session.window_id("Says nothing");
    let after = session.ui_inventory();
    let unsupported = after
        .sources
        .iter()
        .filter(|source| source.status == UiInventorySourceStatus::Unsupported)
        .collect::<Vec<_>>();
    assert_eq!(
        unsupported.len(),
        1,
        "not exactly the silent window is unsupported: {after:#?}"
    );
    let source = unsupported[0];
    assert_eq!(source.window, Some(window));
    assert!(
        !source.nodes_complete,
        "an unsupported source claimed completeness"
    );
    assert!(
        source.nodes.is_empty(),
        "an unsupported source listed nodes"
    );
    assert_eq!(source.nodes_total, None);
    assert_eq!(source.build_id, None);
    assert!(
        !after.complete,
        "an inventory with an unsupported source called itself complete"
    );
    assert!(
        after
            .sources
            .iter()
            .filter(|source| source.window.is_none())
            .all(|source| source.status == UiInventorySourceStatus::Complete),
        "the desktop's own source stopped answering: {after:#?}"
    );
    drop(program);
}

macro_rules! ordinary_drag_case {
    ($name:ident, $sv:literal, $tv:literal, $source:ident, $target:ident, $accept:literal, $success:literal) => {
        #[test]
        fn $name() {
            seeddesk_test_seal::seal_test!();
            use ::wayland_client::protocol::wl_data_device_manager::DndAction;
            check_ordinary_drag(
                $sv,
                $tv,
                DndAction::$source,
                DndAction::$target,
                $accept,
                $success,
            );
        }
    };
}
ordinary_drag_case!(ordinary_drag_v1_to_v1, 1, 1, Copy, Copy, true, true);
ordinary_drag_case!(ordinary_drag_v1_to_v2, 1, 2, Copy, Copy, true, true);
ordinary_drag_case!(ordinary_drag_v1_to_v3, 1, 3, Copy, Copy, true, true);
ordinary_drag_case!(ordinary_drag_v2_to_v1, 2, 1, Copy, Copy, true, true);
ordinary_drag_case!(ordinary_drag_v2_to_v2, 2, 2, Copy, Copy, true, true);
ordinary_drag_case!(ordinary_drag_v2_to_v3, 2, 3, Copy, Copy, true, true);
ordinary_drag_case!(ordinary_drag_v3_to_v1, 3, 1, Copy, Copy, true, true);
ordinary_drag_case!(ordinary_drag_v3_to_v2, 3, 2, Copy, Copy, true, true);
ordinary_drag_case!(ordinary_drag_v3_to_v3, 3, 3, Copy, Copy, true, true);
ordinary_drag_case!(ordinary_drag_v3_none_source, 3, 3, None, Copy, true, false);
ordinary_drag_case!(ordinary_drag_v3_move_refused, 3, 3, Move, Copy, true, false);
ordinary_drag_case!(ordinary_drag_v3_move_accepted, 3, 3, Move, Move, true, true);
ordinary_drag_case!(
    ordinary_drag_v3_mime_refused,
    3,
    3,
    Copy,
    Copy,
    false,
    false
);

fn check_ordinary_drag(
    sv: u32,
    tv: u32,
    source_actions: ::wayland_client::protocol::wl_data_device_manager::DndAction,
    target_actions: ::wayland_client::protocol::wl_data_device_manager::DndAction,
    accept: bool,
    success: bool,
) {
    use ::wayland_client::Proxy;
    let mut session = start();
    let mut source = session.connect_as(ProbeIdentity::new("file-explorer", 1));
    source.data_device_version(&mut session, sv);
    let sw = source.create_window(&mut session, "Version source", (1200, 200), None);
    let mut target = session.connect_as(ProbeIdentity::new("mutator", 2));
    target.data_device_version(&mut session, tv);
    target.create_window(&mut session, "Version target", (300, 800), None);
    session.raise("Version target");
    let sr = session.client_rectangle(session.window_id("Version source"));
    let tr = session.client_rectangle(session.window_id("Version target"));
    session.move_pointer(uncovered(sr, tr));
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    source.start_drag_actions(
        &mut session,
        sw,
        press,
        b"file:///version-matrix\n",
        source_actions,
    );
    session.move_pointer(uncovered(tr, sr));
    session.roundtrip(&mut target);
    let offer = target.state.data.drag_offer.as_ref().unwrap().0.clone();
    if offer.version() >= 3 {
        offer.set_actions(target_actions, target_actions);
    }
    offer.accept(0, accept.then(|| "text/uri-list".into()));
    session.roundtrip(&mut target);
    session.button(false);
    session.roundtrip(&mut target);
    session.roundtrip(&mut source);
    assert_eq!(
        target.state.data.dropped, success,
        "source v{sv}, target v{tv}, {source_actions:?}"
    );
    if success {
        assert_eq!(
            target.receive_drop(&mut session, &mut source),
            b"file:///version-matrix\n"
        );
        session.roundtrip(&mut source);
        assert!(!source.state.data.source_cancelled);
        assert_eq!(source.state.data.source_finished, sv >= 3);
    } else {
        assert!(source.state.data.source_cancelled);
        offer.destroy();
        session.roundtrip(&mut target);
    }
}

#[test]
fn destroying_an_unused_mixed_version_offer_cannot_finish_or_cancel_the_selected_legacy_drop() {
    seeddesk_test_seal::seal_test!();
    use ::wayland_client::Proxy;
    let mut session = start();
    let (mut source, sw) = session.open_window_as(
        ProbeIdentity::new("file-explorer", 1),
        "Mixed source",
        (1200, 200),
    );
    let mut target = session.connect_as(ProbeIdentity::new("mutator", 2));
    target.data_device_version(&mut session, 1);
    let _extra = target.extra_data_device(3);
    target.create_window(&mut session, "Mixed target", (300, 800), None);
    session.raise("Mixed target");
    let sr = session.client_rectangle(session.window_id("Mixed source"));
    let tr = session.client_rectangle(session.window_id("Mixed target"));
    session.move_pointer(uncovered(sr, tr));
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    source.start_drag(&mut session, sw, press, b"file:///mixed\n");
    session.move_pointer(uncovered(tr, sr));
    session.roundtrip(&mut target);
    let offers = target.drag_offers();
    let legacy = offers.iter().find(|o| o.version() == 1).unwrap().clone();
    let unused = offers.iter().find(|o| o.version() == 3).unwrap().clone();
    legacy.accept(0, Some("text/uri-list".into()));
    session.roundtrip(&mut target);
    session.button(false);
    session.roundtrip(&mut target);
    unused.destroy();
    session.roundtrip(&mut target);
    session.roundtrip(&mut source);
    assert!(!source.state.data.source_finished && !source.state.data.source_cancelled);
    target.state.data.drag_offer = Some((legacy, vec!["text/uri-list".into()]));
    assert_eq!(
        target.receive_drop(&mut session, &mut source),
        b"file:///mixed\n"
    );
    session.roundtrip(&mut source);
    assert!(source.state.data.source_finished && !source.state.data.source_cancelled);
}

fn retained_relay_answers_its_own_source(
    ordinary_second: bool,
    legacy_first: bool,
    destroy_first: bool,
    repeated_finish: bool,
) {
    use ::wayland_client::protocol::wl_data_device_manager::DndAction;
    use ::wayland_client::Proxy;
    const MIME: &str = "application/x-seeddesk-headless-tab";
    let mut session = start();
    let (mut source, sw) = session.open_window_as(
        ProbeIdentity::new("file-explorer", 1),
        "Relay source",
        (1200, 200),
    );
    let mut target = session.connect_as(ProbeIdentity::new("mutator", 2));
    if legacy_first {
        target.data_device_version(&mut session, 1);
    }
    target.create_window(&mut session, "Relay target", (300, 800), None);
    session.raise("Relay target");
    let sr = session.client_rectangle(session.window_id("Relay source"));
    let tr = session.client_rectangle(session.window_id("Relay target"));
    let frame = |title| {
        let id = session.window_id(title);
        session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|window| window.id == id)
            .unwrap()
            .rectangle
    };
    let sf = frame("Relay source");
    let tf = frame("Relay target");
    session.move_pointer(uncovered(sr, tf));
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    let carried = source.create_unmapped_window(&mut session, "Carried A", (240, 180), None);
    let a = source.start_window_carrying_drag_payload(
        &mut session,
        sw,
        press,
        carried,
        (120, 16),
        b"payload A",
    );
    session.move_pointer(uncovered(tr, sf));
    session.roundtrip(&mut target);
    let offer_a = target.state.data.drag_offer.as_ref().unwrap().0.clone();
    offer_a.accept(0, Some(MIME.into()));
    if offer_a.version() >= 3 {
        offer_a.set_actions(DndAction::Move, DndAction::Move);
    }
    session.roundtrip(&mut target);
    session.button(false);
    session.roundtrip(&mut target);
    session.roundtrip(&mut source);
    assert!(target.state.data.dropped);
    let read_offer = |session: &mut HeadlessSession,
                      target: &mut Probe,
                      source: &mut Probe,
                      offer: &::wayland_client::protocol::wl_data_offer::WlDataOffer,
                      mime: &str| {
        let (mut reader, writer) = std::io::pipe().unwrap();
        offer.receive(mime.into(), writer.as_fd());
        drop(writer);
        session.roundtrip(target);
        session.roundtrip(source);
        let mut received = Vec::new();
        reader.read_to_end(&mut received).unwrap();
        received
    };
    // A request already forwarded before B starts remains a control case.
    assert_eq!(
        read_offer(&mut session, &mut target, &mut source, &offer_a, MIME),
        b"payload A"
    );
    // Bring the destination above A's carried window before B grabs the
    // pointer. A bar-button click during B would release that drag.
    session.raise("Relay target");
    session.move_pointer(uncovered(sr, tf));
    source.forget_events(&mut session);
    session.button(true);
    session.roundtrip(&mut source);
    let press = source
        .last_press()
        .expect("B starts on a fresh source press");
    let b = if ordinary_second {
        source.start_drag(&mut session, sw, press, b"payload B");
        source.latest_data_source()
    } else {
        let carried = source.create_unmapped_window(&mut session, "Carried B", (240, 180), None);
        source.start_window_carrying_drag_payload(
            &mut session,
            sw,
            press,
            carried,
            (120, 16),
            b"payload B",
        )
    };
    if destroy_first {
        a.destroy();
        session.roundtrip(&mut source);
    }
    let received = read_offer(&mut session, &mut target, &mut source, &offer_a, MIME);
    assert_eq!(
        received,
        if destroy_first {
            &b""[..]
        } else {
            &b"payload A"[..]
        }
    );
    assert!(!source
        .state
        .data
        .events_by_source
        .iter()
        .any(|(resource, event)| resource == &b && *event == "send"));
    target.state.data.drag_offer = None;
    session.move_pointer(uncovered(tr, sf));
    session.roundtrip(&mut target);
    let offer_b = target
        .state
        .data
        .drag_offer
        .as_ref()
        .expect("B entered its destination")
        .0
        .clone();
    assert_ne!(offer_a.id(), offer_b.id());
    let (mime_b, action_b) = if ordinary_second {
        ("text/uri-list", DndAction::Copy)
    } else {
        (MIME, DndAction::Move)
    };
    offer_b.accept(0, Some(mime_b.into()));
    if offer_b.version() >= 3 {
        offer_b.set_actions(action_b, action_b);
    }
    session.roundtrip(&mut target);
    session.button(false);
    session.roundtrip(&mut target);
    if legacy_first {
        offer_a.destroy();
    } else {
        offer_a.finish();
    }
    session.roundtrip(&mut target);
    session.roundtrip(&mut source);
    let completions = |resource: &::wayland_client::protocol::wl_data_source::WlDataSource,
                       source: &Probe| {
        source
            .state
            .data
            .events_by_source
            .iter()
            .filter(|(seen, event)| seen == resource && *event == "finished")
            .count()
    };
    assert_eq!(completions(&a, &source), usize::from(!destroy_first));
    assert_eq!(completions(&b, &source), 0);
    if repeated_finish {
        offer_a.finish();
        let error = session.protocol_refusal(&mut target);
        assert_eq!(error.object_interface, "wl_data_offer");
        assert_eq!(
            error.code,
            ::wayland_client::protocol::wl_data_offer::Error::InvalidFinish as u32
        );
        session.roundtrip(&mut source);
        assert_eq!(
            completions(&a, &source),
            1,
            "the repeated finish completed A twice"
        );
        assert_eq!(
            completions(&b, &source),
            0,
            "the invalid old finish completed B"
        );
        return;
    }
    assert_eq!(
        read_offer(&mut session, &mut target, &mut source, &offer_b, mime_b),
        b"payload B"
    );
    if offer_b.version() < 3 {
        offer_b.destroy();
    } else {
        offer_b.finish();
    }
    session.roundtrip(&mut target);
    session.roundtrip(&mut source);
    assert_eq!(completions(&b, &source), 1);
}

#[test]
fn retained_dropped_relay_receives_and_finishes_its_source_after_another_relay_drops() {
    seeddesk_test_seal::seal_test!();
    retained_relay_answers_its_own_source(false, false, false, false);
}
#[test]
fn an_ordinary_drag_does_not_erase_a_retained_dropped_relays_source() {
    seeddesk_test_seal::seal_test!();
    retained_relay_answers_its_own_source(true, false, false, false);
}
#[test]
fn a_selected_legacy_relay_offer_destroy_finishes_only_its_original_source() {
    seeddesk_test_seal::seal_test!();
    retained_relay_answers_its_own_source(false, true, false, false);
}
#[test]
fn destroying_an_old_relay_source_does_not_cancel_or_send_from_a_newer_relay() {
    seeddesk_test_seal::seal_test!();
    retained_relay_answers_its_own_source(false, false, true, false);
}

#[test]
fn a_repeated_invalid_old_relay_finish_never_completes_the_newer_dropped_source() {
    seeddesk_test_seal::seal_test!();
    retained_relay_answers_its_own_source(false, false, false, true);
}

#[test]
fn a_retired_drag_offers_set_actions_cannot_overwrite_the_live_destination() {
    seeddesk_test_seal::seal_test!();
    check_retired_drag_negotiation(true);
}

#[test]
fn a_retired_drag_offers_accept_cannot_overwrite_the_live_destination() {
    seeddesk_test_seal::seal_test!();
    check_retired_drag_negotiation(false);
}

#[test]
fn repeated_drag_accepts_report_one_action_and_an_unaccepted_finish_is_refused() {
    seeddesk_test_seal::seal_test!();
    use ::wayland_client::protocol::wl_data_device_manager::DndAction;
    let mut session = start();
    let (mut source, sw) = session.open_window("Action source", (1200, 200));
    let (mut first, _) = session.open_window("Accepting destination", (300, 800));
    let (mut second, _) = session.open_window("Finishing destination", (800, 300));
    session.raise("Finishing destination");
    let outer = |title: &str| {
        let id = session.window_id(title);
        session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|window| window.id == id)
            .expect("a live drag participant")
            .rectangle
    };
    let frames = [
        outer("Action source"),
        outer("Accepting destination"),
        outer("Finishing destination"),
    ];
    let visible = |title: &str, own: usize| {
        let client = session.client_rectangle(session.window_id(title));
        let inset = 24;
        [
            (client.x + inset, client.y + inset),
            (client.right() - inset, client.y + inset),
            (client.x + inset, client.bottom() - inset),
            (client.right() - inset, client.bottom() - inset),
        ]
        .into_iter()
        .map(|(x, y)| crate::model::Point {
            x: f64::from(x),
            y: f64::from(y),
        })
        .find(|point| {
            frames
                .iter()
                .enumerate()
                .all(|(index, frame)| index == own || !contains(*frame, *point))
        })
        .expect("each drag participant has an uncovered point")
    };
    let source_point = visible("Action source", 0);
    let first_point = visible("Accepting destination", 1);
    let second_point = visible("Finishing destination", 2);
    session.move_pointer(source_point);
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    source.start_drag_actions(
        &mut session,
        sw,
        press,
        b"file:///repeated-accepts\n",
        DndAction::Copy | DndAction::Move,
    );

    session.move_pointer(first_point);
    session.roundtrip(&mut first);
    let offer = first.state.data.drag_offer.as_ref().unwrap().0.clone();
    offer.set_actions(DndAction::Copy, DndAction::Copy);
    // A destination accepts again with every motion it sees.
    for _ in 0..4 {
        offer.accept(0, Some("text/uri-list".into()));
        session.roundtrip(&mut first);
    }
    session.roundtrip(&mut source);
    assert_eq!(
        source.state.data.source_action,
        Some(DndAction::Copy.bits())
    );
    assert_eq!(
        source.state.data.source_action_events, 1,
        "an unchanged action was reported again"
    );
    offer.set_actions(DndAction::Move, DndAction::Move);
    offer.accept(0, Some("text/uri-list".into()));
    session.roundtrip(&mut first);
    session.roundtrip(&mut source);
    assert_eq!(
        source.state.data.source_action,
        Some(DndAction::Move.bits())
    );
    assert_eq!(source.state.data.source_action_events, 2);

    // An offer nobody accepted or chose an action for cannot be finished.
    session.move_pointer(second_point);
    session.roundtrip(&mut second);
    let unaccepted = second.state.data.drag_offer.as_ref().unwrap().0.clone();
    unaccepted.finish();
    let error = session.protocol_refusal(&mut second);
    assert_eq!(error.object_interface, "wl_data_offer");
    assert_eq!(
        error.code,
        ::wayland_client::protocol::wl_data_offer::Error::InvalidFinish as u32
    );
    session.roundtrip(&mut source);
    assert!(!source.state.data.source_finished);
    session.button(false);
    session.roundtrip(&mut source);
}

fn check_retired_drag_negotiation(set_actions: bool) {
    use ::wayland_client::{protocol::wl_data_device_manager::DndAction, Proxy};
    let mut session = start();
    let (mut source, sw) = session.open_window("Retired source", (1200, 200));
    let (mut first, _) = session.open_window("First destination", (300, 800));
    let (mut second, _) = session.open_window("Second destination", (800, 300));
    session.raise("Second destination");
    let sr = session.client_rectangle(session.window_id("Retired source"));
    let ar = session.client_rectangle(session.window_id("First destination"));
    let br = session.client_rectangle(session.window_id("Second destination"));
    let outer = |title: &str| {
        let id = session.window_id(title);
        session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|window| window.id == id)
            .expect("a live drag participant")
            .rectangle
    };
    let sf = outer("Retired source");
    let af = outer("First destination");
    let bf = outer("Second destination");
    // Each differently shaped window has a visible client point throughout
    // the drag; changing focus needs no extra button press or release. Other
    // windows' full frames count as cover, including their title bars.
    let visible = |own: Rect, others: [Rect; 2]| {
        let inset = 24;
        [
            (own.x + inset, own.y + inset),
            (own.right() - inset, own.y + inset),
            (own.x + inset, own.bottom() - inset),
            (own.right() - inset, own.bottom() - inset),
        ]
        .into_iter()
        .map(|(x, y)| crate::model::Point {
            x: f64::from(x),
            y: f64::from(y),
        })
        .find(|point| others.iter().all(|other| !contains(*other, *point)))
        .expect("each drag participant has an uncovered point")
    };
    let sp = visible(sr, [af, bf]);
    let ap = visible(ar, [sf, bf]);
    let bp = visible(br, [sf, af]);
    session.move_pointer(sp);
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    let payload = b"file:///retired-negotiation\n";
    source.start_drag_actions(
        &mut session,
        sw,
        press,
        payload,
        DndAction::Copy | DndAction::Move,
    );
    session.move_pointer(ap);
    session.roundtrip(&mut first);
    let old = first.state.data.drag_offer.as_ref().unwrap().0.clone();
    old.set_actions(DndAction::Move, DndAction::Move);
    old.accept(0, Some("text/uri-list".into()));
    session.roundtrip(&mut first);
    session.roundtrip(&mut source);
    assert_eq!(
        source.state.data.source_action,
        Some(DndAction::Move.bits())
    );

    session.move_pointer(bp);
    session.roundtrip(&mut second);
    let live = second.state.data.drag_offer.as_ref().unwrap().0.clone();
    live.set_actions(DndAction::Copy, DndAction::Copy);
    live.accept(0, Some("text/uri-list".into()));
    session.roundtrip(&mut second);
    session.roundtrip(&mut source);
    assert_eq!(
        source.state.data.source_action,
        Some(DndAction::Copy.bits())
    );
    if set_actions {
        old.set_actions(DndAction::Move, DndAction::Move);
    } else {
        old.accept(0, Some("text/uri-list".into()));
    }
    session.roundtrip(&mut first);
    session.roundtrip(&mut source);
    assert_eq!(
        source.state.data.source_action,
        Some(DndAction::Copy.bits())
    );
    assert!(!source.state.data.source_cancelled);

    if set_actions {
        session.move_pointer(ap);
        session.roundtrip(&mut first);
        let fresh = first.state.data.drag_offer.as_ref().unwrap().0.clone();
        assert_ne!(fresh.id(), old.id());
        fresh.set_actions(DndAction::Move, DndAction::Move);
        fresh.accept(0, Some("text/uri-list".into()));
        session.roundtrip(&mut first);
        session.roundtrip(&mut source);
        assert_eq!(
            source.state.data.source_action,
            Some(DndAction::Move.bits())
        );
        old.set_actions(DndAction::Copy, DndAction::Copy);
        session.roundtrip(&mut first);
        session.roundtrip(&mut source);
        assert_eq!(
            source.state.data.source_action,
            Some(DndAction::Move.bits())
        );
        session.move_pointer(bp);
        session.roundtrip(&mut second);
        let final_offer = second.state.data.drag_offer.as_ref().unwrap().0.clone();
        final_offer.set_actions(DndAction::Copy, DndAction::Copy);
        final_offer.accept(0, Some("text/uri-list".into()));
        session.roundtrip(&mut second);
    }
    session.button(false);
    session.roundtrip(&mut second);
    assert!(second.state.data.dropped);
    assert_eq!(second.receive_drop(&mut session, &mut source), payload);
    session.roundtrip(&mut source);
    assert_eq!(
        source.state.data.source_action,
        Some(DndAction::Copy.bits())
    );
    assert!(source.state.data.source_finished && !source.state.data.source_cancelled);
    assert!(session.broker_running());
}

#[test]
fn a_successfully_dropped_ask_offer_can_resolve_before_finish() {
    seeddesk_test_seal::seal_test!();
    use ::wayland_client::protocol::wl_data_device_manager::DndAction;
    let mut session = start();
    let (mut source, sw) = session.open_window("Ask source", (1200, 200));
    let (mut target, _) = session.open_window("Ask destination", (300, 800));
    session.raise("Ask destination");
    let sr = session.client_rectangle(session.window_id("Ask source"));
    let tr = session.client_rectangle(session.window_id("Ask destination"));
    session.move_pointer(uncovered(sr, tr));
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    let payload = b"file:///ask-resolution\n";
    source.start_drag_actions(
        &mut session,
        sw,
        press,
        payload,
        DndAction::Ask | DndAction::Copy,
    );
    session.move_pointer(uncovered(tr, sr));
    session.roundtrip(&mut target);
    let offer = target.state.data.drag_offer.as_ref().unwrap().0.clone();
    offer.set_actions(DndAction::Ask | DndAction::Copy, DndAction::Ask);
    offer.accept(0, Some("text/uri-list".into()));
    session.roundtrip(&mut target);
    session.roundtrip(&mut source);
    assert_eq!(source.state.data.source_action, Some(DndAction::Ask.bits()));
    session.button(false);
    session.roundtrip(&mut target);
    assert!(target.state.data.dropped);
    offer.set_actions(DndAction::Copy, DndAction::Copy);
    session.roundtrip(&mut target);
    session.roundtrip(&mut source);
    assert_eq!(
        source.state.data.source_action,
        Some(DndAction::Copy.bits())
    );
    assert_eq!(target.receive_drop(&mut session, &mut source), payload);
    session.roundtrip(&mut source);
    assert!(source.state.data.source_finished && !source.state.data.source_cancelled);
    assert!(session.broker_running());
}

/// Security invariant: press serials share one desktop-wide counter, so a client could cite another
/// client's held press serial to hijack a drag; the compositor refuses and cancels the rogue source
/// without disconnecting or breaking the victim's press.
#[test]
fn a_drag_citing_another_programs_press_is_refused_and_the_press_keeps_its_own_drag() {
    seeddesk_test_seal::seal_test!();
    check_foreign_press_drag(false, 3);
}

#[test]
fn a_drag_citing_another_programs_touch_is_refused_and_the_touch_keeps_its_own_drag() {
    seeddesk_test_seal::seal_test!();
    check_foreign_press_drag(true, 3);
}

/// A program whose data device is older than version 3 may be told its
/// source was cancelled only when another source replaced it. Its refused
/// drag is ignored without that event, and it stays connected.
#[test]
fn a_legacy_drag_citing_another_programs_press_is_refused_without_a_cancellation() {
    seeddesk_test_seal::seal_test!();
    check_foreign_press_drag(false, 2);
}

fn check_foreign_press_drag(touch: bool, intruder_version: u32) {
    use smithay::utils::Serial;
    let mut session = start();
    let (mut files, files_window) =
        session.open_window_as(ProbeIdentity::new("file-explorer", 1), "Files", (1200, 200));
    let mut intruder = session.connect_as(ProbeIdentity::new("intruder", 2));
    intruder.data_device_version(&mut session, intruder_version);
    let intruder_window = intruder.create_window(&mut session, "Intruder", (300, 800), None);
    session.raise("Intruder");
    let intruder_rectangle = session.client_rectangle(session.window_id("Intruder"));
    let files_rectangle = session.client_rectangle(session.window_id("Files"));
    let on_files = uncovered(files_rectangle, intruder_rectangle);
    let press = if touch {
        session.touch_down(
            1,
            "Virtual-1",
            (
                on_files.x / f64::from(DESKTOP.0),
                on_files.y / f64::from(DESKTOP.1),
            ),
        );
        session.roundtrip(&mut files);
        files
            .state
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                ProbeEvent::TouchDown { window, serial, .. } if *window == files_window => {
                    Some(*serial)
                }
                _ => None,
            })
            .expect("the touch reached the file manager")
    } else {
        session.move_pointer(on_files);
        session.button(true);
        session.roundtrip(&mut files);
        files
            .last_press()
            .expect("the press reached the file manager")
    };
    let held = |session: &HeadlessSession| {
        if touch {
            session.runtime.wayland.touch.has_grab(Serial::from(press))
        } else {
            session
                .runtime
                .wayland
                .pointer
                .has_grab(Serial::from(press))
        }
    };
    assert!(held(&session), "the person's press holds no grab");

    // The roundtrip inside fails on any protocol error or disconnection.
    intruder.start_drag(
        &mut session,
        intruder_window,
        press,
        b"file:///home/person/.ssh/id_ed25519\n",
    );
    session.roundtrip(&mut intruder);
    assert_eq!(
        intruder.state.data.source_cancelled,
        intruder_version >= 3,
        "a refused drag's version {intruder_version} source was cancelled wrongly"
    );
    assert!(
        session.runtime.wayland.active_drag.is_none(),
        "a drag began on another program's press"
    );
    assert!(held(&session), "the refused drag took the person's press");

    let payload = b"file:///tmp/seeddesk-own-drag.txt\n";
    files.start_drag(&mut session, files_window, press, payload);
    assert!(
        session.runtime.wayland.active_drag.is_some(),
        "the program the person pressed on could not start its drag"
    );
    assert!(!files.state.data.source_cancelled);
    if touch {
        session.touch_up(1);
    } else {
        session.button(false);
    }
    session.roundtrip(&mut files);
    session.roundtrip(&mut intruder);
    assert!(session.broker_running());
}

#[test]
fn cancelling_a_pointer_drag_retires_its_offer_until_every_real_button_releases() {
    seeddesk_test_seal::seal_test!();
    check_cancelled_drag(false, false, false);
}

#[test]
fn cancelling_a_touch_drag_retires_the_offer_before_the_real_contact_lifts() {
    seeddesk_test_seal::seal_test!();
    check_cancelled_drag(true, false, false);
}

#[test]
fn a_device_touch_cancel_never_performs_an_accepted_drop() {
    seeddesk_test_seal::seal_test!();
    check_cancelled_drag(true, true, false);
}

#[test]
fn cancelling_a_relayed_toplevel_drag_never_reports_a_physical_drop() {
    seeddesk_test_seal::seal_test!();
    check_cancelled_drag(false, false, true);
}

fn check_cancelled_drag(touch: bool, device_cancel: bool, relay: bool) {
    use ::wayland_client::protocol::wl_data_device_manager::DndAction;
    let mut session = start();
    let (mut source, sw) = session.open_window_as(
        ProbeIdentity::new("file-explorer", 1),
        "Cancel source",
        (1200, 200),
    );
    let (mut target, tw) = session.open_window_as(
        ProbeIdentity::new("mutator", 2),
        "Cancel target",
        (300, 800),
    );
    session.raise("Cancel target");
    let sr = session.client_rectangle(session.window_id("Cancel source"));
    let tr = session.client_rectangle(session.window_id("Cancel target"));
    let from = uncovered(sr, tr);
    let to = uncovered(tr, sr);
    let press = if touch {
        session.touch_down(1, "Virtual-1", (from.x / 1600.0, from.y / 1000.0));
        session.roundtrip(&mut source);
        let serial = source
            .state
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                ProbeEvent::TouchDown {
                    window,
                    id: 1,
                    serial,
                    ..
                } if *window == sw => Some(*serial),
                _ => None,
            })
            .expect("the actual contact reached the exact producer window");
        // Before the client starts DnD, motion over another window stays
        // with the original contact and cannot become that window's touch.
        let before = source.state.events.len();
        session.touch_motion(1, "Virtual-1", (to.x / 1600.0, to.y / 1000.0));
        session.roundtrip(&mut source);
        session.roundtrip(&mut target);
        assert!(source.state.events[before..]
            .iter()
            .any(|event| matches!(event, ProbeEvent::TouchMotion { id: 1, .. })));
        assert!(!target.state.events.iter().any(|event| matches!(
            event,
            ProbeEvent::TouchDown { .. } | ProbeEvent::TouchMotion { .. }
        )));
        session.touch_motion(1, "Virtual-1", (from.x / 1600.0, from.y / 1000.0));
        session.roundtrip(&mut source);
        serial
    } else {
        session.move_pointer(from);
        session.button(true);
        session.roundtrip(&mut source);
        let grab_serial = source.last_press().unwrap();
        // The first held button established the implicit grab. A second
        // button must remain down for cancellation coverage, but its newer
        // serial cannot replace the original grab's admission serial.
        session.pointer_button(SECONDARY_BUTTON, true);
        session.roundtrip(&mut source);
        grab_serial
    };
    if relay {
        let carried =
            source.create_unmapped_window(&mut session, "Cancelled carried", (240, 180), None);
        source.start_window_carrying_drag_payload(
            &mut session,
            sw,
            press,
            carried,
            (120, 16),
            b"cancelled tab",
        );
    } else {
        source.start_drag_with_icon(&mut session, sw, press, b"file:///cancelled\n", (24, 24));
    }
    let cancelled_source = source.latest_data_source();
    let active = session
        .runtime
        .wayland
        .active_drag
        .expect("the real grab has an identity");
    assert_eq!(active.native_files, !touch && !relay);
    assert_eq!(
        session.runtime.wayland.desktop_snapshot().active_drag,
        Some(active)
    );
    if touch {
        session.touch_motion(1, "Virtual-1", (to.x / 1600.0, to.y / 1000.0));
    } else {
        session.move_pointer(to);
    }
    session.roundtrip(&mut target);
    assert_eq!(target.state.data.drag_entered, Some(tw));
    let offer = target
        .state
        .data
        .drag_offer
        .as_ref()
        .expect("the real drag offered its source to the exact destination")
        .0
        .clone();
    let mime = if relay {
        "application/x-seeddesk-headless-tab"
    } else {
        "text/uri-list"
    };
    offer.accept(0, Some(mime.into()));
    let action = if relay {
        DndAction::Move
    } else {
        DndAction::Copy
    };
    offer.set_actions(action, action);
    session.roundtrip(&mut target);
    if device_cancel {
        session.inject_frame(vec![InputMessage::TouchCancel]);
    } else {
        assert!(session.runtime.cancel_active_drag());
        assert!(
            !session.runtime.cancel_active_drag(),
            "cancellation is terminal"
        );
    }
    session.roundtrip(&mut source);
    session.roundtrip(&mut target);
    assert!(session.runtime.wayland.active_drag.is_none());
    assert!(session.runtime.wayland.client_dnd_icon_snapshot().is_none());
    assert!(source.state.data.source_cancelled);
    assert!(!source.state.data.source_dropped);
    assert!(!source.state.data.source_finished);
    assert_eq!(target.state.data.drag_entered, None);
    assert!(!target.state.data.dropped);
    // A retained cancelled offer cannot renegotiate or ask the producer for bytes.
    let (reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
    offer.receive(mime.into(), writer.as_fd());
    offer.accept(0, Some(mime.into()));
    offer.set_actions(action, action);
    drop(writer);
    session.roundtrip(&mut target);
    session.roundtrip(&mut source);
    drop(reader);
    assert!(source.state.data.source_requests.is_empty());
    if touch {
        // A cancelled grab keeps draining its real contact. Further motion
        // must not recreate destination offers or ordinary touch delivery.
        session.touch_motion(1, "Virtual-1", (to.x / 1600.0, to.y / 1000.0));
        session.roundtrip(&mut target);
        assert_eq!(target.state.data.drag_entered, None);
        assert!(!target.state.data.dropped);
        assert!(!target.state.events.iter().any(|event| matches!(
            event,
            ProbeEvent::TouchDown { .. } | ProbeEvent::TouchMotion { .. }
        )));
        session.touch_up(1);
    } else {
        assert_eq!(session.runtime.wayland.pressed_pointer_buttons.len(), 2);
        session.button(false);
        assert_eq!(
            session.runtime.wayland.pressed_pointer_buttons,
            [SECONDARY_BUTTON]
        );
        session.pointer_button(SECONDARY_BUTTON, false);
        assert!(session.runtime.wayland.pressed_pointer_buttons.is_empty());
    }
    session.roundtrip(&mut source);
    session.roundtrip(&mut target);
    assert!(!target.state.data.dropped);
    assert_eq!(
        source
            .state
            .data
            .source_events
            .iter()
            .filter(|event| **event == "cancelled")
            .count(),
        1
    );
    assert_eq!(
        source
            .state
            .data
            .events_by_source
            .iter()
            .filter(|(_, event)| *event == "cancelled")
            .map(|(source, _)| source.clone())
            .collect::<Vec<_>>(),
        [cancelled_source]
    );
    assert!(!source.state.data.source_dropped);
    assert!(!source.state.data.source_finished);
}

#[test]
fn native_drag_truth_survives_generation_reload_and_ends_with_its_grab() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut source, sw) = session.open_window_as(
        ProbeIdentity::new("file-explorer", 1),
        "Reload drag source",
        (700, 400),
    );
    let rectangle = session.client_rectangle(session.window_id("Reload drag source"));
    let from = crate::model::Point {
        x: f64::from(rectangle.x) + 30.0,
        y: f64::from(rectangle.y) + 30.0,
    };
    session.move_pointer(from);
    session.button(true);
    session.roundtrip(&mut source);
    let press = source
        .last_press()
        .expect("the real pointer press reached the source");
    source.start_drag(&mut session, sw, press, b"file:///reload-drag\n");
    let active = session
        .runtime
        .wayland
        .desktop_snapshot()
        .active_drag
        .unwrap();
    assert!(active.native_files);
    let before = session.generation_process_id();
    session.reload_canonical_generation("native-drag-reload", "native-drag-reload");
    assert_ne!(session.generation_process_id(), before);
    assert_eq!(
        session.runtime.wayland.desktop_snapshot().active_drag,
        Some(active)
    );
    assert_eq!(
        session.generation_state()["task_drag_hover"]["drag"],
        active.id.0,
        "the replacement generation restored the actual live drag identity"
    );
    assert!(session.runtime.cancel_active_drag());
    assert_eq!(session.runtime.wayland.desktop_snapshot().active_drag, None);
    session.button(false);
    session.roundtrip(&mut source);
    assert!(source.state.data.source_cancelled);
    assert!(!source.state.data.source_dropped);
    session.move_pointer(from);
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    source.start_drag(&mut session, sw, press, b"file:///newer-drag\n");
    let newer = session
        .runtime
        .wayland
        .desktop_snapshot()
        .active_drag
        .unwrap();
    assert!(newer.id.0 > active.id.0);
    drop(source);
    session.wait_for("the vanished source to retire its real drag", |session| {
        session.runtime.wayland.active_drag.is_none()
    });
    assert!(session.generation_state()["task_drag_hover"].is_null());
    session.button(false);
}

#[test]
fn a_late_relay_cancellation_cannot_end_the_next_real_drag() {
    seeddesk_test_seal::seal_test!();
    use smithay::wayland::selection::data_device::{ServerDnDGrab, ServerDndGrabHandler};
    let mut session = start();
    let (mut source, sw) = session.open_window_as(
        ProbeIdentity::new("file-explorer", 1),
        "Relay identity source",
        (700, 400),
    );
    let rectangle = session.client_rectangle(session.window_id("Relay identity source"));
    let from = crate::model::Point {
        x: f64::from(rectangle.x) + 30.0,
        y: f64::from(rectangle.y) + 30.0,
    };
    session.move_pointer(from);
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    let carried =
        source.create_unmapped_window(&mut session, "Relay identity carried", (200, 100), None);
    source.start_window_carrying_drag_payload(
        &mut session,
        sw,
        press,
        carried,
        (10, 10),
        b"old tab",
    );
    let old = session
        .runtime
        .wayland
        .pointer
        .with_grab(|_, grab| {
            grab.downcast_ref::<ServerDnDGrab<WaylandState>>()
                .map(|grab| grab.context().clone())
        })
        .flatten()
        .expect("the toplevel drag is relayed through its own grab context");
    let previous = session.runtime.wayland.active_drag.unwrap();
    assert!(session.runtime.cancel_active_drag());
    session.button(false);
    source.close_window(&mut session, carried);
    session.move_pointer(from);
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    source.start_drag(&mut session, sw, press, b"file:///newer\n");
    let current = session.runtime.wayland.active_drag.unwrap();
    assert_ne!(current.id, previous.id);
    let seat = session.runtime.wayland.seat.clone();
    ServerDndGrabHandler::cancelled(&mut session.runtime.wayland, seat, &old);
    session.runtime.forward_client_events();
    assert_eq!(
        session.runtime.wayland.desktop_snapshot().active_drag,
        Some(current)
    );
    assert!(session.runtime.cancel_active_drag());
    session.button(false);
}

#[test]
fn an_accepted_file_drop_focuses_and_raises_the_receiving_window_for_typing() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut files = session.connect_as(ProbeIdentity::new("file-explorer", 1));
    let files_window = files.create_window(&mut session, "Files", (1200, 200), None);
    let files_id = session.window_id("Files");
    let (mut browser, browser_window) =
        session.open_window_as(ProbeIdentity::new("browser", 2), "Browser", (300, 800));
    let browser_id = session.window_id("Browser");
    session.raise("Browser");
    let files_rectangle = session.client_rectangle(files_id);
    let browser_rectangle = session.client_rectangle(browser_id);

    session.move_pointer(uncovered(files_rectangle, browser_rectangle));
    session.button(true);
    session.roundtrip(&mut files);
    assert_eq!(session.runtime.wayland.focused_window, Some(files_id));
    assert!(has_keyboard(&files, files_window));
    let press = files
        .last_press()
        .expect("the press reached the file manager");
    files.start_drag(
        &mut session,
        files_window,
        press,
        b"file:///tmp/seeddesk-focus-drop.txt\n",
    );

    session.move_pointer(uncovered(browser_rectangle, files_rectangle));
    session.roundtrip(&mut browser);
    assert_eq!(browser.state.data.drag_entered, Some(browser_window));
    browser.accept_drag(&mut session, 0);
    session.roundtrip(&mut files);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(files_id),
        "dragging over the target never steals focus before the drop"
    );

    // Releasing the drop and typing straight away sends the keystrokes to the
    // receiving window rather than back to the source window.
    session.button(false);
    session.key(keys::A, true);
    session.key(keys::A, false);
    session.roundtrip(&mut browser);
    session.roundtrip(&mut files);
    assert!(browser.state.data.dropped);
    assert_eq!(session.runtime.wayland.focused_window, Some(browser_id));
    assert_eq!(
        session.runtime.wayland.windows.last().map(|w| w.id),
        Some(browser_id),
        "the receiving window is raised on drop"
    );
    assert!(has_keyboard(&browser, browser_window));
    assert!(!has_keyboard(&files, files_window));
    assert_eq!(browser.keys_for(keys::A), [true, false]);
    assert!(files.keys_for(keys::A).is_empty());
}

#[test]
fn a_refused_or_cancelled_drag_keeps_focus_on_the_source_window() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut files = session.connect_as(ProbeIdentity::new("file-explorer", 1));
    let files_window = files.create_window(&mut session, "Files", (1200, 200), None);
    let files_id = session.window_id("Files");
    let (mut browser, browser_window) =
        session.open_window_as(ProbeIdentity::new("browser", 2), "Browser", (300, 800));
    let browser_id = session.window_id("Browser");
    session.raise("Browser");
    let files_rectangle = session.client_rectangle(files_id);
    let browser_rectangle = session.client_rectangle(browser_id);

    // Refused drop: target never accepts the offer.
    session.move_pointer(uncovered(files_rectangle, browser_rectangle));
    session.button(true);
    session.roundtrip(&mut files);
    let press = files
        .last_press()
        .expect("the press reached the file manager");
    files.start_drag(
        &mut session,
        files_window,
        press,
        b"file:///tmp/refused.txt\n",
    );
    session.move_pointer(uncovered(browser_rectangle, files_rectangle));
    session.roundtrip(&mut browser);
    assert_eq!(browser.state.data.drag_entered, Some(browser_window));
    session.button(false);
    session.key(keys::A, true);
    session.key(keys::A, false);
    session.roundtrip(&mut browser);
    session.roundtrip(&mut files);
    assert!(!browser.state.data.dropped);
    assert_eq!(session.runtime.wayland.focused_window, Some(files_id));
    assert_eq!(files.keys_for(keys::A), [true, false]);
    assert!(browser.keys_for(keys::A).is_empty());

    // Cancelled drop: target accepted the offer, then Escape cancelled the drag.
    session.move_pointer(uncovered(files_rectangle, browser_rectangle));
    session.button(true);
    session.roundtrip(&mut files);
    let press = files
        .last_press()
        .expect("the second press reached the file manager");
    files.start_drag(
        &mut session,
        files_window,
        press,
        b"file:///tmp/cancelled.txt\n",
    );
    session.move_pointer(uncovered(browser_rectangle, files_rectangle));
    session.roundtrip(&mut browser);
    browser.accept_drag(&mut session, 0);
    session.roundtrip(&mut files);
    session.key(keys::ESCAPE, true);
    session.key(keys::ESCAPE, false);
    session.button(false);
    session.key(keys::Q, true);
    session.key(keys::Q, false);
    session.roundtrip(&mut browser);
    session.roundtrip(&mut files);
    assert!(!browser.state.data.dropped);
    assert_eq!(session.runtime.wayland.focused_window, Some(files_id));
    assert_eq!(files.keys_for(keys::Q), [true, false]);
    assert!(browser.keys_for(keys::Q).is_empty());
}

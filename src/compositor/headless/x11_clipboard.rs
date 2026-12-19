//! The desktop's clipboard across display servers, end to end on a headless
//! session.
//!
//! A clipboard is the desktop's, not a display server's. A Wayland program
//! is offered the seat's selection when it gets the keyboard, but an X11
//! program pastes from the clipboard of the server it is connected to, and
//! every launch here has a server of its own: nothing a Wayland program
//! copies reaches those servers unless the broker carries it there, nothing
//! an X program copies leaves its server unless the broker takes it, and one
//! launch's server hears of another's copy only through the desktop. The rule
//! a read is answered under is the Wayland one on both sides: the copy is
//! readable by the application the person is working in and refused to the
//! one they are not, an X server standing for the one launch it was started
//! for.
//!
//! This is what the full VM layer's `protocols` case and the focused Mutator
//! layer's `interactive-exchange` case proved with `xclip` and the VM's
//! Wayland clipboard helper on the terminals' X servers. Here the programs
//! are the test's own — a Wayland probe and X programs on the servers the
//! broker gave two launches of the terminal stand-in — and every byte read
//! is compared exactly.

use super::launches::StandIn;
use super::probe::*;
use super::x_probe::{XEvent, XProbe};
use super::*;

/// PNG-prefixed binary bytes that no text conversion could produce.
fn picture() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((0..4096_u32).map(|index| u8::try_from(index % 251).expect("a byte")));
    bytes
}

/// What the X program copies: text in both scripts a keyboard might not
/// type.
const X_TEXT: &str = "X-to-wayland-Grüße-東京";
const X_UTF8: &str = "UTF8_STRING";
const WAYLAND_UTF8: &str = "text/plain;charset=utf-8";

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1600, 1000)])
            .x_servers()
            .application(StandIn::seedterm()),
    )
}

#[track_caller]
fn press_in(session: &mut HeadlessSession, title: &str) {
    session.raise(title);
    session.click_window_titled(title);
}

fn held_by_x_server(session: &HeadlessSession, display: u32) -> bool {
    let owner = session
        .runtime
        .wayland
        .clipboard_offer
        .as_ref()
        .and_then(|offer| offer.x11_owner);
    session.runtime.wayland.xwayland.iter().any(|instance| {
        instance.display_number == display
            && instance.xwm.as_ref().map(X11Wm::id).is_some()
            && instance.xwm.as_ref().map(X11Wm::id) == owner
    })
}

/// Waits until the selected backup forms are complete. While the source is
/// live, natural reads still reach it; only its death activates the backup.
#[track_caller]
fn preserved(session: &mut HeadlessSession, writer: &mut Probe) {
    session.wait_for_clipboard_backup(writer, "the desktop to hold the copy itself");
}

#[test]
fn the_clipboard_crosses_between_wayland_and_every_launchs_own_x_server() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_first_launch, mut first_terminal, first_display) =
        session.open_terminal_titled("First terminal");

    let (mut writer, _) = session.open_window("Clipboard writer", (300, 200));
    press_in(&mut session, "Clipboard writer");
    session.roundtrip(&mut writer);
    let press = writer.last_press().expect("the press reached the writer");
    let picture = picture();
    writer.set_selection(&mut session, press, "image/png", &picture);
    preserved(&mut session, &mut writer);

    press_in(&mut session, "First terminal");
    session.roundtrip(&mut first_terminal);
    let mut first_x = session.x_connect(first_display);
    first_x.wait_for_offered_clipboard(&mut session);
    let targets = first_x
        .paste(&mut session, "TARGETS", |session| {
            session.roundtrip(&mut writer)
        })
        .expect("the focused launch's server offers the desktop's clipboard");
    assert!(
        String::from_utf8_lossy(&targets)
            .lines()
            .any(|target| target == "image/png"),
        "the X server of the launch the person is working in does not offer the copied picture: \
         {targets:?}"
    );
    let served = first_x
        .paste(&mut session, "image/png", |session| {
            session.roundtrip(&mut writer)
        })
        .expect("the focused launch's X program may read the desktop's clipboard");
    assert_eq!(
        served, picture,
        "an X program read something else than the picture a Wayland program copied"
    );

    first_x.copy(&mut session, &[(X_UTF8, X_TEXT.as_bytes())]);
    session.x_wait(
        &mut first_x,
        "the X program's copy to become the desktop's clipboard",
        |session, _| held_by_x_server(session, first_display),
    );

    press_in(&mut session, "Clipboard writer");
    session.roundtrip(&mut writer);
    let pasted = writer.paste_as(&mut session, WAYLAND_UTF8, |session| first_x.sync(session));
    assert_eq!(
        String::from_utf8_lossy(&pasted),
        X_TEXT,
        "a Wayland program did not paste what the X program copied"
    );

    // Shell-drawn text fields have no seat or data device, so the generation asks the broker to
    // read the X selection on its behalf.
    session.tap(keys::LEFT_META);
    session.chord(&[keys::LEFT_CTRL], keys::V);
    let mut field = String::new();
    session.x_wait(
        &mut first_x,
        "the Start menu's field to fill with the X program's copy",
        |session, _| {
            field = start_menu_search_text(session);
            field == X_TEXT
        },
    );
    session.tap(keys::ESCAPE);

    // A second launch gets an isolated X server sharing nothing with the first, so the clipboard
    // reaches it only via the desktop.
    let (_second_launch, mut second_terminal, second_display) =
        session.open_terminal_titled("Second terminal");
    assert_ne!(
        second_display, first_display,
        "two launches share an X server"
    );
    press_in(&mut session, "Second terminal");
    session.roundtrip(&mut second_terminal);
    let mut second_x = session.x_connect(second_display);
    let crossed = second_x
        .paste(&mut session, X_UTF8, |session| first_x.sync(session))
        .expect("the focused second launch may read the desktop's clipboard");
    assert_eq!(
        String::from_utf8_lossy(&crossed),
        X_TEXT,
        "the second launch's X program did not read what the first launch's copied"
    );

    press_in(&mut session, "Clipboard writer");
    session.roundtrip(&mut writer);
    let press = writer.last_press().expect("the press reached the writer");
    writer.set_selection(&mut session, press, "image/png", b"\x89PNG\r\n\x1a\nagain");
    preserved(&mut session, &mut writer);
    // Establish that the first launch is offered this exact copy once the
    // person returns to it, before taking its focus away. An unavailable
    // representation or an obsolete selection must not stand in for the
    // authorization refusal below.
    press_in(&mut session, "First terminal");
    session.roundtrip(&mut first_terminal);
    session.x_wait(
        &mut first_x,
        "the first launch's server to be offered the new copy",
        |session, first_x| !first_x.holds_clipboard(session),
    );
    let available = first_x
        .paste(&mut session, "image/png", |session| {
            session.roundtrip(&mut writer)
        })
        .expect("the first launch can read the new copy while it has the keyboard");
    assert_eq!(available, b"\x89PNG\r\n\x1a\nagain");
    press_in(&mut session, "Second terminal");
    session.roundtrip(&mut second_terminal);
    let reachable = second_x
        .paste(&mut session, "image/png", |session| {
            session.roundtrip(&mut writer)
        })
        .expect("the launch the person is working in may read the desktop's clipboard");
    assert_eq!(reachable, b"\x89PNG\r\n\x1a\nagain");
    let refused = first_x.paste(&mut session, "image/png", |session| {
        session.roundtrip(&mut writer)
    });
    assert_eq!(
        refused, None,
        "an application nobody is working in read the desktop's clipboard"
    );
}

fn start_menu_search_text(session: &mut HeadlessSession) -> String {
    let inventory = session.inventory();
    let (_, node) = inventory.one("the Start menu's search field", |node| {
        node.role == "text_field" && node.label == "Search programs"
    });
    match &node.value {
        Some(WidgetValue::Text { text, .. }) => text.clone(),
        other => panic!("the search field publishes no text: {other:?}"),
    }
}

#[test]
fn x11_binary_offers_are_preserved_byte_for_byte_after_the_owner_exits() {
    seeddesk_test_seal::seal_test!();
    preserve_x11_offer_after_owner_exit(false, false, false);
}

#[test]
fn x11_mixed_text_and_image_offers_are_preserved_after_the_owner_exits() {
    seeddesk_test_seal::seal_test!();
    preserve_x11_offer_after_owner_exit(true, false, false);
}

#[test]
fn both_supported_image_formats_of_an_x11_offer_survive_the_owner_exiting() {
    seeddesk_test_seal::seal_test!();
    preserve_x11_offer_after_owner_exit(false, true, false);
}

#[test]
fn an_x11_image_offer_larger_than_the_incr_threshold_survives_the_owner_exiting() {
    seeddesk_test_seal::seal_test!();
    preserve_x11_offer_after_owner_exit(false, false, true);
}

/// Guards against the race where an exited X client is reported dead late by its server, causing
/// intermediate pastes to return empty; a silent connected owner verifies the broker serves its
/// preserved copy.
#[test]
fn a_preserved_x11_form_is_pasted_from_the_broker_s_copy_without_asking_the_owner() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Source terminal");
    press_in(&mut session, "Source terminal");
    session.roundtrip(&mut terminal);
    let mut owner = session.x_connect(display);
    let png = picture();
    owner.copy(&mut session, &[("image/png", png.as_slice())]);
    session.x_wait(
        &mut owner,
        "the X11 picture to be preserved",
        |session, _| session.runtime.wayland.clipboard_backup_ready(),
    );
    let (mut reader, _) = session.open_window("Reader", (300, 200));
    press_in(&mut session, "Reader");
    session.roundtrip(&mut reader);
    assert_eq!(
        reader.paste_as(&mut session, "image/png", |_| {}),
        png,
        "the picture comes from the broker while its owner says nothing"
    );
    drop(owner);
}

// Each case gets its own sealed process: its one harness clock belongs to
// the session directory and must outlive every generation that reads it.
fn preserve_x11_offer_after_owner_exit(text: bool, second_binary: bool, incremental: bool) {
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Source terminal");
    press_in(&mut session, "Source terminal");
    session.roundtrip(&mut terminal);
    let mut owner = session.x_connect(display);
    let mut png = picture();
    if incremental {
        png.extend((0..131_085).map(|n| (n % 251) as u8));
        owner.incr_chunk = 8192;
    }
    let binary = br#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="1" height="1"/></svg>"#;
    let mut offers = vec![("image/png", png.as_slice())];
    if text {
        offers.push((X_UTF8, X_TEXT.as_bytes()));
    }
    if second_binary {
        offers.push(("image/svg+xml", binary.as_slice()));
    }
    owner.copy(&mut session, &offers);
    session.x_wait(
        &mut owner,
        "every advertised X11 representation to be preserved",
        |session, _| session.runtime.wayland.clipboard_backup_ready(),
    );
    if incremental {
        assert!(owner.incr_requests > 0, "the fixture must really use INCR");
    }
    drop(owner);
    let (mut reader, _) = session.open_window("Reader", (300, 200));
    press_in(&mut session, "Reader");
    session.roundtrip(&mut reader);
    assert_eq!(reader.paste_as(&mut session, "image/png", |_| {}), png);
    if text {
        assert_eq!(
            reader.paste_as(&mut session, WAYLAND_UTF8, |_| {}),
            X_TEXT.as_bytes()
        );
    }
    if second_binary {
        assert_eq!(
            reader.paste_as(&mut session, "image/svg+xml", |_| {}),
            binary
        );
    }
}

#[test]
fn an_old_targets_reply_cannot_replace_a_new_x11_owners_pending_discovery() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Source terminal");
    press_in(&mut session, "Source terminal");
    session.roundtrip(&mut terminal);
    let mut old = session.x_connect(display);
    old.hold_targets = true;
    old.copy(&mut session, &[("image/png", b"old")]);
    session.x_wait(&mut old, "the first TARGETS request", |_, owner| {
        owner.pending_targets() > 0
    });
    let mut current = session.x_connect(display);
    current.hold_targets = true;
    current.copy(&mut session, &[("image/png", b"current\0\xff")]);
    session.x_wait(
        &mut current,
        "the replacement TARGETS request",
        |_, owner| owner.pending_targets() > 0,
    );
    current.send_stale_discovery(&old);
    current.sync(&mut session);
    assert!(
        !held_by_x_server(&session, display),
        "stale discovery must not publish an offer"
    );
    current.release_targets();
    session.x_wait(
        &mut current,
        "the current owner's actual binary offer to be preserved",
        |session, _| session.runtime.wayland.clipboard_backup_ready(),
    );
    drop(old);
    drop(current);
    let (mut reader, _) = session.open_window("Reader", (300, 200));
    press_in(&mut session, "Reader");
    session.roundtrip(&mut reader);
    assert_eq!(
        reader.paste_as(&mut session, "image/png", |_| {}),
        b"current\0\xff"
    );
}

#[test]
fn outgoing_incremental_pastes_apply_pipe_backpressure_until_the_requestor_acknowledges() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Streaming recipient");
    let (mut writer, _) = session.open_window("Streaming writer", (300, 200));
    press_in(&mut session, "Streaming writer");
    session.roundtrip(&mut writer);
    writer.withhold_copies();
    let press = writer.last_press().unwrap();
    writer.set_selection(&mut session, press, "application/octet-stream", b"stream");
    session.roundtrip(&mut writer);
    assert_eq!(
        writer.withheld_copies(),
        0,
        "private formats are read only for a deliberate paste"
    );
    let prior = writer.withheld_copies();
    press_in(&mut session, "Streaming recipient");
    session.roundtrip(&mut terminal);
    let mut requestor = session.x_connect(display);
    requestor.wait_for_offered_clipboard(&mut session);
    let window = requestor.start_incremental_paste(&mut session, "application/octet-stream");
    session.wait_for("the outgoing stream source", |s| {
        s.roundtrip(&mut writer);
        writer.withheld_copies() > prior
    });
    let source = writer.take_withheld_copy();
    let payload: Vec<_> = (0..(4 * 65536 + 19)).map(|i| (i % 251) as u8).collect();
    let mut offset = 0;
    let pump = |offset: &mut usize| {
        while *offset < payload.len() {
            match rustix::io::write(&source, &payload[*offset..]) {
                Ok(n) => *offset += n,
                Err(rustix::io::Errno::AGAIN) => return,
                other => panic!("source write: {other:?}"),
            }
        }
    };
    session.wait_for("the INCR announcement", |s| {
        pump(&mut offset);
        s.roundtrip(&mut writer);
        requestor.paste_property(s, window, false).1
    });
    pump(&mut offset);
    session.roundtrip(&mut writer);
    requestor.sync(&mut session);
    assert!(
        offset < payload.len(),
        "the unacknowledged recipient drained the entire producer"
    );
    assert_eq!(
        rustix::io::write(&source, &payload[offset..]),
        Err(rustix::io::Errno::AGAIN)
    );
    let (_, incr, _) = requestor.paste_property(&mut session, window, true);
    assert!(incr);
    let mut received = Vec::new();
    // Keep pumping without a thread. Closing the source is the explicit EOF.
    session.wait_for("the producer to finish writing", |session| {
        pump(&mut offset);
        session.roundtrip(&mut writer);
        let (exists, incr, bytes) = requestor.paste_property(session, window, true);
        if exists {
            assert!(!incr);
            received.extend(bytes);
        }
        offset == payload.len()
    });
    drop(source);
    session.wait_for("all payload bytes and the final empty property", |s| {
        s.roundtrip(&mut writer);
        let (exists, incr, bytes) = requestor.paste_property(s, window, true);
        if !exists {
            return false;
        }
        assert!(!incr);
        let done = bytes.is_empty();
        received.extend(bytes);
        done
    });
    assert_eq!(received, payload);
    requestor.destroy(&mut session, window);
}

#[test]
fn an_explicit_x11_clear_retires_backup_before_its_source_disconnects() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Clearing source");
    press_in(&mut session, "Clearing source");
    session.roundtrip(&mut terminal);
    let mut owner = session.x_connect(display);
    owner.copy(&mut session, &[("image/png", b"synthetic image")]);
    session.x_wait(&mut owner, "the source's completed backup", |session, _| {
        session.runtime.wayland.clipboard_backup_ready()
    });
    owner.clear_copy(&mut session);
    session.x_wait(&mut owner, "the explicit clear", |session, _| {
        session.runtime.wayland.clipboard_offer.is_none()
    });
    assert!(!session.runtime.wayland.clipboard_backup_ready());
    drop(owner);
    session.settle();
    assert!(session.runtime.wayland.clipboard_offer.is_none());
}

#[test]
fn a_background_x11_copy_retires_its_old_private_global_offer_without_taking_over() {
    seeddesk_test_seal::seal_test!();
    const PRIVATE: &str = "application/x-seeddesk-private-owner-fixture";
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Private X source");
    press_in(&mut session, "Private X source");
    session.roundtrip(&mut terminal);
    let mut owner = session.x_connect(display);
    owner.copy(&mut session, &[(PRIVATE, b"old private copy")]);
    session.x_wait(
        &mut owner,
        "the focused X source owns the global offer",
        |session, _| held_by_x_server(session, display),
    );
    assert!(!session.runtime.wayland.clipboard_backup_ready());
    let xwm = session
        .runtime
        .wayland
        .xwayland
        .iter()
        .find(|instance| instance.display_number == display)
        .unwrap()
        .xwm
        .as_ref()
        .unwrap()
        .id();
    let original_epoch = session.runtime.wayland.x11_selection_epoch(xwm);
    let (mut foreground, _) = session.open_window("Foreground recipient", (300, 200));
    press_in(&mut session, "Foreground recipient");
    session.roundtrip(&mut foreground);
    owner.copy(&mut session, &[(PRIVATE, b"new background copy")]);
    session.x_wait(
        &mut owner,
        "replacement retires only the old global X source",
        |session, _| {
            session.runtime.wayland.x11_selection_epoch(xwm) > original_epoch
                && session.runtime.wayland.clipboard_offer.is_none()
        },
    );
    session.roundtrip(&mut foreground);
    assert!(foreground.state.data.selection.is_none());
    assert!(
        owner.holds_clipboard(&mut session),
        "the refused background copy remains local to its X server"
    );
    assert!(!session.runtime.wayland.clipboard_backup_ready());
}

/// Caps X11 TARGETS at 1024 entries (leaving out excess entries past the limit) while keeping
/// duplicate-listed initial formats pasteable and the owner connected.
#[test]
fn an_x11_owner_listing_too_many_targets_keeps_the_formats_listed_first() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Source terminal");
    press_in(&mut session, "Source terminal");
    session.roundtrip(&mut terminal);
    let mut owner = session.x_connect(display);
    let png = picture();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#;
    let atoms = owner.intern_all(
        &mut session,
        &["TARGETS", X_UTF8, "image/png", "image/svg+xml"],
    );
    let [targets, utf8, png_atom, svg_atom] = atoms[..] else {
        unreachable!("four names were asked for")
    };
    let mut listed = vec![targets, utf8, png_atom, utf8, png_atom];
    // The server's predefined atoms, 1 to 68, none of them a media type.
    listed.extend((0..5000).map(|index| 1 + index % 68));
    listed.push(svg_atom);
    owner.listed_targets = Some(listed);
    owner.copy(
        &mut session,
        &[
            (X_UTF8, X_TEXT.as_bytes()),
            ("image/png", png.as_slice()),
            ("image/svg+xml", svg.as_slice()),
        ],
    );
    session.x_wait(&mut owner, "the X11 copy to be offered", |session, _| {
        held_by_x_server(session, display)
    });
    let offered = session
        .runtime
        .wayland
        .clipboard_offer
        .as_ref()
        .expect("the X11 copy is the desktop's clipboard")
        .mime_types
        .clone();
    assert!(
        offered.iter().any(|mime| mime == WAYLAND_UTF8)
            && offered.iter().any(|mime| mime == "image/png"),
        "the formats listed first are offered: {offered:?}"
    );
    assert!(
        !offered.iter().any(|mime| mime == "image/svg+xml"),
        "a format listed beyond the limit is not read: {offered:?}"
    );
    let (mut reader, _) = session.open_window("Reader", (300, 200));
    press_in(&mut session, "Reader");
    session.roundtrip(&mut reader);
    assert_eq!(
        reader.paste_as(&mut session, "image/png", |session| owner.sync(session)),
        png
    );
    assert_eq!(
        reader.paste_as(&mut session, WAYLAND_UTF8, |session| owner.sync(session)),
        X_TEXT.as_bytes()
    );
    assert!(
        owner.holds_clipboard(&mut session),
        "the owner keeps its clipboard"
    );
}

/// Multi-slice (>1 MiB) byte pattern encoding each 256 KiB slice index so skipped, duplicated, or
/// reordered slices alter the payload.
fn several_slices() -> Vec<u8> {
    (0..4 * 256 * 1024 + 4097)
        .map(|index: usize| ((index % 251) ^ ((index / (256 * 1024)) * 37)) as u8)
        .collect()
}

/// A form the desktop never preserves, so a paste of it is always read from
/// the live owner.
const PRIVATE_FORM: &str = "application/x-seeddesk-headless-large";

/// incr_chunk == 0 writes appended property pieces instead of INCR (like Wine/old Xlib).
fn large_x11_copy_arrives_whole(incr_chunk: usize) {
    large_x11_copy_arrives_whole_from(incr_chunk, |_| {});
}

fn large_x11_copy_arrives_whole_from(incr_chunk: usize, owner_shape: impl FnOnce(&mut XProbe)) {
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Source terminal");
    press_in(&mut session, "Source terminal");
    session.roundtrip(&mut terminal);
    let mut owner = session.x_connect(display);
    owner.incr_chunk = incr_chunk;
    owner_shape(&mut owner);
    let bytes = several_slices();
    owner.copy(
        &mut session,
        &[
            ("image/png", bytes.as_slice()),
            (PRIVATE_FORM, bytes.as_slice()),
        ],
    );
    session.x_wait(
        &mut owner,
        "the large X11 picture to be preserved",
        |session, _| session.runtime.wayland.clipboard_backup_ready(),
    );
    assert_eq!(
        owner.incr_requests > 0,
        incr_chunk > 0,
        "the fixture must use INCR exactly when asked to"
    );
    let (mut reader, _) = session.open_window("Reader", (300, 200));
    press_in(&mut session, "Reader");
    session.roundtrip(&mut reader);
    let pasted = reader.paste_as(&mut session, PRIVATE_FORM, |session| owner.sync(session));
    assert!(
        pasted == bytes,
        "the live owner's {} bytes arrive whole and in order, not {}",
        bytes.len(),
        pasted.len()
    );
    drop(owner);
    let preserved = reader.paste_as(&mut session, "image/png", |_| {});
    assert!(
        preserved == bytes,
        "the preserved {} bytes arrive whole and in order, not {}",
        bytes.len(),
        preserved.len()
    );
}

#[test]
fn a_large_x11_property_written_in_appended_pieces_arrives_whole_and_in_order() {
    seeddesk_test_seal::seal_test!();
    large_x11_copy_arrives_whole(0);
}

/// Each INCR chunk here is longer than one slice the desktop reads, so the
/// chunk is read in pieces before it is acknowledged.
#[test]
fn incr_chunks_longer_than_a_slice_arrive_whole_and_in_order() {
    seeddesk_test_seal::seal_test!();
    large_x11_copy_arrives_whole(300 * 1024);
}

/// xclip announces INCR with no size hint, where ICCCM asks for one. Its
/// large copies still arrive whole.
#[test]
fn an_incr_announcement_without_a_size_hint_still_arrives_whole() {
    seeddesk_test_seal::seal_test!();
    large_x11_copy_arrives_whole_from(300 * 1024, |owner| owner.incr_without_size_hint = true);
}

/// Offers Wayland clients only the first 1024 X11 target formats; leaves out TARGETS so it does not
/// consume one of those 1024 slots.
#[test]
fn an_x11_owner_listing_more_formats_than_a_wayland_source_may_offers_the_first_1024() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Source terminal");
    press_in(&mut session, "Source terminal");
    session.roundtrip(&mut terminal);
    let mut owner = session.x_connect(display);
    let formats = (0..1500)
        .map(|index| format!("application/x-seeddesk-format-{index}"))
        .collect::<Vec<_>>();
    let mut names = vec![X_UTF8];
    names.extend(formats.iter().map(String::as_str));
    owner.listed_targets = Some(owner.intern_all(&mut session, &names));
    owner.copy(&mut session, &[(X_UTF8, X_TEXT.as_bytes())]);
    session.x_wait(&mut owner, "the X11 copy to be offered", |session, _| {
        held_by_x_server(session, display)
    });
    let (mut reader, _) = session.open_window("Reader", (300, 200));
    press_in(&mut session, "Reader");
    session.roundtrip(&mut reader);
    let (_, offered) = reader
        .state
        .data
        .selection
        .clone()
        .expect("the X11 copy is offered to the focused program");
    let expected = std::iter::once(WAYLAND_UTF8)
        .chain(formats.iter().map(String::as_str).take(1023))
        .collect::<Vec<_>>();
    assert!(
        offered == expected,
        "the receiver is offered the first 1024 names as listed, not {} of them",
        offered.len()
    );
    assert_eq!(
        reader.paste_as(&mut session, WAYLAND_UTF8, |session| owner.sync(session)),
        X_TEXT.as_bytes()
    );
}

pub(super) fn xwm_on(session: &HeadlessSession, display: u32) -> &X11Wm {
    session
        .runtime
        .wayland
        .xwayland
        .iter()
        .find(|instance| instance.display_number == display)
        .and_then(|instance| instance.xwm.as_ref())
        .expect("the launch's X server has a window manager")
}

/// X allows 60000-byte target names that exceed Wayland's message limit; omitting the oversized
/// name keeps other formats pasteable and the client connected.
#[test]
fn an_x11_target_name_too_long_for_a_wayland_message_is_not_offered() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Source terminal");
    press_in(&mut session, "Source terminal");
    session.roundtrip(&mut terminal);
    let mut owner = session.x_connect(display);
    let long = format!("application/x-{}", "n".repeat(60_000));
    let png = picture();
    owner.listed_targets = Some(owner.intern_all(
        &mut session,
        &["TARGETS", X_UTF8, long.as_str(), "image/png"],
    ));
    owner.copy(
        &mut session,
        &[
            (X_UTF8, X_TEXT.as_bytes()),
            (long.as_str(), b"never offered"),
            ("image/png", png.as_slice()),
        ],
    );
    session.x_wait(&mut owner, "the X11 copy to be offered", |session, _| {
        held_by_x_server(session, display)
    });
    let (mut reader, _) = session.open_window("Reader", (300, 200));
    press_in(&mut session, "Reader");
    session.roundtrip(&mut reader);
    let (_, offered) = reader
        .state
        .data
        .selection
        .clone()
        .expect("the X11 copy is offered to the focused program");
    assert!(
        offered.iter().any(|mime| mime == WAYLAND_UTF8)
            && offered.iter().any(|mime| mime == "image/png"),
        "the owner's other formats are offered: {offered:?}"
    );
    assert!(
        offered.iter().all(|mime| mime.len() <= 1024),
        "a name too long for one Wayland message is offered"
    );
    assert_eq!(
        reader.paste_as(&mut session, "image/png", |session| owner.sync(session)),
        png
    );
    assert_eq!(
        reader.paste_as(&mut session, WAYLAND_UTF8, |session| owner.sync(session)),
        X_TEXT.as_bytes()
    );
    assert!(owner.holds_clipboard(&mut session));
}

/// An INCR announcement larger than a single desktop read cannot be deleted, which would deadlock
/// owner and desktop; aborting the read drops the requestor window while preserving the clipboard
/// for subsequent pastes.
#[test]
fn an_oversized_incr_announcement_ends_the_paste_and_the_next_paste_works() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Source terminal");
    press_in(&mut session, "Source terminal");
    session.roundtrip(&mut terminal);
    let mut owner = session.x_connect(display);
    let bytes = b"the second answer".as_slice();
    owner.copy(&mut session, &[(PRIVATE_FORM, bytes)]);
    session.x_wait(&mut owner, "the X11 copy to be offered", |session, _| {
        held_by_x_server(session, display)
    });
    let (mut reader, _) = session.open_window("Reader", (300, 200));
    press_in(&mut session, "Reader");
    session.roundtrip(&mut reader);
    owner.oversized_incr = true;
    let abandoned = reader.paste_as(&mut session, PRIVATE_FORM, |session| owner.sync(session));
    assert!(abandoned.is_empty(), "the abandoned paste ends empty");
    assert_eq!(owner.data_requestors.len(), 1, "the owner was asked once");
    let requestors = owner.data_requestors.clone();
    assert_eq!(
        owner.existing_windows(&mut session, &requestors),
        0,
        "the abandoned transfer's requestor window is destroyed"
    );
    assert_eq!(xwm_on(&session, display).incoming_selection_transfers(), 0);
    assert!(owner.holds_clipboard(&mut session));
    owner.oversized_incr = false;
    assert_eq!(
        reader.paste_as(&mut session, PRIVATE_FORM, |session| owner.sync(session)),
        bytes
    );
}

/// Caps pending clipboard reads from a silent X11 owner at 16 (each with a pipe and requestor
/// window), evicting the oldest so later pastes work once the owner responds.
#[test]
fn an_x11_owner_that_never_answers_leaves_a_bounded_number_of_reads() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Source terminal");
    let (mut reader, _) = session.open_window("Reader", (300, 200));
    let mut owner = session.x_connect(display);
    owner.silent = true;
    // A form the desktop does not keep, so every read is one the reader
    // asked for.
    let bytes = b"answered at last".as_slice();
    let mut waiting = Vec::new();
    for _ in 0..8 {
        press_in(&mut session, "Source terminal");
        session.roundtrip(&mut terminal);
        let revision = session.runtime.wayland.clipboard_revision;
        owner.copy(&mut session, &[(PRIVATE_FORM, bytes)]);
        session.x_wait(
            &mut owner,
            "the copy to become the desktop's clipboard",
            |session, _| {
                session.runtime.wayland.clipboard_revision > revision
                    && held_by_x_server(session, display)
            },
        );
        press_in(&mut session, "Reader");
        session.roundtrip(&mut reader);
        for _ in 0..3 {
            let asked = owner.data_requestors.len();
            waiting.push(reader.begin_paste(&mut session, PRIVATE_FORM));
            session.x_wait(&mut owner, "the owner to be asked", |_, owner| {
                owner.data_requestors.len() > asked
            });
            assert!(xwm_on(&session, display).incoming_selection_transfers() <= 16);
        }
    }
    let requestors = owner.data_requestors.clone();
    assert_eq!(requestors.len(), 24, "every paste asked the owner once");
    assert_eq!(
        xwm_on(&session, display).incoming_selection_transfers(),
        16,
        "the newest reads are kept, up to the bound"
    );
    assert_eq!(
        owner.existing_windows(&mut session, &requestors),
        16,
        "every read given up has its requestor window destroyed"
    );
    drop(waiting);
    owner.silent = false;
    assert_eq!(
        reader.paste_as(&mut session, PRIVATE_FORM, |session| owner.sync(session)),
        bytes
    );
    assert_eq!(
        xwm_on(&session, display).incoming_selection_transfers(),
        0,
        "the reads whose reader gave up are forgotten"
    );
    assert!(owner.holds_clipboard(&mut session));
}

fn write_available(source: &std::fs::File, bytes: &[u8], written: &mut usize) {
    while *written < bytes.len() {
        match rustix::io::write(source, &bytes[*written..]) {
            Ok(n) => *written += n,
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::PIPE) => return,
            Err(error) => panic!("the copy's writer failed: {error}"),
        }
    }
}

/// Non-blocking check whether the broker closed the read end; both the WM transfer and its event
/// source hold that fd, so it closes only once both are gone.
fn reader_closed(source: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    let mut descriptor = libc::pollfd {
        fd: source.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    // SAFETY: one live descriptor and a zero timeout.
    let ready = unsafe { libc::poll(&mut descriptor, 1, 0) } > 0;
    ready && descriptor.revents & (libc::POLLERR | libc::POLLHUP) != 0
}

fn assert_reader_closed(source: &std::fs::File, what: &str) {
    assert!(reader_closed(source), "{what}: the pipe still has a reader");
    assert_eq!(
        rustix::io::write(source, &[0]),
        Err(rustix::io::Errno::PIPE),
        "{what}: the writer could still write"
    );
}

fn large_copy_asked_by_x() -> (HeadlessSession, Probe, Probe, XProbe, u32) {
    let mut session = start();
    let (_, mut terminal, display) = session.open_terminal_titled("Requesting terminal");
    let (mut writer, _) = session.open_window("Large writer", (300, 200));
    press_in(&mut session, "Large writer");
    session.roundtrip(&mut writer);
    writer.withhold_copies();
    let press = writer.last_press().expect("the press reached the writer");
    writer.set_selection(&mut session, press, PRIVATE_FORM, b"withheld");
    press_in(&mut session, "Requesting terminal");
    session.roundtrip(&mut terminal);
    let mut requestor = session.x_connect(display);
    requestor.wait_for_offered_clipboard(&mut session);
    (session, writer, terminal, requestor, display)
}

fn asked_copy(session: &mut HeadlessSession, writer: &mut Probe) -> std::fs::File {
    session.wait_for("the writer to be asked for its copy", |session| {
        session.roundtrip(writer);
        writer.withheld_copies() > 0
    });
    writer.take_withheld_copy()
}

/// Caps unacknowledged outgoing INCR transfers at 16, evicting transfers with finished writers
/// before older active ones while keeping the retained transfer streamable.
#[test]
fn an_x_requestor_that_never_acknowledges_leaves_a_bounded_number_of_transfers() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut writer, mut terminal, mut requestor, display) = large_copy_asked_by_x();
    // Exactly one INCR chunk, which the window manager announces with INCR
    // and then holds until the requestor acknowledges it.
    let chunk: Vec<_> = (0..65536_u32).map(|i| (i % 251) as u8).collect();
    let mut windows = Vec::new();
    let mut still_writing = None;
    for _ in 0..24 {
        let window = requestor.start_incremental_paste(&mut session, PRIVATE_FORM);
        let source = asked_copy(&mut session, &mut writer);
        let mut written = 0;
        session.wait_for("the INCR announcement", |session| {
            write_available(&source, &chunk, &mut written);
            session.roundtrip(&mut writer);
            requestor.paste_property(session, window, false).1
        });
        assert!(xwm_on(&session, display).outgoing_selection_transfers() <= 16);
        if windows.is_empty() {
            still_writing = Some(source);
        }
        windows.push(window);
    }
    assert_eq!(
        xwm_on(&session, display).outgoing_selection_transfers(),
        16,
        "the transfers are kept up to the bound"
    );
    assert!(
        requestor.paste_property(&mut session, windows[1], false).1,
        "a transfer given up left its requestor's property alone"
    );

    let (_, incr, _) = requestor.paste_property(&mut session, windows[0], true);
    assert!(incr);
    let mut received = Vec::new();
    session.wait_for("the kept transfer's first chunk", |session| {
        session.roundtrip(&mut writer);
        let (exists, incr, bytes) = requestor.paste_property(session, windows[0], false);
        received = bytes;
        exists && !incr
    });
    assert_eq!(received, chunk);
    drop(still_writing);

    press_in(&mut session, "Large writer");
    session.roundtrip(&mut writer);
    writer.answer_withheld_copies();
    let press = writer.last_press().expect("the press reached the writer");
    writer.set_selection(&mut session, press, PRIVATE_FORM, b"pasted after");
    press_in(&mut session, "Requesting terminal");
    session.roundtrip(&mut terminal);
    assert_eq!(
        requestor.paste(&mut session, PRIVATE_FORM, |session| session
            .roundtrip(&mut writer)),
        Some(b"pasted after".to_vec()),
        "a paste after the stalled transfers did not work"
    );
    assert!(session.broker_running());
}

/// The WM learns a nested child requestor window was destroyed only when writing the INCR
/// announcement fails; verifies the transfer is discarded cleanly.
#[test]
fn a_transfer_to_a_requestor_window_that_is_gone_is_forgotten() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut writer, _terminal, mut requestor, display) = large_copy_asked_by_x();
    let window = requestor.start_incremental_paste_inside(&mut session, PRIVATE_FORM);
    let source = asked_copy(&mut session, &mut writer);
    assert_eq!(xwm_on(&session, display).outgoing_selection_transfers(), 1);
    assert!(!reader_closed(&source), "the transfer reads its pipe");
    requestor.destroy(&mut session, window);
    let chunk = vec![0_u8; 65536];
    let mut written = 0;
    session.wait_for(
        "the transfer to the window that is gone to be forgotten",
        |session| {
            write_available(&source, &chunk, &mut written);
            session.roundtrip(&mut writer);
            xwm_on(session, display).outgoing_selection_transfers() == 0
        },
    );
    assert_reader_closed(&source, "the transfer to the window that is gone");
    assert!(session.broker_running());
}

/// Evicting the oldest of 17 active INCR transfers closes its writer pipe immediately (preventing
/// writer hang) and ignores any late requestor acknowledgement.
#[test]
fn a_transfer_given_up_while_its_writer_still_writes_closes_its_pipe_and_ignores_a_late_acknowledgement(
) {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut writer, _terminal, mut requestor, display) = large_copy_asked_by_x();
    let chunk: Vec<_> = (0..65536_u32).map(|i| (i % 251) as u8).collect();
    let mut windows = Vec::new();
    let mut sources = Vec::new();
    for _ in 0..17 {
        let window = requestor.start_incremental_paste(&mut session, PRIVATE_FORM);
        let source = asked_copy(&mut session, &mut writer);
        let mut written = 0;
        session.wait_for("the INCR announcement", |session| {
            write_available(&source, &chunk, &mut written);
            session.roundtrip(&mut writer);
            requestor.paste_property(session, window, false).1
        });
        windows.push(window);
        sources.push(source);
        if sources.len() == 16 {
            assert!(
                sources.iter().all(|source| !reader_closed(source)),
                "every transfer up to the bound reads its pipe"
            );
        }
    }
    assert_eq!(xwm_on(&session, display).outgoing_selection_transfers(), 16);
    assert_reader_closed(&sources[0], "the oldest transfer, given up");
    assert!(
        sources[1..].iter().all(|source| !reader_closed(source)),
        "the transfers kept still read their pipes"
    );

    // The given-up requestor acknowledges its announcement, then a kept one
    // acknowledges its own. The window manager hears both in that order, so
    // once the kept requestor has its chunk the late acknowledgement has
    // been handled too.
    let (exists, incr, _) = requestor.paste_property(&mut session, windows[0], true);
    assert!(exists && incr, "the announcement was left to its requestor");
    let (_, incr, _) = requestor.paste_property(&mut session, windows[1], true);
    assert!(incr);
    let mut received = Vec::new();
    session.wait_for("the kept transfer's first chunk", |session| {
        session.roundtrip(&mut writer);
        let (exists, incr, bytes) = requestor.paste_property(session, windows[1], false);
        received = bytes;
        exists && !incr
    });
    assert_eq!(received, chunk);
    assert!(
        !requestor.paste_property(&mut session, windows[0], false).0,
        "the late acknowledgement had a chunk written to its window"
    );
    assert_eq!(
        xwm_on(&session, display).outgoing_selection_transfers(),
        16,
        "the late acknowledgement brought its transfer back"
    );
    assert_reader_closed(&sources[0], "the given-up transfer, acknowledged late");
    assert!(session.broker_running());
}

/// An X server belonging to a launch the person is not working in sees no
/// clipboard owner takeovers while another launch copies repeatedly; once the
/// person works in that launch, its window manager takes the clipboard once
/// with the latest copy.
#[test]
fn a_background_x_server_sees_no_clipboard_takeover_until_its_launch_is_worked_in() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_launch, mut terminal, display) = session.open_terminal_titled("Background terminal");
    let (mut writer, _) = session.open_window("Clipboard writer", (300, 200));
    let mut probe = session.x_connect(display);
    probe.watch_clipboard_owner(&mut session);
    let mark = probe.mark();

    press_in(&mut session, "Clipboard writer");
    session.roundtrip(&mut writer);
    let press = writer.last_press().expect("the press reached the writer");
    writer.set_selection(&mut session, press, "text/plain", b"first copy");
    preserved(&mut session, &mut writer);

    press_in(&mut session, "Clipboard writer");
    session.roundtrip(&mut writer);
    let press = writer.last_press().expect("the press reached the writer");
    writer.set_selection(&mut session, press, "text/plain", b"second copy");
    preserved(&mut session, &mut writer);

    press_in(&mut session, "Clipboard writer");
    session.roundtrip(&mut writer);
    let press = writer.last_press().expect("the press reached the writer");
    writer.set_selection_types(
        &mut session,
        press,
        &["text/plain", "text/html"],
        b"<b>third</b>",
    );
    preserved(&mut session, &mut writer);

    press_in(&mut session, "Background terminal");
    session.roundtrip(&mut terminal);
    probe.wait_for_offered_form(&mut session, "text/html");
    let owner_changes = probe
        .since(mark)
        .iter()
        .filter(|event| matches!(event, XEvent::ClipboardOwnerChanged { .. }))
        .count();
    assert_eq!(
        owner_changes, 1,
        "a background X server saw {owner_changes} clipboard owner changes instead of one on focus"
    );
}

/// When an X client in a background launch puts its own newer copy on its own
/// server, returning to that launch alone does not overwrite that local copy
/// with an older desktop copy; only a later clipboard change takes the server's
/// clipboard.
#[test]
fn a_background_x_copy_is_not_replaced_by_an_older_desktop_copy_on_focus() {
    seeddesk_test_seal::seal_test!();
    const LOCAL_FORM: &str = "application/x-seeddesk-local-background";
    let mut session = start();
    let (_launch, mut terminal, display) = session.open_terminal_titled("Background terminal");
    let (mut writer, _) = session.open_window("Clipboard writer", (300, 200));
    let mut probe = session.x_connect(display);
    probe.watch_clipboard_owner(&mut session);

    press_in(&mut session, "Clipboard writer");
    session.roundtrip(&mut writer);
    let press = writer.last_press().expect("the press reached the writer");
    writer.set_selection(&mut session, press, "text/plain", b"older desktop copy");
    preserved(&mut session, &mut writer);

    // A client on the background launch's server makes its own local copy.
    // Once the broker records its formats, the refusal branch has run.
    probe.copy(&mut session, &[(LOCAL_FORM, b"local background copy")]);
    session.wait_for(
        "the broker to record and refuse the background X copy",
        |session| {
            probe.sync(session);
            xwm_on(session, display)
                .selection_targets(smithay::wayland::selection::SelectionTarget::Clipboard)
                .any(|target| target == LOCAL_FORM)
        },
    );
    probe.sync(&mut session);
    let mark = probe.mark();

    // Working in that launch alone must not overwrite its newer local copy;
    // only the later copy inside that launch's Wayland window triggers one
    // manager takeover.
    press_in(&mut session, "Background terminal");
    session.roundtrip(&mut terminal);
    let press = terminal
        .last_press()
        .expect("the press reached the terminal");
    terminal.set_selection_types(
        &mut session,
        press,
        &["text/plain", "text/html"],
        b"<b>in-launch copy</b>",
    );
    probe.wait_for_offered_form(&mut session, "text/html");
    let owner_changes = probe
        .since(mark)
        .iter()
        .filter(|event| matches!(event, XEvent::ClipboardOwnerChanged { .. }))
        .count();
    assert_eq!(
        owner_changes, 1,
        "focusing after a background X copy caused {owner_changes} owner changes instead of one"
    );
}

//! Joined resource/reducer regressions after authenticated admission. The bus
//! fixture boundary is explicit; real Wayland sources/offers and descriptors
//! exercise production receive interception, cleanup and no-retry behavior.
use super::{probe::*, *};
use crate::desktop_protocol::{TransferMediationEnd, TransferMediationRule};
use ::wayland_client::Proxy as _;
use smithay::{
    reexports::wayland_server::protocol::wl_data_offer::WlDataOffer,
    wayland::selection::SelectionOffer,
};

const MIME: &str = "application/x-seeddesk-receive-fixture";

fn source_and_recipient(session: &mut HeadlessSession) -> (Probe, Probe) {
    let (mut source, _) = session.open_window("Receive source", (300, 200));
    let serial = session.focus_window(&mut source, "Receive source");
    source.set_selection(session, serial, MIME, b"old-key");
    let (mut recipient, _) = session.open_window("Receive recipient", (300, 200));
    session.raise_and_click(&mut recipient, "Receive recipient");
    (source, recipient)
}

fn queue_real_selection(session: &mut HeadlessSession, recipient: &Probe) -> OwnedFd {
    let client_offer = &recipient.state.data.selection.as_ref().unwrap().0;
    let window = session.window_id("Receive recipient");
    let surface = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == window)
        .unwrap()
        .shell
        .surface()
        .unwrap();
    let offer = surface
        .client()
        .unwrap()
        .object_from_protocol_id::<WlDataOffer>(
            &session.runtime.wayland.display_handle,
            client_offer.id().protocol_id(),
        )
        .unwrap();
    let source = session
        .runtime
        .wayland
        .clipboard_client_source
        .clone()
        .unwrap();
    let (reader, writer) = clipboard_pipe().unwrap();
    session.runtime.wayland.queue_selection_receive(
        source,
        SelectionOffer::DataDevice(offer),
        MIME.into(),
        writer,
    );
    reader
}

#[test]
fn generic_end_retires_real_receive_resources_once_without_recursion() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut source, recipient) = source_and_recipient(&mut session);
    let destination = queue_real_selection(&mut session, &recipient);
    let (request, key, cancelled) = session.runtime.fixture_admit_pending_selection();
    session.roundtrip(&mut source);
    let mut read = Vec::new();
    File::from(key).read_to_end(&mut read).unwrap();
    assert_eq!(read, b"old-key");
    assert!(session.runtime.fixture_has_transfer_resources(request));
    assert!(session
        .runtime
        .transfer_mediations
        .requests()
        .contains(&request));
    session
        .runtime
        .end_transfer_mediation(request, TransferMediationEnd::HelperClosed);
    session
        .runtime
        .end_transfer_mediation(request, TransferMediationEnd::SourceGone);
    assert!(cancelled.is_raised());
    assert!(!session.runtime.fixture_has_transfer_resources(request));
    assert!(!session
        .runtime
        .transfer_mediations
        .requests()
        .contains(&request));
    let mut delivered = Vec::new();
    File::from(destination).read_to_end(&mut delivered).unwrap();
    assert!(
        delivered.is_empty(),
        "retirement closes the one unserved recipient FD"
    );
    assert_eq!(source.state.data.source_requests, [MIME]);
}

#[test]
fn consumed_old_offer_cannot_be_read_after_new_copy_and_policy_removal() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut source, mut recipient) = source_and_recipient(&mut session);
    let old_offer = recipient.state.data.selection.as_ref().unwrap().0.clone();
    let old_source = session
        .runtime
        .wayland
        .clipboard_client_source
        .clone()
        .unwrap();
    let destination = queue_real_selection(&mut session, &recipient);
    session
        .runtime
        .wayland
        .desktop
        .manifest
        .policy
        .transfer_mediations
        .push(TransferMediationRule {
            mime_type: MIME.into(),
            input_max_bytes: 64,
            output_max_bytes: 64,
        });
    let (request, key, _) = session.runtime.fixture_admit_pending_selection();
    session.roundtrip(&mut source);
    let mut read = Vec::new();
    File::from(key).read_to_end(&mut read).unwrap();
    assert_eq!(read, b"old-key");
    session
        .runtime
        .end_transfer_mediation(request, TransferMediationEnd::GenerationReplaced);
    drop(destination);
    session.raise_and_click(&mut source, "Receive source");
    let serial = source.last_press().unwrap();
    source.set_selection(&mut session, serial, MIME, b"new-key");
    session
        .runtime
        .wayland
        .desktop
        .manifest
        .policy
        .transfer_mediations
        .clear();
    session.runtime.maintain_transfer_receives();
    session.raise_and_click(&mut recipient, "Receive recipient");
    assert!(
        old_source.is_alive(),
        "cancelled source is deliberately retained by this client"
    );
    let (reader, writer) = clipboard_pipe().unwrap();
    old_offer.receive(MIME.into(), writer.as_fd());
    drop(writer);
    session.roundtrip(&mut recipient);
    session.roundtrip(&mut source);
    let mut retried = Vec::new();
    File::from(reader).read_to_end(&mut retried).unwrap();
    assert!(
        retried.is_empty(),
        "old consumed offer gained raw fallback authority"
    );
    assert_eq!(source.state.data.source_requests, [MIME]);
    assert_eq!(
        recipient.paste_as(&mut session, MIME, |session| session.roundtrip(&mut source)),
        b"new-key"
    );
    assert_eq!(
        source.state.data.source_requests,
        [MIME, MIME],
        "only the distinct newer offer remains readable"
    );
}

#[test]
fn waiting_transfer_survives_local_only_card_and_completes_while_lock_screen_ends_it() {
    seeddesk_test_seal::seal_test!();
    use crate::compositor::service_principals::LiveFixture;
    use crate::desktop_protocol::{TransferBytes, TransferMediationResult};

    let mut session = HeadlessSession::start_default();
    let (mut source, recipient) = source_and_recipient(&mut session);
    let source_bus = LiveFixture::new();
    let recipient_bus = LiveFixture::new();

    // Register a mediation rule so we can also prove new admission is refused
    // while `local_only` is raised.
    session
        .runtime
        .wayland
        .desktop
        .manifest
        .policy
        .transfer_mediations
        .push(TransferMediationRule {
            mime_type: MIME.into(),
            input_max_bytes: 64,
            output_max_bytes: 64,
        });

    let destination = queue_real_selection(&mut session, &recipient);
    let (request, key, cancelled) = session.runtime.fixture_admit_pending_selection_with_pins(
        source_bus.proof.clone(),
        recipient_bus.proof.clone(),
    );
    session.roundtrip(&mut source);
    let mut read = Vec::new();
    File::from(key).read_to_end(&mut read).unwrap();
    assert_eq!(read, b"old-key");

    // Transition the admitted transfer into Phase::Preparing (waiting on the
    // desktop's protected question card).
    assert!(session
        .runtime
        .transfer_mediations
        .requested(request, TransferBytes::new(read).unwrap())
        .is_some());

    // Raise local_only (as the protected question card does). The waiting
    // transfer must survive, while a brand-new admission is still refused.
    session.runtime.wayland.input_access.local_only = true;
    session.runtime.maintain_transfer_mediations();
    session.runtime.maintain_transfer_receives();
    assert!(
        session
            .runtime
            .transfer_mediations
            .requests()
            .contains(&request),
        "already-admitted transfer in Phase::Preparing survives local_only"
    );
    assert!(!cancelled.is_raised());
    assert!(session.runtime.fixture_has_transfer_resources(request));

    let source_inst = DesktopApplicationInstance::Launch { serial: 901 };
    let recipient_inst = DesktopApplicationInstance::Launch { serial: 902 };
    session
        .runtime
        .service_principal_relays
        .install_test_bus_endpoint(source_inst, source_bus.proof.clone());
    session
        .runtime
        .service_principal_relays
        .install_test_bus_endpoint(recipient_inst, recipient_bus.proof.clone());
    assert!(matches!(
        session.runtime.admit_transfer_mediation(
            MIME,
            Some(("source-app".into(), source_inst)),
            Some(("recipient-app".into(), recipient_inst)),
        ),
        crate::compositor::transfer_mediation::TransferMediationAdmission::Refused
    ));

    // Answering Allow while local_only is still raised delivers the translated
    // payload to the waiting recipient.
    session.runtime.complete_transfer_mediation(
        request,
        TransferMediationResult::Prepared {
            bytes: TransferBytes::new(b"allowed-key".to_vec()).unwrap(),
        },
    );
    let mut delivered = Vec::new();
    File::from(destination).read_to_end(&mut delivered).unwrap();
    assert_eq!(delivered, b"allowed-key");
    session.runtime.wayland.input_access.local_only = false;

    // Second half: another waiting transfer in Phase::Preparing survives
    // local_only, then ends immediately when the lock screen activates.
    let second_destination = queue_real_selection(&mut session, &recipient);
    let (second_request, second_key, second_cancelled) =
        session.runtime.fixture_admit_pending_selection_with_pins(
            source_bus.proof.clone(),
            recipient_bus.proof.clone(),
        );
    session.roundtrip(&mut source);
    let mut second_read = Vec::new();
    File::from(second_key)
        .read_to_end(&mut second_read)
        .unwrap();
    assert_eq!(second_read, b"old-key");
    assert!(session
        .runtime
        .transfer_mediations
        .requested(second_request, TransferBytes::new(second_read).unwrap())
        .is_some());

    session.runtime.wayland.input_access.local_only = true;
    session.runtime.maintain_transfer_mediations();
    assert!(session
        .runtime
        .transfer_mediations
        .requests()
        .contains(&second_request));

    session.runtime.wayland.desktop_appearance.lock_screen = true;
    session.runtime.maintain_transfer_mediations();
    session.runtime.maintain_transfer_receives();
    assert!(
        !session
            .runtime
            .transfer_mediations
            .requests()
            .contains(&second_request),
        "lock screen ends a waiting transfer immediately"
    );
    assert!(second_cancelled.is_raised());
    assert!(!session
        .runtime
        .fixture_has_transfer_resources(second_request));
    let mut second_delivered = Vec::new();
    File::from(second_destination)
        .read_to_end(&mut second_delivered)
        .unwrap();
    assert!(
        second_delivered.is_empty(),
        "lock screen closes the unserved recipient pipe with no bytes"
    );
}

#[test]
fn mediated_drag_holds_hover_receive_until_drop_and_discards_without_drop() {
    seeddesk_test_seal::seal_test!();
    use crate::compositor::service_principals::LiveFixture;
    use ::wayland_client::protocol::wl_data_device_manager::DndAction;

    const DRAG_MIME: &str = "text/uri-list";
    let mut session = HeadlessSession::start_default();
    let source_bus = LiveFixture::new();
    let recipient_bus = LiveFixture::new();
    let source_inst = DesktopApplicationInstance::Launch { serial: 301 };
    let recipient_inst = DesktopApplicationInstance::Launch { serial: 302 };
    session
        .runtime
        .service_principal_relays
        .install_test_bus_endpoint(source_inst, source_bus.proof.clone());
    session
        .runtime
        .service_principal_relays
        .install_test_bus_endpoint(recipient_inst, recipient_bus.proof.clone());

    let mut source = session.connect_as(ProbeIdentity::new("drag-source", 301));
    let sw = source.create_window(&mut session, "Drag source", (800, 300), None);
    let source_id = session.window_id("Drag source");
    let mut target = session.connect_as(ProbeIdentity::new("drag-target", 302));
    let _tw = target.create_window(&mut session, "Drag target", (300, 800), None);
    session.raise("Drag target");
    let target_id = session.window_id("Drag target");

    let sr = session.client_rectangle(source_id);
    let tr = session.client_rectangle(target_id);
    let contains = |rect: Rect, p: crate::model::Point| {
        p.x >= f64::from(rect.x)
            && p.x < f64::from(rect.x + rect.width)
            && p.y >= f64::from(rect.y)
            && p.y < f64::from(rect.y + rect.height)
    };
    let uncovered = |below: Rect, above: Rect| {
        let inset = 24.0;
        let (left, top) = (f64::from(below.x) + inset, f64::from(below.y) + inset);
        let right = f64::from(below.x + below.width) - inset;
        let bottom = f64::from(below.y + below.height) - inset;
        [(left, top), (right, top), (left, bottom), (right, bottom)]
            .into_iter()
            .map(|(x, y)| crate::model::Point { x, y })
            .find(|p| !contains(above, *p))
            .expect("uncovered corner")
    };
    let in_source = uncovered(sr, tr);
    let in_target = uncovered(tr, sr);
    let outside = crate::model::Point { x: 4.0, y: 4.0 };

    session
        .runtime
        .wayland
        .desktop
        .manifest
        .policy
        .transfer_mediations
        .push(TransferMediationRule {
            mime_type: DRAG_MIME.into(),
            input_max_bytes: 256,
            output_max_bytes: 256,
        });

    // 1. Hover over target and try to receive the mediated drag MIME before drop.
    session.move_pointer(in_source);
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    source.start_drag_actions(
        &mut session,
        sw,
        press,
        b"file:///hover-only\n",
        DndAction::Copy,
    );
    session.move_pointer(in_target);
    session.roundtrip(&mut target);
    let hover_offer = target.state.data.drag_offer.as_ref().unwrap().0.clone();
    hover_offer.set_actions(DndAction::Copy, DndAction::Copy);
    hover_offer.accept(0, Some(DRAG_MIME.into()));
    let (hover_reader, hover_writer) = clipboard_pipe().unwrap();
    hover_offer.receive(DRAG_MIME.into(), hover_writer.as_fd());
    drop(hover_writer);
    session.roundtrip(&mut target);
    session.runtime.drain_pending_transfer_receives();
    session.roundtrip(&mut source);

    assert!(
        source.state.data.source_requests.is_empty(),
        "hovering recipient must not trigger source read before drop"
    );
    assert!(
        session.runtime.transfer_mediations.requests().is_empty(),
        "no mediated transfer may be admitted during hover"
    );
    assert_eq!(session.runtime.fixture_pending_receive_count(), 1);

    // Leave target and release outside without dropping: the held hover receive
    // is discarded silently with no card and no source read.
    session.move_pointer(outside);
    session.button(false);
    session.roundtrip(&mut target);
    session.runtime.drain_pending_transfer_receives();
    session.runtime.maintain_transfer_receives();
    session.roundtrip(&mut source);
    assert!(source.state.data.source_requests.is_empty());
    assert!(session.runtime.transfer_mediations.requests().is_empty());
    assert_eq!(session.runtime.fixture_pending_receive_count(), 0);
    let mut hover_bytes = Vec::new();
    File::from(hover_reader)
        .read_to_end(&mut hover_bytes)
        .unwrap();
    assert!(hover_bytes.is_empty());

    // 2. Second drag: recipient calls receive during hover, then the person
    // drops over target. Only after the drop is the mediated transfer admitted
    // and the source asked to send.
    session.move_pointer(in_source);
    session.button(true);
    session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    source.start_drag_actions(
        &mut session,
        sw,
        press,
        b"file:///dropped-transfer\n",
        DndAction::Copy,
    );
    session.move_pointer(in_target);
    session.roundtrip(&mut target);
    let drop_offer = target.state.data.drag_offer.as_ref().unwrap().0.clone();
    drop_offer.set_actions(DndAction::Copy, DndAction::Copy);
    drop_offer.accept(0, Some(DRAG_MIME.into()));
    let (_drop_reader, drop_writer) = clipboard_pipe().unwrap();
    drop_offer.receive(DRAG_MIME.into(), drop_writer.as_fd());
    drop(drop_writer);
    session.roundtrip(&mut target);
    session.runtime.drain_pending_transfer_receives();
    session.roundtrip(&mut source);
    assert!(source.state.data.source_requests.is_empty());
    assert_eq!(session.runtime.fixture_pending_receive_count(), 1);

    // Release over target: DnDGrab::drop marks the offer dropped and the next
    // drain admits the held receive.
    session.button(false);
    session.roundtrip(&mut target);
    session.runtime.drain_pending_transfer_receives();
    session.roundtrip(&mut source);
    assert_eq!(session.runtime.fixture_pending_receive_count(), 0);
    assert_eq!(
        source.state.data.source_requests,
        [DRAG_MIME],
        "the physical drop admits the held mediated drag receive"
    );
}

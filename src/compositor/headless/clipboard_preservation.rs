//! Selective backups retain useful forms while live sources retain control.
use super::probe::*;
use super::*;

#[track_caller]
fn focus(session: &mut HeadlessSession, probe: &mut Probe, title: &str) {
    session.raise_and_click(probe, title);
}

#[test]
fn multiple_representations_past_64_mib_survive_their_source_byte_for_byte() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut source, _) = session.open_window("Large copy source", (300, 200));
    focus(&mut session, &mut source, "Large copy source");
    let serial = source.last_press().unwrap();
    // Each representation is below the old cap; together they exceed it.
    let payload: Vec<u8> = (0..33 * 1024 * 1024)
        .map(|index| (index % 251) as u8)
        .collect();
    source.set_selection_types(
        &mut session,
        serial,
        &["image/svg+xml", "text/plain"],
        &payload,
    );
    session.wait_for_clipboard_backup(
        &mut source,
        "selected representations to be captured without replacing their owner",
    );
    assert!(!source.state.data.source_cancelled);
    source.disconnect(&mut session);
    let held = current_data_device_selection_userdata(&session.runtime.wayland.seat).unwrap();
    let ClipboardSelection::Composed(contents) = &*held else {
        unreachable!()
    };
    assert_eq!(contents.len(), 2);
    assert!(contents
        .values()
        .all(|bytes| matches!(&**bytes, ClipboardPayload::File(_))));
    drop(held);
    let (mut reader, _) = session.open_window("Large copy recipient", (300, 200));
    focus(&mut session, &mut reader, "Large copy recipient");
    for mime in ["image/svg+xml", "text/plain"] {
        assert_eq!(reader.paste_as(&mut session, mime, |_| {}), payload);
    }
    assert_eq!(
        fs::read_dir(&session.runtime.wayland.clipboard_spool_directory)
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn a_failed_current_capture_keeps_its_live_source_and_an_obsolete_one_cannot_replace_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut source, _) = session.open_window("Copy source", (300, 200));
    focus(&mut session, &mut source, "Copy source");
    source.withhold_copies();
    let serial = source.last_press().unwrap();
    source.set_selection(&mut session, serial, "text/plain", b"old source");
    session.wait_for("the held source request", |s| {
        s.roundtrip(&mut source);
        source.withheld_copies() > 0
    });
    let old = session.runtime.wayland.clipboard_revision;
    let old_intent = session.runtime.wayland.clipboard_intent;
    session
        .runtime
        .finish_clipboard_capture(FinishedClipboardCapture {
            revision: old,
            intent: old_intent,
            result: Err(anyhow!("an internal storage diagnostic").context(
                ClipboardPreservationCause(
                    crate::desktop_protocol::ClipboardPreservationFailureKind::StorageUnavailable,
                ),
            )),
        });
    session.wait_for(
        "the current preservation failure to be visible",
        |session| {
            session.generation_state()["notifications"]["items"]
                .as_array()
                .is_some_and(|items| items.len() == 1)
        },
    );
    let notice = session.generation_state();
    let body = notice["notifications"]["items"][0]["notification"]["body"]
        .as_str()
        .unwrap();
    assert_eq!(body, "This copy will be lost when its source closes. SeedDesk could not use private storage for this copy. Keep its source open and copy again.");
    assert!(body.contains("source closes") && body.contains("copy again"));
    assert!(!matches!(
        current_data_device_selection_userdata(&session.runtime.wayland.seat).as_deref(),
        Some(ClipboardSelection::Composed(_))
    ));
    focus(&mut session, &mut source, "Copy source");
    let serial = source.last_press().unwrap();
    source.set_selection(&mut session, serial, "text/plain", b"current source");
    let current = session.runtime.wayland.clipboard_revision;
    assert_ne!(current, old);
    session
        .runtime
        .finish_clipboard_capture(FinishedClipboardCapture {
            revision: old,
            intent: old_intent,
            result: Ok(vec![(
                "text/plain".into(),
                ClipboardPayload::from(b"obsolete".to_vec()),
            )]),
        });
    assert_eq!(session.runtime.wayland.clipboard_revision, current);
    assert!(!matches!(
        current_data_device_selection_userdata(&session.runtime.wayland.seat).as_deref(),
        Some(ClipboardSelection::Composed(_))
    ));
}

#[test]
fn preservation_failures_explain_each_typed_cause_in_complete_plain_sentences() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::ClipboardPreservationFailureKind as Kind;
    let mut session = HeadlessSession::start_default();
    for (index, (reason, explanation)) in [
        (
            Kind::MemoryUnavailable,
            "There is not enough memory to keep this copy.",
        ),
        (
            Kind::StorageFull,
            "There is not enough free space to keep this copy.",
        ),
        (
            Kind::StorageUnavailable,
            "SeedDesk could not use private storage for this copy.",
        ),
        (Kind::SourceStopped, "The source stopped sending this copy."),
        (
            Kind::SourceUnreadable,
            "SeedDesk could not read this copy from its source.",
        ),
        (
            Kind::TooManyFormats,
            "The source offers too many formats to keep this copy.",
        ),
        (
            Kind::Busy,
            "SeedDesk is already keeping too many copies. Try again in a moment.",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        session
            .runtime
            .dispatch_desktop_event(DesktopEvent::ClipboardPreservationFailed { reason });
        session.wait_for("the typed preservation notice", |session| {
            session.generation_state()["notifications"]["items"]
                .as_array()
                .is_some_and(|items| items.len() == index + 1)
        });
        let state = session.generation_state();
        assert!(state["notifications"]["items"].as_array().unwrap().iter().any(|item|
            item["notification"]["body"] == format!("This copy will be lost when its source closes. {explanation} Keep its source open and copy again.")));
    }
}

fn backed(session: &mut HeadlessSession, source: &mut Probe) {
    session.wait_for("the standby backup to complete", |session| {
        session.roundtrip(source);
        session.runtime.wayland.clipboard_backup_ready()
    });
    assert!(
        !source.state.data.source_cancelled,
        "backup canceled its live source"
    );
    assert!(current_data_device_selection_userdata(&session.runtime.wayland.seat).is_none());
}

#[test]
fn private_cut_and_secret_offers_receive_no_automatic_reads_but_live_paste_works() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    for (types, bytes) in [
        (
            vec!["application/x-gnumeric", "SAVE_TARGETS"],
            &b"pending move"[..],
        ),
        (
            vec!["text/plain", "x-kde-passwordManagerHint"],
            &b"synthetic secret"[..],
        ),
    ] {
        let (mut source, _) = session.open_window("Selective source", (300, 200));
        focus(&mut session, &mut source, "Selective source");
        let serial = source.last_press().unwrap();
        source.set_selection_types(&mut session, serial, &types, bytes);
        session.roundtrip(&mut source);
        assert!(
            source.state.data.source_requests.is_empty(),
            "a passive read can consume source intent"
        );
        assert!(!source.state.data.source_cancelled);
        assert!(!session.runtime.wayland.clipboard_backup_ready());

        let (mut recipient, _) = session.open_window("Selective recipient", (300, 200));
        focus(&mut session, &mut recipient, "Selective recipient");
        assert_eq!(
            recipient.paste_as(&mut session, types[0], |s| s.roundtrip(&mut source)),
            bytes
        );
        assert_eq!(
            source.state.data.source_requests,
            [types[0]],
            "only deliberate Paste reads the source"
        );
        source.disconnect(&mut session);
        session.roundtrip(&mut recipient);
        assert!(
            current_data_device_selection_userdata(&session.runtime.wayland.seat).is_none(),
            "an excluded offer survived source death"
        );
        recipient.disconnect(&mut session);
    }
}

#[test]
fn a_large_offer_keeps_only_supported_forms_after_exit_and_all_forms_while_live() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut source, _) = session.open_window("Rich source", (300, 200));
    focus(&mut session, &mut source, "Rich source");
    let mut types = (0..20)
        .map(|i| format!("application/x-expensive-{i}"))
        .collect::<Vec<_>>();
    types.extend(["image/svg+xml".into(), "text/plain".into()]);
    let refs = types.iter().map(String::as_str).collect::<Vec<_>>();
    let bytes = br#"<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0L1 1"/></svg>"#;
    let serial = source.last_press().unwrap();
    source.set_selection_types(&mut session, serial, &refs, bytes);
    backed(&mut session, &mut source);
    assert_eq!(
        source.state.data.source_requests,
        ["image/svg+xml", "text/plain"]
    );
    let (mut recipient, _) = session.open_window("Rich recipient", (300, 200));
    focus(&mut session, &mut recipient, "Rich recipient");
    assert_eq!(recipient.state.data.selection.as_ref().unwrap().1, types);
    assert_eq!(
        recipient.paste_as(&mut session, &types[0], |s| s.roundtrip(&mut source)),
        bytes
    );
    source.disconnect(&mut session);
    session.roundtrip(&mut recipient);
    let offered = &recipient.state.data.selection.as_ref().unwrap().1;
    assert!(
        offered.contains(&"image/svg+xml".to_owned()) && offered.contains(&"text/plain".to_owned())
    );
    assert!(!offered
        .iter()
        .any(|mime| mime.starts_with("application/x-expensive")));
    for mime in ["image/svg+xml", "text/plain"] {
        assert_eq!(recipient.paste_as(&mut session, mime, |_| {}), bytes);
    }
}

#[test]
fn explicit_clear_and_replacement_retire_backups_and_reject_late_completions() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut source, _) = session.open_window("Owner", (300, 200));
    focus(&mut session, &mut source, "Owner");
    let serial = source.last_press().unwrap();
    source.set_selection(&mut session, serial, "text/plain", b"withdrawn");
    backed(&mut session, &mut source);
    let withdrawn_source = source.latest_data_source();
    let old_revision = session.runtime.wayland.clipboard_revision;
    let old_intent = session.runtime.wayland.clipboard_intent;
    source.extra_data_device(3).set_selection(None, serial);
    session.roundtrip(&mut source);
    assert!(session.runtime.wayland.clipboard_offer.is_none());
    assert!(!session.runtime.wayland.clipboard_backup_ready());
    session
        .runtime
        .finish_clipboard_capture(FinishedClipboardCapture {
            revision: old_revision,
            intent: old_intent,
            result: Ok(vec![(
                "text/plain".into(),
                ClipboardPayload::from(b"late withdrawn".to_vec()),
            )]),
        });
    assert!(session.runtime.wayland.clipboard_offer.is_none());
    source.state.data.source_cancelled = false;
    source.set_selection(&mut session, serial, "text/plain", b"new copy");
    backed(&mut session, &mut source);
    // A stale old source destruction cannot activate or retire the new source.
    withdrawn_source.destroy();
    session.roundtrip(&mut source);
    assert!(current_data_device_selection_userdata(&session.runtime.wayland.seat).is_none());
    session
        .runtime
        .finish_clipboard_capture(FinishedClipboardCapture {
            revision: old_revision,
            intent: old_intent,
            result: Ok(vec![(
                "text/plain".into(),
                ClipboardPayload::from(b"late old copy".to_vec()),
            )]),
        });
    source.disconnect(&mut session);
    let (mut recipient, _) = session.open_window("Final recipient", (300, 200));
    focus(&mut session, &mut recipient, "Final recipient");
    assert_eq!(
        recipient.paste_as(&mut session, "text/plain", |_| {}),
        b"new copy"
    );
}

#[test]
fn source_death_before_capture_completion_still_activates_only_its_finished_backup() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut source, _) = session.open_window("Slow owner", (300, 200));
    focus(&mut session, &mut source, "Slow owner");
    source.withhold_copies();
    let serial = source.last_press().unwrap();
    source.set_selection(&mut session, serial, "text/plain", b"late complete copy");
    session.wait_for("the controlled source request", |session| {
        session.roundtrip(&mut source);
        source.withheld_copies() == 1
    });
    let mut transfer = source.take_withheld_copy();
    source.disconnect(&mut session);
    assert!(current_data_device_selection_userdata(&session.runtime.wayland.seat).is_none());
    transfer.write_all(b"late complete copy").unwrap();
    drop(transfer);
    session.wait_for("the disconnected source's complete backup", |session| {
        matches!(
            current_data_device_selection_userdata(&session.runtime.wayland.seat).as_deref(),
            Some(ClipboardSelection::Composed(_))
        )
    });
    let (mut recipient, _) = session.open_window("Late recipient", (300, 200));
    focus(&mut session, &mut recipient, "Late recipient");
    assert_eq!(
        recipient.paste_as(&mut session, "text/plain", |_| {}),
        b"late complete copy"
    );
}

/// Models the provider retiring its temporary source off-focus at its own deadline; no broker
/// expiry duration is invented, keeping live ownership and source destruction as the controlled
/// boundary.
#[test]
fn a_marked_secret_retires_off_focus_without_retaining_it_or_clearing_a_newer_copy() {
    seeddesk_test_seal::seal_test!();
    for replaced in [false, true] {
        let mut session = HeadlessSession::start_default();
        let (mut source, _) = session.open_window("Temporary source", (300, 200));
        focus(&mut session, &mut source, "Temporary source");
        let serial = source.last_press().unwrap();
        source.set_selection_types(
            &mut session,
            serial,
            &["text/plain", "x-kde-passwordManagerHint"],
            b"synthetic temporary secret",
        );
        let expiring_source = source.latest_data_source();
        let (mut other, _) = session.open_window("Other work", (300, 200));
        focus(&mut session, &mut other, "Other work");
        session.roundtrip(&mut source);
        assert!(!source.state.data.source_cancelled);
        assert!(source.state.data.source_requests.is_empty());
        assert!(!session.runtime.wayland.clipboard_backup_ready());

        if replaced {
            let current_serial = other.last_press().unwrap();
            other.set_selection(
                &mut session,
                current_serial,
                "text/plain",
                b"new deliberate copy",
            );
            backed(&mut session, &mut other);
        }
        session.advance(Duration::from_secs(30));
        // A current owner may retire its own source even while the ordinary
        // unfocused SetSelection request cannot acquire selection authority.
        source.extra_data_device(3).set_selection(None, serial);
        expiring_source.destroy();
        session.roundtrip(&mut source);
        session.roundtrip(&mut other);

        let (mut later, _) = session.open_window("Later paste", (300, 200));
        focus(&mut session, &mut later, "Later paste");
        if replaced {
            assert_eq!(
                later.paste_as(&mut session, "text/plain", |s| s.roundtrip(&mut other)),
                b"new deliberate copy"
            );
        } else {
            assert!(later.state.data.selection.is_none());
            assert!(session.runtime.wayland.clipboard_offer.is_none());
            assert!(
                current_data_device_selection_userdata(&session.runtime.wayland.seat).is_none()
            );
        }
        assert!(source.state.data.source_requests.is_empty());
    }
}

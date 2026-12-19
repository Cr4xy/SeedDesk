//! Inject server properties into the production selection state machine.
use super::*;

fn atoms() -> Atoms {
    Atoms {
        WM_PROTOCOLS: 100,
        WM_DELETE_WINDOW: 101,
        WM_TAKE_FOCUS: 102,
        _NET_WM_NAME: 103,
        _NET_WM_PID: 104,
        _NET_WM_USER_TIME: 105,
        UTF8_STRING: 106,
        _NET_WM_STATE: 127,
        _NET_WM_STATE_MAXIMIZED_VERT: 128,
        _NET_WM_STATE_MAXIMIZED_HORZ: 129,
        CLIPBOARD: 107,
        TARGETS: 108,
        TIMESTAMP: 109,
        INCR: 110,
        MULTIPLE: 111,
        ATOM_PAIR: 112,
        _SEEDDESK_SELECTION: 113,
        XdndAware: 114,
        XdndEnter: 115,
        XdndPosition: 116,
        XdndStatus: 117,
        XdndLeave: 118,
        XdndDrop: 119,
        XdndFinished: 120,
        XdndSelection: 121,
        XdndTypeList: 122,
        XdndActionCopy: 123,
        XdndActionMove: 124,
        XdndActionAsk: 125,
        XdndProxy: 126,
    }
}
fn incoming(limit: usize) -> Incoming {
    Incoming {
        window: 11,
        selection: atoms().CLIPBOARD,
        owner: 12,
        time: 1,
        want: Want::new(&["text/plain;charset=utf-8"], limit),
        content_admission: ContentAdmission::isolated(),
        phase: Phase::Targets,
        identity: Some(Identity {
            owner: 12,
            revision: 3,
            time: 1,
        }),
        started: Instant::now(),
        result: None,
        optional_absent: false,
    }
}
fn property(type_: u32, format: u8, value: &[u8], remaining: u32) -> GetPropertyReply {
    GetPropertyReply {
        format,
        sequence: 0,
        length: value.len().div_ceil(4) as u32,
        type_,
        bytes_after: remaining,
        value_len: (value.len() * 8 / usize::from(format)) as u32,
        value: value.to_vec(),
    }
}
fn advance(read: &mut Incoming, property: GetPropertyReply) -> Result<ReadAction, PasteFailure> {
    read.advance(property, read.started, &atoms(), |_| Ok(900))
}
fn targets(read: &mut Incoming) {
    assert_eq!(
        advance(
            read,
            property(AtomEnum::ATOM.into(), 32, &900u32.to_ne_bytes(), 0)
        ),
        Ok(ReadAction::Convert(900))
    );
}

#[test]
fn an_incremental_picture_is_acked_each_chunk_and_delivered_only_at_its_terminator() {
    let mut read = incoming(32);
    targets(&mut read);
    assert_eq!(
        advance(
            &mut read,
            property(atoms().INCR, 32, &12u32.to_ne_bytes(), 0)
        ),
        Ok(ReadAction::Delete)
    );
    assert_eq!(
        advance(&mut read, property(900, 8, b"first ", 0)),
        Ok(ReadAction::Delete)
    );
    assert!(read.result.is_none());
    assert_eq!(
        advance(&mut read, property(900, 8, b"second", 0)),
        Ok(ReadAction::Delete)
    );
    assert!(read.result.is_none());
    assert_eq!(
        advance(&mut read, property(900, 8, b"", 0)),
        Ok(ReadAction::Delete)
    );
    let value = read.result.take().unwrap().unwrap();
    assert_eq!(value.bytes, b"first second");
    assert_eq!(value.format, "text/plain;charset=utf-8");
    assert!(matches!(
        value.selection,
        Some(Selection::X11(Identity {
            owner: 12,
            revision: 3,
            ..
        }))
    ));
}

#[test]
fn large_properties_continue_in_words_without_acknowledging_partial_data() {
    let mut read = incoming(16);
    targets(&mut read);
    assert_eq!(
        advance(&mut read, property(900, 8, b"abcd", 4)),
        Ok(ReadAction::None)
    );
    assert!(matches!(read.phase, Phase::Reading { offset: 1, .. }));
    assert!(read.result.is_none());
    assert_eq!(
        advance(&mut read, property(900, 8, b"efgh", 0)),
        Ok(ReadAction::Delete)
    );
    assert_eq!(read.result.take().unwrap().unwrap().bytes, b"abcdefgh");
}

#[test]
fn bounds_cover_incr_hints_actual_chunks_and_unread_property_bytes() {
    let mut read = incoming(4);
    targets(&mut read);
    assert_eq!(
        advance(
            &mut read,
            property(atoms().INCR, 32, &5u32.to_ne_bytes(), 0)
        ),
        Err(PasteFailure::TooLong)
    );
    let mut read = incoming(4);
    targets(&mut read);
    advance(
        &mut read,
        property(atoms().INCR, 32, &0u32.to_ne_bytes(), 0),
    )
    .unwrap();
    advance(&mut read, property(900, 8, b"abc", 0)).unwrap();
    assert_eq!(
        advance(&mut read, property(900, 8, b"de", 0)),
        Err(PasteFailure::TooLong)
    );
    let mut read = incoming(4);
    targets(&mut read);
    assert_eq!(
        advance(&mut read, property(900, 8, b"abcd", 1)),
        Err(PasteFailure::TooLong)
    );
}

#[test]
fn foreign_types_and_late_selection_notifications_cannot_complete_a_read() {
    let mut read = incoming(8);
    targets(&mut read);
    let mut event = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: 1,
        requestor: 11,
        selection: atoms().CLIPBOARD,
        target: atoms().TARGETS,
        property: atoms()._SEEDDESK_SELECTION,
    };
    assert!(!read.notified(&event, &atoms()));
    event.target = 900;
    assert!(read.notified(&event, &atoms()));
    event.time = 2;
    assert!(!read.notified(&event, &atoms()));
    event.time = 1;
    event.requestor = 13;
    assert!(!read.notified(&event, &atoms()));
    assert_eq!(
        advance(&mut read, property(901, 8, b"text", 0)),
        Err(PasteFailure::Unreadable)
    );
}

#[test]
fn latin1_conversion_is_bounded_after_encoding_and_refuses_incomplete_targets() {
    let mut read = incoming(8);
    assert_eq!(
        advance(
            &mut read,
            property(
                AtomEnum::ATOM.into(),
                32,
                &u32::from(AtomEnum::STRING).to_ne_bytes(),
                0
            )
        ),
        Ok(ReadAction::Convert(AtomEnum::STRING.into()))
    );
    advance(&mut read, property(AtomEnum::STRING.into(), 8, &[0xe9], 0)).unwrap();
    assert_eq!(read.result.take().unwrap().unwrap().bytes, "é".as_bytes());
    assert!(matches!(
        received("text/plain;charset=utf-8", true, vec![0xe9], Some(1), None),
        Err(PasteFailure::TooLong)
    ));
    let mut read = incoming(8);
    assert_eq!(
        advance(
            &mut read,
            property(AtomEnum::ATOM.into(), 32, &900u32.to_ne_bytes(), 4)
        ),
        Err(PasteFailure::Unsuitable)
    );
}

#[test]
fn transfer_timeout_moves_only_with_the_supplied_clock() {
    let mut read = incoming(8);
    let start = read.started;
    read.expire(start + DEADLINE - Duration::from_nanos(1));
    assert!(read.result.is_none());
    read.expire(start + DEADLINE);
    assert!(matches!(read.result, Some(Err(PasteFailure::Unreadable))));
    assert!(matches!(read.phase, Phase::Finished));
}

#[test]
fn document_text_has_no_property_incr_or_latin1_quota_and_progress_renews_deadline() {
    for incremental in [false, true] {
        let mut read = incoming(1);
        read.want = Want::LARGE_TEXT;
        targets(&mut read);
        let start = read.started;
        if incremental {
            advance(
                &mut read,
                property(atoms().INCR, 32, &(20u32 * 1024 * 1024).to_ne_bytes(), 0),
            )
            .unwrap();
        }
        let chunk = vec![b'x'; 5 * 1024 * 1024];
        read.advance(
            property(900, 8, &chunk, 0),
            start + Duration::from_secs(9),
            &atoms(),
            |_| Ok(900),
        )
        .unwrap();
        if incremental {
            read.expire(start + Duration::from_secs(18));
            assert!(read.result.is_none());
            read.advance(
                property(900, 8, b"tail", 0),
                start + Duration::from_secs(18),
                &atoms(),
                |_| Ok(900),
            )
            .unwrap();
            advance(&mut read, property(900, 8, b"", 0)).unwrap();
        }
        let bytes = read.result.take().unwrap().unwrap().bytes;
        assert_eq!(&bytes[..chunk.len()], chunk);
        assert_eq!(bytes.len(), chunk.len() + if incremental { 4 } else { 0 });
    }
    let bytes = received(
        "text/plain;charset=utf-8",
        true,
        vec![0xe9; 5 * 1024 * 1024],
        None,
        None,
    )
    .unwrap()
    .bytes;
    assert_eq!(bytes, "é".repeat(5 * 1024 * 1024).as_bytes());
}

#[test]
fn only_valid_targets_without_a_requested_form_make_a_companion_absent() {
    let mut missing = incoming(32);
    assert_eq!(
        advance(
            &mut missing,
            property(AtomEnum::ATOM.into(), 32, &901u32.to_ne_bytes(), 0)
        ),
        Err(PasteFailure::Unsuitable)
    );
    assert!(missing.optional_absent);
    let mut malformed = incoming(32);
    assert_eq!(
        advance(&mut malformed, property(900, 8, b"bad", 0)),
        Err(PasteFailure::Unsuitable)
    );
    assert!(!malformed.optional_absent);
    let mut refused_data = incoming(32);
    targets(&mut refused_data);
    assert_eq!(
        advance(&mut refused_data, property(901, 8, b"data", 0)),
        Err(PasteFailure::Unreadable)
    );
    assert!(!refused_data.optional_absent);
}

#[test]
fn a_read_never_takes_a_newer_owners_selection() {
    let mut read = incoming(8);
    targets(&mut read);
    assert_eq!(read.still_owned_by(Some(13)), Err(PasteFailure::Unreadable));
    assert!(matches!(read.phase, Phase::Finished));
    assert!(read.result.is_none());

    for owner in [Some(13), None] {
        let mut read = incoming(8);
        targets(&mut read);
        assert_eq!(
            advance(&mut read, property(900, 8, b"text", 0)),
            Ok(ReadAction::Delete)
        );
        assert!(matches!(read.result, Some(Ok(_))));
        assert_eq!(read.still_owned_by(owner), Err(PasteFailure::Unreadable));
        assert!(read.result.is_none());
    }

    let mut read = incoming(8);
    targets(&mut read);
    assert_eq!(read.still_owned_by(Some(12)), Ok(()));
    assert!(matches!(read.phase, Phase::Data { .. }));
    assert_eq!(read.time, 1);
}

fn outgoing(start: Instant, window: u32, property: u32) -> Outgoing {
    Outgoing {
        window,
        property,
        target: 900,
        bytes: Payload::from(&b"0123456789"[..]),
        position: 0,
        last_progress: start,
    }
}

#[test]
fn outgoing_progress_keeps_every_chunk_and_its_terminator_past_the_original_deadline() {
    let start = Instant::now();
    let mut transfers = vec![outgoing(start, 11, 12)];
    let mut written = Vec::new();
    for (index, expected) in [&b"012"[..], b"345", b"678", b"9", b""]
        .into_iter()
        .enumerate()
    {
        let now = start + Duration::from_secs(9 * (index as u64 + 1));
        assert!(!transfers[0].expired(now));
        assert_eq!(
            transfers[0].deadline().saturating_duration_since(now),
            Duration::from_secs(1)
        );
        let subscribed = advance_outgoing(&mut transfers, 11, 12, 3, now, |transfer, bytes| {
            assert_eq!(
                (transfer.window, transfer.property, transfer.target),
                (11, 12, 900)
            );
            assert_eq!(bytes, expected);
            written.push(bytes.to_vec());
            true
        });
        assert_eq!(subscribed, Some(!expected.is_empty()));
        if !expected.is_empty() {
            assert_eq!(transfers[0].last_progress, now);
            assert_eq!(
                transfers[0].deadline().saturating_duration_since(now),
                OUTGOING_IDLE
            );
        }
    }
    assert_eq!(written.concat(), b"0123456789");
    assert_eq!(written.iter().filter(|chunk| chunk.is_empty()).count(), 1);
    assert!(transfers.is_empty());
    assert_eq!(
        advance_outgoing(
            &mut transfers,
            11,
            12,
            3,
            start + Duration::from_secs(46),
            |_, _| { panic!("a completed transfer cannot write another terminator") }
        ),
        None
    );
}

#[test]
fn outgoing_idle_expiry_and_wait_use_the_last_successful_progress() {
    let start = Instant::now();
    let mut transfers = vec![outgoing(start, 11, 12)];
    let before = start + OUTGOING_IDLE - Duration::from_nanos(1);
    assert!(!transfers[0].expired(before));
    assert_eq!(
        transfers[0].deadline().saturating_duration_since(before),
        Duration::from_nanos(1)
    );
    assert!(transfers[0].expired(start + OUTGOING_IDLE));
    assert_eq!(
        transfers[0]
            .deadline()
            .saturating_duration_since(start + OUTGOING_IDLE),
        Duration::ZERO
    );

    let progress = start + Duration::from_secs(9);
    assert_eq!(
        advance_outgoing(&mut transfers, 11, 12, 3, progress, |_, _| true),
        Some(true)
    );
    assert!(!transfers[0].expired(progress + OUTGOING_IDLE - Duration::from_nanos(1)));
    assert!(transfers[0].expired(progress + OUTGOING_IDLE));
    assert_eq!(
        transfers[0]
            .deadline()
            .saturating_duration_since(progress + OUTGOING_IDLE),
        Duration::ZERO
    );
}

#[test]
fn unrelated_and_failed_outgoing_writes_never_extend_a_transfer() {
    let start = Instant::now();
    let later = start + Duration::from_secs(9);
    let mut transfers = vec![outgoing(start, 11, 12), outgoing(start, 11, 13)];
    for (window, property) in [(10, 12), (11, 14)] {
        assert_eq!(
            advance_outgoing(&mut transfers, window, property, 3, later, |_, _| {
                panic!("an unrelated DELETE cannot write a chunk")
            }),
            None
        );
    }
    assert!(transfers
        .iter()
        .all(|transfer| transfer.last_progress == start && transfer.position == 0));
    assert_eq!(
        advance_outgoing(&mut transfers, 11, 12, 3, later, |transfer, bytes| {
            assert_eq!(transfer.last_progress, start);
            assert_eq!(bytes, b"012");
            false
        }),
        Some(true),
        "the other property still needs the subscription"
    );
    assert_eq!(transfers.len(), 1);
    assert_eq!(transfers[0].property, 13);
    assert_eq!(transfers[0].last_progress, start);
    assert!(transfers[0].expired(start + OUTGOING_IDLE));
    assert_eq!(
        advance_outgoing(&mut transfers, 11, 13, 3, later, |_, _| false),
        Some(false)
    );
    assert!(
        transfers.is_empty(),
        "failed writes release their payloads and subscription"
    );
}

#[test]
fn completing_one_outgoing_property_keeps_another_on_the_same_requestor_subscribed() {
    let start = Instant::now();
    let mut finished = outgoing(start, 11, 12);
    finished.position = finished.bytes.len();
    let mut transfers = vec![finished, outgoing(start, 11, 13)];
    assert_eq!(
        advance_outgoing(&mut transfers, 11, 12, 3, start, |_, bytes| {
            assert!(bytes.is_empty());
            true
        }),
        Some(true)
    );
    assert_eq!(transfers.len(), 1);
    assert_eq!(transfers[0].property, 13);
    assert_eq!(transfers[0].position, 0);
}

fn text_atom(format: &str) -> Result<u32, PasteFailure> {
    seeddesk_ui::clipboard::TEXT_PASTE_MIME_TYPES
        .iter()
        .position(|candidate| *candidate == format)
        .map(|index| 900 + index as u32)
        .ok_or(PasteFailure::Unreadable)
}

#[test]
fn standard_x11_text_pastes_prefer_every_natural_target_then_string_then_picture_text() {
    // Exhaust every combination, and reverse the server's order so only the
    // request's policy can determine the preference.
    let priority = [900, 901, 902, AtomEnum::STRING.into(), 903];
    for want in [Want::TEXT, Want::LARGE_TEXT] {
        for offered in 0..32 {
            let offered = priority
                .iter()
                .enumerate()
                .filter_map(|(index, atom)| (offered & (1 << index) != 0).then_some(*atom))
                .collect::<Vec<_>>();
            let expected = offered.first().copied();
            let value = offered
                .iter()
                .rev()
                .chain(std::iter::once(&999u32))
                .flat_map(|atom| atom.to_ne_bytes())
                .collect::<Vec<_>>();
            let mut read = incoming(8);
            read.want = want;
            let result = read.advance(
                property(AtomEnum::ATOM.into(), 32, &value, 0),
                read.started,
                &atoms(),
                text_atom,
            );
            match expected {
                Some(target) => {
                    assert_eq!(result, Ok(ReadAction::Convert(target)));
                    let Phase::Data { format, latin1, .. } = read.phase else {
                        panic!("a chosen target must be read")
                    };
                    assert_eq!(latin1, target == u32::from(AtomEnum::STRING));
                    assert_eq!(
                        format,
                        if latin1 {
                            crate::clipboard::TYPES[0]
                        } else {
                            seeddesk_ui::clipboard::TEXT_PASTE_MIME_TYPES[(target - 900) as usize]
                        }
                    );
                }
                None => {
                    assert_eq!(result, Err(PasteFailure::Unsuitable));
                    assert!(read.optional_absent);
                }
            }
        }
    }
}

#[test]
fn custom_x11_text_orders_keep_picture_text_ahead_of_the_legacy_string_fallback() {
    for (index, formats) in [
        &[seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE, "text/plain"][..],
        &["text/plain", seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE][..],
    ]
    .into_iter()
    .enumerate()
    {
        let mut read = incoming(8);
        read.want = Want::new(formats, 8);
        let value = [u32::from(AtomEnum::STRING), 903]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>();
        assert_eq!(
            read.advance(
                property(AtomEnum::ATOM.into(), 32, &value, 0),
                read.started,
                &atoms(),
                text_atom
            ),
            Ok(ReadAction::Convert(903))
        );
        let mut read = incoming(8);
        read.want = Want::new(formats, 8);
        let value = [901u32, 903]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>();
        let expected = if index == 0 { 903 } else { 901 };
        assert_eq!(
            read.advance(
                property(AtomEnum::ATOM.into(), 32, &value, 0),
                read.started,
                &atoms(),
                text_atom
            ),
            Ok(ReadAction::Convert(expected))
        );
    }
}

#[test]
fn x11_picture_text_uses_the_same_field_byte_boundary_and_utf8_validation() {
    let derived = seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE;
    for length in [crate::clipboard::MAX_BYTES, crate::clipboard::MAX_BYTES + 1] {
        let mut read = incoming(8);
        read.want = Want::TEXT;
        assert_eq!(
            read.advance(
                property(AtomEnum::ATOM.into(), 32, &903u32.to_ne_bytes(), 0),
                read.started,
                &atoms(),
                text_atom
            ),
            Ok(ReadAction::Convert(903))
        );
        let result = advance(&mut read, property(903, 8, &vec![b'x'; length], 0));
        if length == crate::clipboard::MAX_BYTES {
            assert_eq!(result, Ok(ReadAction::Delete));
            let value = read.result.take().unwrap().unwrap();
            assert_eq!(value.format, derived);
            assert_eq!(value.into_text(), Ok("x".repeat(length)));
        } else {
            assert_eq!(result, Err(PasteFailure::TooLong));
            assert!(read.result.is_none());
        }
    }
    assert_eq!(
        Received::new(derived, vec![0xff]).into_text(),
        Err(PasteFailure::Unsuitable)
    );
}

#[test]
fn a_delayed_drop_cannot_admit_the_owner_of_a_later_drag() {
    // Source/proxy negotiation and selection ownership are distinct. Capture
    // both at Enter, before Drop is queued and another owner takes over.
    let source = DragSource::capture(30, 12).expect("a negotiated source and actual owner");
    assert_eq!(source.window(), 30);
    assert_eq!(source.admit(13, 17), Err(PasteFailure::Unreadable));
    assert_eq!(source.admit(0, 17), Err(PasteFailure::Unreadable));
    assert_eq!(source.admit(12, 0), Err(PasteFailure::Unreadable));
    assert!(DragSource::capture(30, 0).is_none());

    // The original owner is admitted without imposing source-window equality.
    let mut read = incoming(8);
    read.selection = atoms().XdndSelection;
    read.owner = source.admit(12, 17).expect("still the captured owner");
    read.time = 17;
    read.identity = None;
    targets(&mut read);
    assert_eq!(
        read.time, 17,
        "later conversions keep the original event time"
    );
    assert_eq!(read.still_owned_by(Some(13)), Err(PasteFailure::Unreadable));
}

#[test]
fn prepared_drag_selection_and_incremental_writers_keep_shared_storage_through_every_exit() {
    use crate::clipboard::{PreparedContent, CONTENT_PIECE};
    let held = crate::retirement::hold_for_test();
    let mut observations = Vec::new();
    let expected = vec![b'x'; 3 * CONTENT_PIECE + 1];
    let start = Instant::now();
    for exit in 0..4 {
        let content = PreparedContent::prepare(vec![("text/uri-list", expected.clone())]).unwrap();
        let at = content.payload("text/uri-list").unwrap().as_ptr();
        observations.push(content.observe_cleanup_for_test());
        let sources: Vec<_> = content.into_shared_payloads().collect();
        let payloads = prepare_drag_payloads(
            sources
                .iter()
                .map(|(format, bytes)| (*format, bytes.0.clone())),
            |format| {
                assert_eq!(format, "text/uri-list");
                Ok::<_, ()>(900)
            },
        )
        .unwrap();
        let selection = DragSelection {
            owner: 12,
            payloads,
            timestamp: 10,
        };
        let mut transfers = vec![Outgoing {
            window: 11,
            property: 12,
            target: 900,
            bytes: selection.payloads[0].1.clone(),
            position: 0,
            last_progress: start,
        }];
        assert_eq!(transfers[0].bytes.as_ptr(), at);
        drop(selection);
        drop(sources);
        assert!(observations.last().unwrap().try_recv().is_err());
        match exit {
            0 => {
                let mut received = Vec::new();
                let mut now = start;
                while !transfers.is_empty() {
                    now += OUTGOING_IDLE / 2;
                    assert!(!transfers[0].expired(now));
                    advance_outgoing(
                        &mut transfers,
                        11,
                        12,
                        CONTENT_PIECE,
                        now,
                        |transfer, bytes| {
                            assert_eq!(transfer.bytes.as_ptr(), at);
                            received.extend_from_slice(bytes);
                            true
                        },
                    );
                }
                assert!(
                    now > start + OUTGOING_IDLE,
                    "progress renews the original deadline"
                );
                assert_eq!(received, expected);
            }
            1 => {
                advance_outgoing(&mut transfers, 11, 12, CONTENT_PIECE, start, |_, _| false);
                assert!(transfers.is_empty(), "a failed property write gives up");
            }
            2 => transfers.retain(|transfer| !transfer.expired(start + OUTGOING_IDLE)),
            3 => transfers.clear(), // Client close releases the retained INCRs.
            _ => unreachable!(),
        }
        assert!(transfers.is_empty());
    }
    assert!(observations.iter().all(|events| events.try_recv().is_err()));
    drop(held);
    crate::retirement::finish_retirements_for_test();
    for events in observations {
        let wiped = events.recv().unwrap();
        assert!(wiped.zeroed && wiped.length == expected.len());
        assert_ne!(wiped.thread, std::thread::current().id());
        assert!(events.try_recv().is_err());
    }
}

#[test]
fn a_replaced_same_window_drag_refuses_earlier_targets_and_payload_requests() {
    let mut drag = DragSelection {
        owner: 12,
        timestamp: 10,
        payloads: vec![(900, Payload::from(&b"drag A"[..]))],
    };
    assert!(drag.accepts(12, 15), "A's TARGETS conversion may start");
    // An INCR already admitted keeps A's owned bytes even after B replaces the
    // current offer. New conversions, including delayed TARGETS and the data
    // selected by A's old TARGETS answer, must not serve B under A's time.
    let old_transfer = drag.payloads[0].1.clone();
    drag = DragSelection {
        owner: 12,
        timestamp: 20,
        payloads: vec![(900, Payload::from(&b"drag B"[..]))],
    };
    assert!(!drag.accepts(12, 15));
    assert!(!drag.accepts(13, 21));
    assert!(drag.accepts(12, 20));
    assert!(drag.accepts(12, 21));
    assert!(
        drag.accepts(12, 0),
        "foreign CurrentTime requests remain valid"
    );
    assert_eq!(&*old_transfer, b"drag A");
    assert_eq!(&*drag.payloads[0].1, b"drag B");

    drag.timestamp = u32::MAX - 5;
    assert!(drag.accepts(12, 3), "a later X timestamp can wrap");
    assert!(!drag.accepts(12, u32::MAX - 10));
}

#[test]
fn file_content_is_kept_in_pieces_over_ordinary_and_incremental_properties() {
    use crate::clipboard::{CONTENT_PIECE, MAX_FILE_LIST_BYTES};
    let list: Vec<u8> = (0..3 * MAX_FILE_LIST_BYTES)
        .map(|at| b'a' + (at % 26) as u8)
        .collect();
    let (head, tail) = list.split_at(MAX_FILE_LIST_BYTES);
    for incremental in [false, true] {
        let mut read = incoming(1);
        read.want = Want::content(&["text/uri-list"]);
        targets(&mut read);
        if incremental {
            // The size an owner announces is no bound on the person's content.
            assert_eq!(
                advance(
                    &mut read,
                    property(atoms().INCR, 32, &(list.len() as u32).to_ne_bytes(), 0)
                ),
                Ok(ReadAction::Delete)
            );
            assert_eq!(
                advance(&mut read, property(900, 8, head, 0)),
                Ok(ReadAction::Delete)
            );
            assert!(matches!(
                read.phase,
                Phase::Incremental {
                    bytes: Arriving::Content(_),
                    ..
                }
            ));
            assert_eq!(
                advance(&mut read, property(900, 8, tail, 0)),
                Ok(ReadAction::Delete)
            );
            assert!(read.result.is_none(), "only the terminator ends the list");
            assert_eq!(
                advance(&mut read, property(900, 8, b"", 0)),
                Ok(ReadAction::Delete)
            );
        } else {
            // A property longer than one read continues in words, and is
            // acknowledged only once all of it has arrived.
            assert_eq!(
                advance(&mut read, property(900, 8, head, tail.len() as u32)),
                Ok(ReadAction::None)
            );
            assert!(matches!(
                read.phase,
                Phase::Reading {
                    bytes: Arriving::Content(_),
                    offset,
                    ..
                } if offset as usize == head.len() / 4
            ));
            assert_eq!(
                advance(&mut read, property(900, 8, tail, 0)),
                Ok(ReadAction::Delete)
            );
        }
        let received = read.result.take().unwrap().unwrap();
        assert!(received.is_content(), "{incremental}");
        assert!(received.bytes.is_empty());
        assert!(matches!(
            received.selection,
            Some(Selection::X11(Identity { owner: 12, .. }))
        ));
        let content = received.into_content().content;
        assert!(content.pieces().all(|piece| piece.len() <= CONTENT_PIECE));
        assert_eq!(content, ContentBytes::from_vec(list.clone()));
    }
}

#[test]
fn latin1_file_content_becomes_utf8_piece_by_piece() {
    use crate::clipboard::CONTENT_PIECE;
    let mut read = incoming(1);
    read.want = Want::content(&["text/plain;charset=utf-8"]);
    assert_eq!(
        advance(
            &mut read,
            property(
                AtomEnum::ATOM.into(),
                32,
                &u32::from(AtomEnum::STRING).to_ne_bytes(),
                0
            )
        ),
        Ok(ReadAction::Convert(AtomEnum::STRING.into()))
    );
    let latin1 = vec![0xe9_u8; 3 * CONTENT_PIECE + 1];
    advance(
        &mut read,
        property(atoms().INCR, 32, &(latin1.len() as u32).to_ne_bytes(), 0),
    )
    .unwrap();
    let mut arrived = 0;
    let mut first_piece = None;
    for chunk in latin1.chunks(CONTENT_PIECE) {
        advance(&mut read, property(AtomEnum::STRING.into(), 8, chunk, 0)).unwrap();
        arrived += chunk.len();
        let Phase::Incremental {
            bytes: Arriving::Content(content),
            ..
        } = &read.phase
        else {
            panic!("content still waits for the terminator");
        };
        assert_eq!(
            content.len(),
            2 * arrived,
            "conversion happens per property before EOF"
        );
        let at = content.pieces().next().unwrap().as_ptr();
        assert_eq!(
            *first_piece.get_or_insert(at),
            at,
            "later properties never rebuild prior content"
        );
    }
    assert!(read.result.is_none());
    advance(&mut read, property(AtomEnum::STRING.into(), 8, b"", 0)).unwrap();
    let content = read.result.take().unwrap().unwrap().into_content().content;
    assert_eq!(
        content.pieces().next().unwrap().as_ptr(),
        first_piece.unwrap(),
        "EOF only moves handles"
    );
    assert!(content.pieces().all(|piece| piece.len() <= CONTENT_PIECE));
    assert_eq!(
        content,
        ContentBytes::from_vec("é".repeat(latin1.len()).into_bytes())
    );
}

#[test]
fn cancelled_expired_replaced_and_undelivered_x11_content_retires_off_the_event_thread() {
    use crate::clipboard::CONTENT_PIECE;
    let held = crate::retirement::hold_for_test();
    let mut observations = Vec::new();
    for exit in 0..4 {
        let mut read = incoming(1);
        read.want = Want::content(&["text/plain;charset=utf-8"]);
        targets(&mut read);
        advance(
            &mut read,
            property(atoms().INCR, 32, &0u32.to_ne_bytes(), 0),
        )
        .unwrap();
        advance(
            &mut read,
            property(900, 8, &vec![b'x'; CONTENT_PIECE + 1], 0),
        )
        .unwrap();
        let Phase::Incremental {
            bytes: Arriving::Content(content),
            ..
        } = &mut read.phase
        else {
            panic!("incremental content")
        };
        observations.push(content.observe_cleanup_for_test());
        match exit {
            0 => {} // Removing an Incoming on cancel drops its accumulated phase.
            1 => {
                read.expire(read.started + DEADLINE);
                assert!(matches!(read.phase, Phase::Finished));
                assert_eq!(read.result, Some(Err(PasteFailure::Unreadable)));
            }
            2 => {
                assert_eq!(read.still_owned_by(Some(99)), Err(PasteFailure::Unreadable));
                assert!(matches!(read.phase, Phase::Finished));
            }
            _ => {
                advance(&mut read, property(900, 8, b"", 0)).unwrap();
                assert!(read.result.as_ref().unwrap().as_ref().unwrap().is_content());
                // Dropping the undelivered answer also calls wipe_received.
            }
        }
        drop(read);
    }
    assert!(
        observations.iter().all(|events| events.try_recv().is_err()),
        "event cleanup returned while the shared worker was held"
    );
    drop(held);
    crate::retirement::finish_retirements_for_test();
    for events in observations {
        let observed = events.recv().unwrap();
        assert!(observed.zeroed);
        assert_eq!(observed.length, CONTENT_PIECE + 1);
        assert_ne!(observed.thread, std::thread::current().id());
        assert!(events.try_recv().is_err(), "one wipe per transport");
    }
}

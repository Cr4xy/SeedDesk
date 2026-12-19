use super::*;

fn metadata() -> Registration {
    Registration {
        socket: b"/run/user/1234/private/bus".to_vec(),
        guid: "0123456789abcdef0123456789abcdef".into(),
    }
}

#[test]
fn bus_registration_is_versioned_descriptor_bound_and_not_a_service_reply() {
    let body = serde_json::to_vec(&metadata()).unwrap();
    let mut packet = encoded_packet(&body, 1, None, false).unwrap();
    packet[..8].copy_from_slice(PROCESS_WIRE_MAGIC);
    packet[13] = REGISTER_LAUNCH_BUS;
    packet.splice(HEADER_BYTES..HEADER_BYTES, 0_u64.to_le_bytes());
    let (descriptor, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let descriptors = [OwnedFd::from(descriptor)];
    let (_, pid, birth, active, relay, thread, bus) =
        decode_process_packet(&packet, &descriptors).unwrap();
    assert!(pid.is_none() && birth.is_none() && !active && !relay && !thread && bus);
    assert!(decode_process_packet(&packet, &[]).is_err());
    for bit in [
        DELEGATED_ORIGIN,
        ACTIVE_DESKTOP_ORIGIN,
        REGISTER_PRINCIPAL_RELAY,
        thread_authority::CALLER_THREAD_AUTHORITY,
    ] {
        let mut mixed = packet.clone();
        mixed[13] |= bit;
        assert!(decode_process_packet(&mixed, &descriptors).is_err());
    }
    let mut invented_birth = packet.clone();
    invented_birth[24] = 1;
    assert!(decode_process_packet(&invented_birth, &descriptors).is_err());
    let mut legacy = packet.clone();
    legacy[..8].copy_from_slice(WIRE_MAGIC);
    legacy.drain(24..32);
    assert!(decode_process_packet(&legacy, &descriptors).is_err());
    let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
    // The ordinary answer decoder refuses a provenance-bearing header even
    // when descriptor framing itself is intact.
    let (left, right) = std::os::unix::net::UnixDatagram::pair().unwrap();
    send_encoded_packet(left.as_raw_fd(), &packet, Some(server.as_raw_fd())).unwrap();
    assert!(answer_with_descriptor_on(right.as_raw_fd()).is_err());
    drop(client);
}

#[test]
fn endpoint_metadata_has_no_optional_or_inferred_authority() {
    assert!(metadata().validate().is_ok());
    for socket in [
        b"relative".as_slice(),
        b"@abstract",
        b"/run/../bus",
        b"/bad\0name",
    ] {
        let mut changed = metadata();
        changed.socket = socket.to_vec();
        assert!(changed.validate().is_err());
    }
    for guid in [
        "",
        "short",
        "0123456789abcdef0123456789abcdeg",
        "0123456789abcdef0123456789abcde\n",
    ] {
        let mut changed = metadata();
        changed.guid = guid.into();
        assert!(changed.validate().is_err());
    }
    assert!(Registration::decode(
        br#"{"socket":[47,98],"guid":"0123456789abcdef0123456789abcdef","uid":1234}"#
    )
    .is_err());
    assert!(Registration::decode(br#"{"socket":[47,98]}"#).is_err());
    assert!(Registration::decode(&vec![b' '; MAX_REGISTRATION_BYTES + 1]).is_err());
}

#[test]
fn launch_bus_answers_encode_decode_and_preserve_legacy_compatibility() {
    assert_eq!(LaunchBusAnswer::Registered.encode().unwrap(), b"registered");
    assert_eq!(
        LaunchBusAnswer::decode(b"registered").unwrap(),
        LaunchBusAnswer::Registered
    );
    assert_eq!(
        LaunchBusAnswer::decode(b"unverified").unwrap(),
        LaunchBusAnswer::Refused(LaunchBusRefusal {
            kind: LaunchBusRefusalKind::VerificationFailed,
            reason: LaunchBusRefusalKind::VerificationFailed
                .default_reason()
                .to_owned(),
        })
    );

    let busy = LaunchBusAnswer::Busy(
        LaunchBusRefusal::new(
            LaunchBusRefusalKind::Busy,
            "too many programs are starting at once",
        )
        .unwrap(),
    );
    assert_eq!(
        LaunchBusAnswer::decode(&busy.encode().unwrap()).unwrap(),
        busy
    );
    assert!(LaunchBusRefusalKind::Busy.is_retryable());

    for kind in [
        LaunchBusRefusalKind::DescriptorsExhausted,
        LaunchBusRefusalKind::InvalidRegistration,
        LaunchBusRefusalKind::AlreadyRegistered,
        LaunchBusRefusalKind::LaunchEnded,
        LaunchBusRefusalKind::VerificationFailed,
    ] {
        assert!(!kind.is_retryable());
        let refused =
            LaunchBusAnswer::Refused(LaunchBusRefusal::new(kind, kind.default_reason()).unwrap());
        let encoded = refused.encode().unwrap();
        assert_eq!(LaunchBusAnswer::decode(&encoded).unwrap(), refused);
    }

    assert!(LaunchBusAnswer::Busy(LaunchBusRefusal {
        kind: LaunchBusRefusalKind::VerificationFailed,
        reason: "mismatch".into(),
    })
    .encode()
    .is_err());
    assert!(LaunchBusAnswer::Refused(LaunchBusRefusal {
        kind: LaunchBusRefusalKind::Busy,
        reason: "mismatch".into(),
    })
    .encode()
    .is_err());

    for invalid in [
        br#""#.as_slice(),
        br#"{"status":"registered"}"#,
        br#"{"status":"busy","reason":""}"#,
        br#"{"status":"busy","reason":"   "}"#,
        br#"{"status":"busy","reason":"bad\nline"}"#,
        br#"{"status":"busy","reason":"ok","extra":1}"#,
        br#"{"status":"refused","kind":"busy","reason":"contradiction"}"#,
        br#"{"status":"refused","kind":"unknown","reason":"bad"}"#,
        br#"{"status":"other"}"#,
    ] {
        assert!(
            LaunchBusAnswer::decode(invalid).is_err(),
            "accepted invalid answer: {}",
            String::from_utf8_lossy(invalid)
        );
    }
    assert!(LaunchBusAnswer::decode(&vec![b' '; MAX_ANSWER_BYTES + 1]).is_err());
    assert!(LaunchBusRefusal::new(
        LaunchBusRefusalKind::VerificationFailed,
        "a".repeat(MAX_REASON_BYTES + 1),
    )
    .is_err());
}

#[test]
fn register_launch_bus_decodes_registered_busy_refused_legacy_and_eof() {
    let directory = tempfile::tempdir().unwrap();
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let relay = directory.path().join("desktop-service");
    // SAFETY: getuid reads this test account only.
    let uid = unsafe { libc::getuid() };
    let listener = bind_listener(&relay, uid).unwrap();
    let bus_path = Path::new("/run/user/1234/private/bus");
    let guid = "0123456789abcdef0123456789abcdef";

    let server = std::thread::spawn(move || {
        let replies: Vec<Option<Vec<u8>>> = vec![
            Some(
                LaunchBusAnswer::Busy(
                    LaunchBusRefusal::new(
                        LaunchBusRefusalKind::Busy,
                        "too many programs are starting at once",
                    )
                    .unwrap(),
                )
                .encode()
                .unwrap(),
            ),
            Some(
                LaunchBusAnswer::Refused(
                    LaunchBusRefusal::new(
                        LaunchBusRefusalKind::DescriptorsExhausted,
                        "SeedDesk has no free file descriptors left",
                    )
                    .unwrap(),
                )
                .encode()
                .unwrap(),
            ),
            Some(b"unverified".to_vec()),
            Some(b"registered".to_vec()),
            None,
        ];
        for reply in replies {
            let call = accept_call(&listener, uid).unwrap();
            assert!(call.register_launch_bus && call.descriptor.is_some());
            if let Some(body) = reply {
                answer_call(&call.connection, &body).unwrap();
            }
            shutdown_call(&call.connection);
        }
    });

    let (client_bus, _peer_bus) = UnixStream::pair().unwrap();
    match register_launch_bus(&relay, &client_bus, bus_path, guid, Duration::from_secs(2)).unwrap()
    {
        LaunchBusRegistrationOutcome::Busy(refusal) => {
            assert_eq!(refusal.kind, LaunchBusRefusalKind::Busy);
            assert_eq!(refusal.reason, "too many programs are starting at once");
        }
        other => panic!("expected busy outcome, got {other:?}"),
    }
    match register_launch_bus(&relay, &client_bus, bus_path, guid, Duration::from_secs(2)).unwrap()
    {
        LaunchBusRegistrationOutcome::Refused(refusal) => {
            assert_eq!(refusal.kind, LaunchBusRefusalKind::DescriptorsExhausted);
            assert_eq!(refusal.reason, "SeedDesk has no free file descriptors left");
        }
        other => panic!("expected descriptors refusal, got {other:?}"),
    }
    match register_launch_bus(&relay, &client_bus, bus_path, guid, Duration::from_secs(2)).unwrap()
    {
        LaunchBusRegistrationOutcome::Refused(refusal) => {
            assert_eq!(refusal.kind, LaunchBusRefusalKind::VerificationFailed);
        }
        other => panic!("expected legacy unverified refusal, got {other:?}"),
    }
    match register_launch_bus(&relay, &client_bus, bus_path, guid, Duration::from_secs(2)).unwrap()
    {
        LaunchBusRegistrationOutcome::Registered(_lease) => {}
        other => panic!("expected registered outcome, got {other:?}"),
    }
    let eof = register_launch_bus(&relay, &client_bus, bus_path, guid, Duration::from_secs(2))
        .expect_err("silent close without answer must fail");
    assert!(
        format!("{eof:#}").contains("read private bus registration answer"),
        "{eof:#}"
    );
    server.join().unwrap();
}

use super::*;

#[test]
fn handshake_is_empty_versioned_and_cannot_mix_with_registration_or_descriptors() {
    let process = crate::service_principal::DelegatedProcessIdentity {
        pid: 42,
        start_ticks: 73,
    };
    let mut packet = encoded_process_packet(&[], 0, process, false).unwrap();
    packet[13] |= CALLER_THREAD_AUTHORITY;
    let (_, pid, incarnation, active, registration, authority, bus_registration) =
        decode_process_packet(&packet, &[]).unwrap();
    assert_eq!(pid, Some(42));
    assert_eq!(incarnation, Some(process));
    assert!(!active && !registration && authority && !bus_registration);
    let mut mixed = packet.clone();
    mixed[13] |= REGISTER_PRINCIPAL_RELAY;
    assert!(decode_process_packet(&mixed, &[]).is_err());
    let mut payload = packet.clone();
    payload[8..12].copy_from_slice(&1_u32.to_le_bytes());
    payload.push(0);
    assert!(decode_process_packet(&payload, &[]).is_err());
    let mut legacy = encoded_packet(&[], 0, Some(42), false).unwrap();
    legacy[13] |= CALLER_THREAD_AUTHORITY;
    assert!(decode_process_packet(&legacy, &[]).is_err());
    let mut no_birth = packet;
    no_birth[24..32].fill(0);
    assert!(decode_process_packet(&no_birth, &[]).is_err());
}

fn authority() -> (Authority, std::os::unix::net::UnixStream) {
    let (socket, peer) = std::os::unix::net::UnixStream::pair().unwrap();
    (
        Authority(Arc::new(Inner {
            connection: Mutex::new(ClientConnection {
                socket: socket.into(),
            }),
            cancelled: Arc::new(AtomicBool::new(false)),
            broken: AtomicBool::new(false),
        })),
        peer,
    )
}

#[test]
fn an_opaque_thread_never_validates_on_a_different_issuing_connection() {
    let (first, _first_peer) = authority();
    let (second, _second_peer) = authority();
    let thread = Thread {
        authority: first.0.clone(),
        proof: 1,
        process: 900,
        thread: 901,
    };
    // This refusal precedes any socket write or receive; no server, thread,
    // timer or process schedule participates in the test.
    assert_eq!(second.validate_thread(&thread), Err(Failure::Denied));
    assert_eq!(thread.host_ids(), (900, 901));
    first.0.cancelled.store(true, Ordering::Release);
    assert_eq!(first.validate_sender(), Err(Failure::Denied));
}

#[test]
fn proof_operations_have_only_exact_typed_shapes() {
    for invalid in [
        r#"{"operation":"resolve_thread","process":1,"thread":2,"launch":3}"#,
        r#"{"operation":"validate_sender","pid":1}"#,
        r#"{"operation":"validate_thread","proof":-1}"#,
        r#"{"operation":"schedule","proof":1}"#,
    ] {
        assert!(serde_json::from_str::<Request>(invalid).is_err());
    }
    for (request, expected) in [
        (
            Request::ValidateSender {},
            r#"{"operation":"validate_sender"}"#,
        ),
        (
            Request::ResolveThread {
                process: 41,
                thread: 42,
            },
            r#"{"operation":"resolve_thread","process":41,"thread":42}"#,
        ),
        (
            Request::ValidateThread { proof: 7 },
            r#"{"operation":"validate_thread","proof":7}"#,
        ),
    ] {
        let bytes = serde_json::to_vec(&request).unwrap();
        assert_eq!(bytes, expected.as_bytes());
        assert!(serde_json::from_slice::<Request>(&bytes).is_ok());
    }
    for (reply, result) in [
        (Reply::Ready {}, "ready"),
        (Reply::Valid {}, "valid"),
        (Reply::Denied {}, "denied"),
        (Reply::Unavailable {}, "unavailable"),
    ] {
        let expected = format!(r#"{{"result":"{result}"}}"#);
        assert_eq!(serde_json::to_vec(&reply).unwrap(), expected.as_bytes());
        assert!(serde_json::from_str::<Reply>(&expected).is_ok());
        let extra = format!(r#"{{"result":"{result}","proof":7}}"#);
        assert!(serde_json::from_str::<Reply>(&extra).is_err());
    }
}

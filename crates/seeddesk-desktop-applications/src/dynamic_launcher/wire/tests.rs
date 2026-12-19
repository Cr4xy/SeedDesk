use super::*;

fn envelope(call: Call) -> Envelope {
    Envelope {
        service: SERVICE.into(),
        version: VERSION,
        bus_epoch: "0123456789abcdef0123456789abcdef".into(),
        sender: ":1.42".into(),
        call,
    }
}

#[test]
fn maximum_chunks_fit_the_existing_relay_without_widening_it() {
    let call = envelope(Call::Upload {
        transfer: "f".repeat(128),
        offset: (MAX_ICON_BYTES - MAX_CHUNK_BYTES) as u32,
        bytes: vec![255; MAX_CHUNK_BYTES],
    });
    let bytes = call.encode().unwrap();
    assert!(bytes.len() < seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES);
    assert_eq!(Envelope::decode(&bytes).unwrap().call, call.call);
    let reply = Reply::Blob {
        offset: 0,
        bytes: vec![255; MAX_CHUNK_BYTES],
        done: false,
    };
    let bytes = reply.encode().unwrap();
    assert_eq!(Reply::decode(&bytes).unwrap(), reply);
}

#[test]
fn malformed_versions_senders_paths_and_extra_fields_are_refused() {
    let mut request = envelope(Call::Capabilities);
    request.version += 1;
    assert!(request.encode().is_err());
    request.version = VERSION;
    for sender in ["", ":", ":1", ":1.", "org.example.Browser", ":1/2.3"] {
        request.sender = sender.into();
        assert!(request.encode().is_err(), "{sender}");
    }
    for path in [
        "/org/freedesktop/portal/desktop/request/",
        "/org/freedesktop/portal/desktop/request/1_42/",
        "/org/freedesktop/portal/desktop/request/1_42/../outside",
    ] {
        assert!(envelope(Call::CancelRequest {
            request_handle: path.into()
        })
        .encode()
        .is_err());
    }
    let mut value = serde_json::to_value(envelope(Call::Capabilities)).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("application_id".into(), "trusted".into());
    assert!(Envelope::decode(&serde_json::to_vec(&value).unwrap()).is_err());
}

#[test]
fn upload_and_reply_claims_cannot_exceed_declared_transfer_budgets() {
    assert!(envelope(Call::BeginUpload {
        kind: BlobKind::Icon,
        bytes: MAX_ICON_BYTES as u32 + 1
    })
    .encode()
    .is_err());
    assert!(envelope(Call::BeginUpload {
        kind: BlobKind::DesktopEntry,
        bytes: MAX_ENTRY_BYTES as u32 + 1
    })
    .encode()
    .is_err());
    assert!(envelope(Call::Upload {
        transfer: "owned".into(),
        offset: u32::MAX,
        bytes: vec![1]
    })
    .encode()
    .is_err());
    for reply in [
        Reply::Capabilities {
            supported_launcher_types: 4,
        },
        Reply::Icon {
            transfer: "icon".into(),
            bytes: MAX_ICON_BYTES as u32 + 1,
            format: "png".into(),
            size: 512,
        },
        Reply::Icon {
            transfer: "icon".into(),
            bytes: 32,
            format: "svg".into(),
            size: 512,
        },
        Reply::Icon {
            transfer: "icon".into(),
            bytes: 32,
            format: "png".into(),
            size: 513,
        },
        Reply::DesktopEntry {
            transfer: "entry".into(),
            bytes: MAX_ENTRY_BYTES as u32 + 1,
        },
        Reply::Blob {
            offset: 0,
            bytes: vec![0; MAX_CHUNK_BYTES + 1],
            done: true,
        },
        Reply::Blob {
            offset: 0,
            bytes: vec![],
            done: false,
        },
    ] {
        assert!(reply.encode().is_err());
        assert!(Reply::decode(&serde_json::to_vec(&reply).unwrap()).is_err());
    }
}

#[test]
fn serial_prefixed_approval_tokens_round_trip_at_the_authority_boundary() {
    let token = format!("0000000000000002.{}", "a".repeat(128));
    let reply = Reply::Prepared {
        name: "Site".into(),
        token: token.clone(),
    };
    assert_eq!(Reply::decode(&reply.encode().unwrap()).unwrap(), reply);
    let call = envelope(Call::Install {
        token,
        desktop_file_id: "org.example.Browser.Site.desktop".into(),
        entry_transfer: "entry".into(),
    });
    assert_eq!(
        Envelope::decode(&call.encode().unwrap()).unwrap().call,
        call.call
    );
    for token in [
        "0000000000000000.abcdefghijklmnop",
        "0000000000000002.short",
        "caller-entropy-only",
    ] {
        assert!(!install_token(token));
    }
}

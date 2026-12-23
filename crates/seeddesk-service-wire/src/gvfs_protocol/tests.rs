//! Framing uses deterministic buffered socket inputs and an injected deadline.
use super::*;
use std::{
    io::Write,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    time::Duration,
};
fn send_rights(stream: &UnixStream, bytes: &[u8], fds: &[&OwnedFd]) {
    use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    let fds = fds.iter().map(|fd| fd.as_fd()).collect::<Vec<_>>();
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(128))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
    assert_eq!(
        sendmsg(
            stream,
            &[std::io::IoSlice::new(bytes)],
            &mut control,
            SendFlags::NOSIGNAL
        )
        .unwrap(),
        bytes.len()
    );
}
#[test]
fn same_account_framing_owns_one_directory_capability() {
    let (tx, rx) = UnixStream::pair().unwrap();
    let fd: OwnedFd = std::fs::File::open("/").unwrap().into();
    socket::write_frame_with_budget(&tx, &Request::Snapshot, Some(&fd), &mut || Duration::MAX)
        .unwrap();
    let (request, received): (Request, _) =
        socket::read_frame_with_budget(&rx, &mut || Duration::MAX).unwrap();
    assert!(matches!(request, Request::Snapshot));
    let received = received.unwrap();
    let metadata = std::fs::File::from(received).metadata().unwrap();
    assert!(metadata.is_dir());
    // SAFETY: getuid reads account identity and cannot fail.
    let uid = rustix::process::getuid().as_raw();
    assert!(peer_is(&tx, uid));
    assert!(!peer_is(&tx, uid.wrapping_add(1)));
}
#[test]
fn short_header_oversize_and_secret_json_errors_are_rejected() {
    let (mut tx, rx) = UnixStream::pair().unwrap();
    tx.write_all(&[1, 2]).unwrap();
    tx.shutdown(std::net::Shutdown::Write).unwrap();
    assert!(socket::read_frame_with_budget::<Request>(&rx, &mut || Duration::MAX).is_err());
    let mut oversize = ((MAX_PACKET + 1) as u32).to_le_bytes().as_slice().to_vec();
    assert!(read_packet::<Request>(&mut &oversize[..]).is_err());
    oversize.clear();
    let body = br#"{"operation":"answer","password":"private-test-secret"}"#;
    oversize.extend((body.len() as u32).to_le_bytes());
    oversize.extend(body);
    let error = read_packet::<Request>(&mut &oversize[..]).unwrap_err();
    assert!(!error.contains("private-test-secret"));
}
#[test]
fn extra_rights_and_truncated_ancillary_data_never_escape() {
    let (tx, rx) = UnixStream::pair().unwrap();
    let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
    let body = serde_json::to_vec(&Request::Snapshot).unwrap();
    let mut packet = (body.len() as u32).to_le_bytes().to_vec();
    packet.extend(body);
    send_rights(&tx, &packet, &[&fd, &fd]);
    assert!(socket::read_frame_with_budget::<Request>(&rx, &mut || Duration::MAX).is_err());
    let (tx, rx) = UnixStream::pair().unwrap();
    send_rights(&tx, &packet, &vec![&fd; 128]);
    assert!(socket::read_frame_with_budget::<Request>(&rx, &mut || Duration::MAX).is_err());
}
#[test]
fn header_and_body_do_not_restart_the_absolute_budget() {
    let (tx, rx) = UnixStream::pair().unwrap();
    socket::write_frame_with_budget(&tx, &Request::Snapshot, None, &mut || Duration::MAX).unwrap();
    let mut reads = 0;
    let mut budget = || {
        reads += 1;
        if reads == 1 {
            Duration::MAX
        } else {
            Duration::ZERO
        }
    };
    let error = socket::read_frame_with_budget::<Request>(&rx, &mut budget).unwrap_err();
    assert!(error.contains("in time"));
}

#[test]
fn lease_shutdown_and_drop_end_duplicate_descriptor_lifetimes() {
    for explicit in [false, true] {
        let (lease, peer) = Lease::pair().unwrap();
        let duplicate = rustix::io::dup(lease.as_fd()).unwrap();
        let peer = UnixStream::from(peer);
        assert!(
            !seeddesk_wait::ready(&peer, seeddesk_wait::Interest::Ended, &seeddesk_wait::Now)
                .unwrap()
        );
        if explicit {
            lease.end();
            assert!(seeddesk_wait::ready(
                &peer,
                seeddesk_wait::Interest::Ended,
                &seeddesk_wait::Now
            )
            .unwrap());
        }
        drop(lease);
        // A fork inherits another descriptor referring to the same socket.
        // Keep that copy open while checking the peer's terminal observation.
        assert!(
            seeddesk_wait::ready(&peer, seeddesk_wait::Interest::Ended, &seeddesk_wait::Now)
                .unwrap()
        );
        drop(duplicate);
    }
}

#[test]
fn optional_operation_frames_keep_legacy_reply_fields_unchanged() {
    let service = "a".repeat(32);
    let snapshot = Snapshot {
        service: service.clone(),
        revision: 1,
        readiness: Readiness::Ready,
        bridge: None,
        devices: Vec::new(),
        discovery: Completeness::Complete,
        mounts: Vec::new(),
        imports: Vec::new(),
    };
    let capabilities = CapabilitiesReply {
        service: service.clone(),
        leased_enumeration_version: 1,
        reserved_mount_version: 1,
    };
    let reservation = ReservationReply {
        snapshot: snapshot.clone(),
        attempt: Handle {
            service: service.clone(),
            id: "b".repeat(32),
            epoch: 1,
        },
    };
    let (tx, rx) = UnixStream::pair().unwrap();
    let (lease, peer) = Lease::pair().unwrap();
    socket::write_frame_with_budget(
        &tx,
        &Request::ReserveMountAttempt { service },
        Some(&peer),
        &mut || Duration::MAX,
    )
    .unwrap();
    let (request, received): (Request, _) =
        socket::read_frame_with_budget(&rx, &mut || Duration::MAX).unwrap();
    assert!(matches!(request, Request::ReserveMountAttempt { .. }));
    assert!(received.is_some());
    socket::write_frame_with_budget(&tx, &capabilities, None, &mut || Duration::MAX).unwrap();
    let (reply, descriptor): (CapabilitiesReply, _) =
        socket::read_frame_with_budget(&rx, &mut || Duration::MAX).unwrap();
    assert_eq!(reply, capabilities);
    assert!(descriptor.is_none());
    socket::write_frame_with_budget(&tx, &reservation, None, &mut || Duration::MAX).unwrap();
    let (reply, descriptor): (ReservationReply, _) =
        socket::read_frame_with_budget(&rx, &mut || Duration::MAX).unwrap();
    assert_eq!(reply.attempt, reservation.attempt);
    assert!(descriptor.is_none());
    let legacy = Reply {
        snapshot,
        failure: None,
        mount: None,
        enumeration: None,
        import: None,
    };
    let value = serde_json::to_value(&legacy).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 5);
    assert_eq!(value["snapshot"].as_object().unwrap().len(), 8);
    assert!(serde_json::from_value::<Reply>(value).is_ok());
    assert!(serde_json::from_value::<Reply>(serde_json::to_value(capabilities).unwrap()).is_err());
    lease.end();
}

#[test]
fn capability_cache_reprobes_new_incarnations_and_old_owner_eof_requires_restart() {
    let mut cache = None;
    let probes = std::cell::Cell::new(0);
    for service in ["a".repeat(32), "a".repeat(32), "b".repeat(32)] {
        let support = socket::cached_capabilities(&mut cache, &service, || {
            probes.set(probes.get() + 1);
            Ok(CapabilitiesReply {
                service: service.clone(),
                leased_enumeration_version: 1,
                reserved_mount_version: 1,
            })
        })
        .unwrap();
        assert_eq!(support.service, service);
    }
    assert_eq!(probes.get(), 2);
    let error = socket::cached_capabilities(&mut cache, &"c".repeat(32), || {
        Err("The connection ended during its message.".into())
    })
    .unwrap_err();
    assert!(error.contains("Restart SeedDesk"));
    assert!(cache.is_none());
}

#[test]
fn the_service_is_a_socket_file_in_the_accounts_runtime_directory() {
    use std::os::{linux::net::SocketAddrExt, unix::fs::MetadataExt};
    let address = socket_address().unwrap();
    assert!(address.as_abstract_name().is_none());
    let uid = std::fs::metadata("/proc/self").unwrap().uid();
    assert_eq!(
        address.as_pathname(),
        Some(crate::user_service_socket::runtime_socket_path(uid, SOCKET_NAME).as_path())
    );
    assert_eq!(SOCKET_NAME, "seeddesk-session-gvfs");
}

#[test]
fn an_entry_carries_its_date_and_older_entries_without_one_still_read() {
    let mut entry = Entry {
        name: "a.jpg".into(),
        display_name: "a.jpg".into(),
        kind: ObjectKind::File,
        size: Some(3),
        modified: Some(1_700_000_000),
    };
    let written = serde_json::to_string(&entry).unwrap();
    assert_eq!(serde_json::from_str::<Entry>(&written).unwrap(), entry);
    entry.modified = None;
    let dateless = r#"{"name":"a.jpg","display_name":"a.jpg","kind":"file","size":3}"#;
    assert_eq!(serde_json::from_str::<Entry>(dateless).unwrap(), entry);
    assert_eq!(serde_json::to_string(&entry).unwrap(), dateless);
}

#[test]
fn a_listing_goes_on_at_any_offset() {
    let handle = Handle {
        service: "a".repeat(32),
        id: "b".repeat(32),
        epoch: 1,
    };
    for offset in [1, 4096, 4097, 1_000_000, u32::MAX] {
        let request = Request::EnumerateLeased {
            object: ObjectRef {
                mount: handle.clone(),
                relative_path: "DCIM/Camera".into(),
            },
            cursor: Some(ListingCursor {
                handle: handle.clone(),
                offset,
            }),
        };
        assert_eq!(request.validate(), Ok(()), "{offset}");
    }
}

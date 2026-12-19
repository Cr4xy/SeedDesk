//! Lifetime custody is driven by explicit kernel shutdown and native completions.
use super::tests::{caps as capabilities, entries, object as object_at, shared_custody as shared};
use super::*;
use std::{
    io::Write,
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::net::{UnixDatagram, UnixStream},
    },
};

fn ready_mount(service: &mut Service) -> Handle {
    let handle = service.identity();
    service.mounts.insert(
        handle.clone(),
        MountRecord {
            view: Mount {
                handle: handle.clone(),
                device: None,
                title: "Ready source".into(),
                transport: Transport::Smb,
                readiness: Readiness::Ready,
                actual_root: None,
                challenge: None,
                capabilities: capabilities(),
            },
            native_exported: true,
            unmounting: false,
            revoked: false,
        },
    );
    handle
}

fn object(handle: &Handle) -> ObjectRef {
    object_at(handle, "")
}

fn enumeration(object: &ObjectRef, count: usize) -> Enumeration {
    Enumeration {
        object: object.clone(),
        entries: entries(count),
        cursor: None,
        completeness: Completeness::Complete,
    }
}

#[track_caller]
fn lease() -> (UnixStream, Arc<LeaseEndpoint>) {
    let (caller, service) = UnixStream::pair().unwrap();
    let endpoint = runtime::lease_endpoint(service.into()).unwrap();
    assert!(!runtime::lease_ended(&endpoint));
    (caller, endpoint)
}

#[track_caller]
fn reserve(service: &Shared) -> (UnixStream, Handle) {
    let (caller, endpoint) = UnixStream::pair().unwrap();
    let expected = service.lock().unwrap().service.clone();
    let reservation = requests::reserve(service, expected, Some(endpoint.into())).unwrap();
    (caller, reservation.attempt)
}

fn mount_request(attempt: &Handle) -> Request {
    Request::MountReserved {
        attempt: attempt.clone(),
        transport: Transport::Smb,
        uri: "smb://server/share".into(),
        title: "Share".into(),
        interactive: false,
    }
}

#[track_caller]
fn assert_stale(reply: Reply) {
    assert_eq!(reply.failure.unwrap().kind, FailureKind::Stale);
    assert!(reply.mount.is_none());
}

#[track_caller]
fn dispatch_ok(shared: &Shared, request: Request) -> Reply {
    let reply = requests::dispatch(shared, request, None);
    assert!(reply.failure.is_none());
    reply
}

#[track_caller]
fn framed_request(shared: &Shared, request: &Request, descriptor: Option<&OwnedFd>) -> UnixStream {
    let (mut caller, mut provider) = UnixStream::pair().unwrap();
    wire::write_frame(&mut caller, request, descriptor, &wire::FRAME_CLOCK).unwrap();
    assert!(!runtime::serve_connection(shared, &mut provider));
    caller
}

#[track_caller]
fn framed_reply<T: serde::de::DeserializeOwned>(
    shared: &Shared,
    request: &Request,
    descriptor: Option<&OwnedFd>,
) -> T {
    let mut caller = framed_request(shared, request, descriptor);
    let (reply, fd): (T, _) = wire::read_frame(&mut caller).unwrap();
    assert!(fd.is_none());
    reply
}

#[track_caller]
fn pending_unmount(service: &Service, target: &Handle) -> u64 {
    service
        .pending
        .iter()
        .find_map(|(ticket, pending)| match pending {
            Pending::Unmount {
                handle,
                reply: None,
            } if handle == target => Some(*ticket),
            _ => None,
        })
        .unwrap()
}

fn unmounted_event(ticket: u64, handle: Handle, failure: Option<Failure>) -> Event {
    Event::Unmounted {
        ticket,
        handle,
        failure,
        receipt: None,
    }
}

#[track_caller]
fn assert_ended(stream: &UnixStream, expected: bool) {
    assert_eq!(
        seeddesk_wait::ready(stream, seeddesk_wait::Interest::Ended, &seeddesk_wait::Now).unwrap(),
        expected
    );
}

#[test]
fn snapshot_subscriptions_follow_changes_and_end_with_the_observer() {
    let (shared, _) = shared();
    let (mut caller, mut provider) = UnixStream::pair().unwrap();
    struct Closing(UnixStream);
    impl Drop for Closing {
        fn drop(&mut self) {
            let _ = self.0.shutdown(Shutdown::Both);
        }
    }
    std::thread::scope(|scope| {
        let shared = &shared;
        let worker = scope.spawn(move || runtime::serve_connection(shared, &mut provider));
        // On an assertion failure this closes the connection before the
        // scope joins the provider, so no observer outlives the fixture.
        let closing = Closing(caller.try_clone().unwrap());
        wire::write_frame(&mut caller, &Request::Subscribe, None, &wire::FRAME_CLOCK).unwrap();
        let (first, descriptor): (Reply, _) = wire::read_frame(&mut caller).unwrap();
        assert!(descriptor.is_none());
        assert_eq!(first.snapshot.revision, 0);
        {
            let mut service = shared.lock().unwrap();
            service.discovery = Completeness::Complete;
            service.changed();
        }
        let (next, descriptor): (Reply, _) = wire::read_frame(&mut caller).unwrap();
        assert!(descriptor.is_none());
        assert_eq!(next.snapshot.revision, 1);
        assert_eq!(next.snapshot.discovery, Completeness::Complete);
        drop(closing);
        assert!(!worker.join().unwrap());
    });
}

#[test]
fn service_frames_keep_optional_replies_separate_and_reclaim_failed_reservations() {
    let (shared, host) = shared();
    let revision = shared.lock().unwrap().revision;
    let support: CapabilitiesReply = framed_reply(&shared, &Request::Capabilities, None);
    assert_eq!(support.service, shared.lock().unwrap().service);
    assert_eq!(support.leased_enumeration_version, 1);
    assert_eq!(support.reserved_mount_version, 1);
    let legacy: serde_json::Value = framed_reply(&shared, &Request::Snapshot, None);
    assert_eq!(legacy.as_object().unwrap().len(), 5);
    assert_eq!(legacy["snapshot"].as_object().unwrap().len(), 8);
    assert!(serde_json::from_value::<Reply>(legacy).is_ok());

    let request = Request::ReserveMountAttempt {
        service: support.service.clone(),
    };
    let (lease, peer) = wire::Lease::pair().unwrap();
    let reserved: ReservationReply = framed_reply(&shared, &request, Some(&peer));
    assert_eq!(reserved.attempt.service, support.service);
    assert_eq!(reserved.snapshot.service, support.service);
    assert!(shared
        .lock()
        .unwrap()
        .reserved_attempts
        .contains_key(&reserved.attempt));
    lease.end();
    {
        let mut service = shared.lock().unwrap();
        let observed = service.observed_leases();
        assert_eq!(observed.len(), 1);
        assert!(runtime::lease_ended(&observed[0].1));
        service.end_lease(&observed[0].0);
        assert!(service.reserved_attempts.is_empty());
    }
    for descriptor in [None, Some(std::fs::File::open("/").unwrap().into())] {
        let mut caller = framed_request(&shared, &request, descriptor.as_ref());
        assert!(wire::read_frame::<ReservationReply>(&mut caller).is_err());
        assert!(shared.lock().unwrap().reserved_attempts.is_empty());
    }
    let (lease, peer) = wire::Lease::pair().unwrap();
    let mut caller = framed_request(
        &shared,
        &Request::ReserveMountAttempt {
            service: "f".repeat(32),
        },
        Some(&peer),
    );
    assert!(wire::read_frame::<ReservationReply>(&mut caller).is_err());
    assert!(shared.lock().unwrap().reserved_attempts.is_empty());
    drop(lease);

    let (_lease, peer) = wire::Lease::pair().unwrap();
    let (mut caller, mut provider) = UnixStream::pair().unwrap();
    wire::write_frame(&mut caller, &request, Some(&peer), &wire::FRAME_CLOCK).unwrap();
    caller.shutdown(Shutdown::Read).unwrap();
    let previous_sequence = shared.lock().unwrap().sequence;
    assert!(!runtime::serve_connection(&shared, &mut provider));
    assert_eq!(shared.lock().unwrap().sequence, previous_sequence + 1);
    assert!(shared.lock().unwrap().reserved_attempts.is_empty());
    assert_eq!(shared.lock().unwrap().revision, revision);
    assert!(host.commands.lock().unwrap().is_empty());
}

#[test]
fn reserved_mount_replay_survives_a_lost_socket_reply_without_fresh_admission() {
    let (shared, host) = shared();
    let (lease, attempt) = reserve(&shared);
    let request = mount_request(&attempt);
    let (mut caller, mut provider) = UnixStream::pair().unwrap();
    wire::write_frame(&mut caller, &request, None, &wire::FRAME_CLOCK).unwrap();
    caller.shutdown(Shutdown::Read).unwrap();
    assert!(!runtime::serve_connection(&shared, &mut provider));
    assert_eq!(host.mounts(), 1);
    lease.shutdown(Shutdown::Both).unwrap();
    assert!(shared.lock().unwrap().observed_leases().is_empty());

    let reply: Reply = framed_reply(&shared, &request, None);
    assert!(reply.failure.is_none());
    let mount = reply.mount.unwrap();
    assert_eq!(host.mounts(), 1);
    for field in 0..5 {
        let mut different = request.clone();
        let Request::MountReserved {
            attempt,
            transport,
            uri,
            title,
            interactive,
        } = &mut different
        else {
            unreachable!();
        };
        match field {
            0 => attempt.service = "f".repeat(32),
            1 => {
                *transport = Transport::Dav;
                *uri = "dav://server/share".into();
            }
            2 => *uri = "smb://other/share".into(),
            3 => *title = "Another share".into(),
            _ => *interactive = true,
        }
        assert_stale(framed_reply(&shared, &different, None));
    }
    assert_eq!(host.mounts(), 1);
    shared.lock().unwrap().event(Event::Gone { handle: mount });
    assert_stale(framed_reply(&shared, &request, None));
    assert_eq!(host.mounts(), 1);
}

#[test]
fn leased_pages_fence_descriptors_objects_and_failed_delivery_to_the_exact_scan() {
    let (shared, host) = shared();
    let object = object(&ready_mount(&mut shared.lock().unwrap()));
    for descriptor in [None, Some(std::fs::File::open("/").unwrap().into())] {
        let mut caller = framed_request(
            &shared,
            &Request::EnumerateLeased {
                object: object.clone(),
                cursor: None,
            },
            descriptor.as_ref(),
        );
        let (reply, _): (Reply, _) = wire::read_frame(&mut caller).unwrap();
        assert!(reply.failure.is_some());
        assert!(shared.lock().unwrap().pending.is_empty());
    }
    let (_caller, endpoint) = lease();
    let first = shared
        .lock()
        .unwrap()
        .retain_leased_listing(enumeration(&object, PAGE_SIZE * 2 + 1), Some(endpoint))
        .cursor
        .unwrap();
    let (_other, endpoint) = lease();
    let other = shared
        .lock()
        .unwrap()
        .retain_leased_listing(enumeration(&object, PAGE_SIZE + 1), Some(endpoint))
        .cursor
        .unwrap();
    let mut changed = object.clone();
    changed.relative_path = "different".into();
    let (_lease, peer) = wire::Lease::pair().unwrap();
    for (object, cursor, descriptor) in [
        (changed, first.clone(), None),
        (
            object.clone(),
            ListingCursor {
                handle: Handle {
                    service: "f".repeat(32),
                    ..first.handle.clone()
                },
                offset: first.offset,
            },
            None,
        ),
        (object.clone(), first.clone(), Some(&peer)),
    ] {
        let mut caller = framed_request(
            &shared,
            &Request::EnumerateLeased {
                object,
                cursor: Some(cursor),
            },
            descriptor,
        );
        let (reply, _): (Reply, _) = wire::read_frame(&mut caller).unwrap();
        assert!(reply.failure.is_some());
        assert!(reply.enumeration.is_none());
        assert_eq!(shared.lock().unwrap().listings.len(), 2);
    }
    let (mut caller, mut provider) = UnixStream::pair().unwrap();
    wire::write_frame(
        &mut caller,
        &Request::EnumerateLeased {
            object: object.clone(),
            cursor: Some(first.clone()),
        },
        None,
        &wire::FRAME_CLOCK,
    )
    .unwrap();
    caller.shutdown(Shutdown::Read).unwrap();
    assert!(!runtime::serve_connection(&shared, &mut provider));
    let service = shared.lock().unwrap();
    assert!(!service.listings.contains_key(&first.handle));
    assert!(!service.listing_leases.contains_key(&first.handle));
    assert!(service.listings.contains_key(&other.handle));
    assert!(service.listing_leases.contains_key(&other.handle));
    assert!(host.commands.lock().unwrap().is_empty());
}

#[test]
fn abandoned_enumerations_keep_native_slots_until_each_completion() {
    let (shared, host) = shared();
    let object = object(&ready_mount(&mut shared.lock().unwrap()));
    let mut receivers = Vec::new();
    for _ in 0..8 {
        let (caller, endpoint) = lease();
        let mut service = shared.lock().unwrap();
        let receiver = service
            .begin_enumeration(object.clone(), Some(endpoint))
            .unwrap();
        let ticket = service.ticket;
        receivers.push((ticket, receiver));
        caller.shutdown(Shutdown::Both).unwrap();
    }
    {
        let mut service = shared.lock().unwrap();
        let observed = service.observed_leases();
        assert_eq!(observed.len(), 8);
        for (key, endpoint) in observed {
            assert!(runtime::lease_ended(&endpoint));
            service.end_lease(&key);
        }
        assert_eq!(service.pending.len(), 8);
        assert!(service.pending.values().all(|pending| matches!(
            pending,
            Pending::Enumeration {
                lease: None,
                abandoned: true,
                ..
            }
        )));
    }
    let (_caller, endpoint) = UnixStream::pair().unwrap();
    let blocked = requests::dispatch(
        &shared,
        Request::EnumerateLeased {
            object: object.clone(),
            cursor: None,
        },
        Some(endpoint.into()),
    );
    assert_eq!(blocked.failure.unwrap().kind, FailureKind::Limit);
    assert_eq!(host.commands.lock().unwrap().len(), 8);
    for (index, (ticket, receiver)) in receivers.into_iter().enumerate() {
        let mut service = shared.lock().unwrap();
        assert!(service
            .event(Event::Enumerated {
                ticket,
                enumeration: enumeration(&object, PAGE_SIZE + 1),
            })
            .is_empty());
        assert_eq!(service.pending.len(), 7 - index);
        assert!(service.listings.is_empty());
        assert!(service.listing_leases.is_empty());
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }
    assert!(host
        .commands
        .lock()
        .unwrap()
        .iter()
        .all(|command| matches!(command, Command::Enumerate { .. })));
    let (_caller, endpoint) = lease();
    let mut service = shared.lock().unwrap();
    let receiver = service
        .begin_enumeration(object.clone(), Some(endpoint))
        .unwrap();
    assert_eq!(service.pending.len(), 1);
    let ticket = service.ticket;
    service.event(Event::Enumerated {
        ticket,
        enumeration: enumeration(&object, 1),
    });
    assert_eq!(receiver.try_recv().unwrap().entries.len(), 1);
    assert!(service.pending.is_empty());
    assert_eq!(host.commands.lock().unwrap().len(), 9);
}

#[test]
fn listing_lease_end_and_final_page_release_only_the_exact_listing() {
    let (shared, host) = shared();
    let object = object(&ready_mount(&mut shared.lock().unwrap()));
    let (caller, endpoint) = lease();
    let first = shared
        .lock()
        .unwrap()
        .retain_leased_listing(enumeration(&object, PAGE_SIZE + 1), Some(endpoint));
    let first_cursor = first.cursor.unwrap();
    let (other_caller, other_endpoint) = lease();
    let other = shared
        .lock()
        .unwrap()
        .retain_leased_listing(enumeration(&object, PAGE_SIZE + 1), Some(other_endpoint));
    let other_cursor = other.cursor.unwrap();
    caller.shutdown(Shutdown::Both).unwrap();
    {
        let mut service = shared.lock().unwrap();
        assert_eq!(service.listings.len(), 2);
        assert!(runtime::lease_ended(
            service.listing_leases.get(&first_cursor.handle).unwrap()
        ));
        assert!(!runtime::lease_ended(
            service.listing_leases.get(&other_cursor.handle).unwrap()
        ));
        service.end_lease(&LeaseKey::Listing(first_cursor.handle.clone()));
        service.end_lease(&LeaseKey::Listing(first_cursor.handle.clone()));
        assert_eq!(service.listings.len(), 1);
        assert_eq!(service.listing_leases.len(), 1);
        assert!(service.listings.contains_key(&other_cursor.handle));
    }
    assert_stale(requests::dispatch(
        &shared,
        Request::EnumerateLeased {
            object: object.clone(),
            cursor: Some(first_cursor),
        },
        None,
    ));
    let final_page = requests::dispatch(
        &shared,
        Request::EnumerateLeased {
            object: object.clone(),
            cursor: Some(other_cursor.clone()),
        },
        None,
    );
    assert!(final_page.failure.is_none());
    let final_page = final_page.enumeration.unwrap();
    assert_eq!(final_page.entries.len(), 1);
    assert_eq!(final_page.entries[0].name, PAGE_SIZE.to_string());
    assert!(final_page.cursor.is_none());
    assert_eq!(final_page.completeness, Completeness::Complete);
    assert_ended(&other_caller, true);
    {
        let mut service = shared.lock().unwrap();
        service.end_lease(&LeaseKey::Listing(other_cursor.handle.clone()));
        service.end_lease(&LeaseKey::Listing(other_cursor.handle.clone()));
        assert!(service.listings.is_empty());
        assert!(service.listing_leases.is_empty());
    }
    assert_stale(requests::dispatch(
        &shared,
        Request::EnumerateLeased {
            object,
            cursor: Some(other_cursor),
        },
        None,
    ));
    assert!(host.commands.lock().unwrap().is_empty());
}

#[test]
fn retired_reservations_never_replay_after_more_than_the_attempt_limit() {
    let (shared, host) = shared();
    let mut retired = Vec::new();
    for failed_release in [false, true] {
        for _ in 0..257 {
            let (_caller, attempt) = reserve(&shared);
            let request = mount_request(&attempt);
            let mount = dispatch_ok(&shared, request.clone()).mount.unwrap();
            let mounts = host.mounts();
            assert_eq!(
                dispatch_ok(&shared, request.clone()).mount,
                Some(mount.clone())
            );
            let mut conflicting = request.clone();
            if let Request::MountReserved { uri, .. } = &mut conflicting {
                *uri = "smb://other/share".into();
            }
            assert_stale(requests::dispatch(&shared, conflicting, None));
            assert_eq!(host.mounts(), mounts);
            if failed_release {
                shared.lock().unwrap().event(Event::MountFailed {
                    handle: mount.clone(),
                    retained: false,
                    failure: Failure::new(FailureKind::Permission, "Access denied."),
                });
                let release = Request::Unmount { mount };
                dispatch_ok(&shared, release.clone());
                dispatch_ok(&shared, release);
            } else {
                shared.lock().unwrap().event(Event::Gone { handle: mount });
            }
            let service = shared.lock().unwrap();
            assert!(service.mounts.is_empty());
            assert!(service.reserved_attempts.is_empty());
            retired.push(request);
        }
    }
    assert_eq!(host.mounts(), 514);
    for request in retired {
        assert_stale(requests::dispatch(&shared, request, None));
    }
    assert_eq!(host.mounts(), 514);
    assert!(shared.lock().unwrap().reserved_attempts.is_empty());
}

#[test]
fn ended_reservation_leases_cannot_start_native_mounts() {
    let (shared, host) = shared();
    let (caller, attempt) = reserve(&shared);
    caller.shutdown(Shutdown::Both).unwrap();
    {
        let mut service = shared.lock().unwrap();
        let observed = service.observed_leases();
        assert_eq!(observed.len(), 1);
        let (key, endpoint) = &observed[0];
        assert!(matches!(key, LeaseKey::Reservation(handle) if handle == &attempt));
        assert!(runtime::lease_ended(endpoint));
        service.end_lease(key);
        service.end_lease(key);
        assert!(service.reserved_attempts.is_empty());
    }
    assert_stale(requests::dispatch(&shared, mount_request(&attempt), None));
    let (caller, attempt) = reserve(&shared);
    caller.shutdown(Shutdown::Both).unwrap();
    assert_stale(requests::dispatch(&shared, mount_request(&attempt), None));
    assert!(shared.lock().unwrap().reserved_attempts.is_empty());
    assert_eq!(host.mounts(), 0);
    assert!(host.commands.lock().unwrap().is_empty());
}

#[test]
fn starting_revocation_holds_capacity_until_exact_native_terminal() {
    let (shared, host) = shared();
    let (_caller, attempt) = reserve(&shared);
    let first = requests::dispatch(&shared, mount_request(&attempt), None)
        .mount
        .unwrap();
    let unmount = Request::Unmount {
        mount: first.clone(),
    };
    dispatch_ok(&shared, unmount.clone());
    dispatch_ok(&shared, unmount);
    let commands = host.commands.lock().unwrap().len();
    let replay = requests::dispatch(&shared, mount_request(&attempt), None);
    assert!(replay.snapshot.mounts.is_empty());
    assert_stale(replay);
    assert_eq!(host.commands.lock().unwrap().len(), commands);
    assert_eq!(shared.lock().unwrap().reserved_attempts.len(), 1);
    {
        let mut service = shared.lock().unwrap();
        let record = service.mounts.get(&first).unwrap();
        assert!(record.revoked);
        assert!(record.view.challenge.is_none());
        assert!(service.snapshot().mounts.is_empty());
        for _ in 1..MAX_MOUNTS {
            ready_mount(&mut service);
        }
        assert_eq!(service.mounts.len(), MAX_MOUNTS);
    }
    let (_caller, waiting) = reserve(&shared);
    let request = mount_request(&waiting);
    assert_eq!(
        requests::dispatch(&shared, request.clone(), None)
            .failure
            .unwrap()
            .kind,
        FailureKind::Limit
    );
    assert_eq!(host.mounts(), 1);
    shared.lock().unwrap().event(Event::MountFailed {
        handle: first.clone(),
        retained: false,
        failure: Failure::new(FailureKind::Cancelled, "Connection cancelled."),
    });
    assert!(!shared.lock().unwrap().mounts.contains_key(&first));
    assert!(!shared
        .lock()
        .unwrap()
        .reserved_attempts
        .contains_key(&attempt));
    let second = requests::dispatch(&shared, request, None).mount.unwrap();
    let unmount = Request::Unmount {
        mount: second.clone(),
    };
    dispatch_ok(&shared, unmount.clone());
    let mut service = shared.lock().unwrap();
    assert!(service
        .event(Event::Mounted {
            handle: second.clone(),
            advertised_root: Some("/runtime/gvfs/late-source".into()),
            capabilities: capabilities(),
        })
        .is_empty());
    let record = service.mounts.get(&second).unwrap();
    assert!(record.revoked && record.native_exported && record.unmounting);
    assert!(record.view.actual_root.is_none());
    assert_eq!(service.mounts.len(), MAX_MOUNTS);
    assert!(service
        .snapshot()
        .mounts
        .iter()
        .all(|mount| mount.handle != second));
    let cleanup = pending_unmount(&service, &second);
    assert!(host.commands.lock().unwrap().iter().any(|command| matches!(
        command,
        Command::Unmount { ticket, handle } if *ticket == cleanup && handle == &second
    )));
    service.event(unmounted_event(cleanup + 1, second.clone(), None));
    assert!(service.mounts.contains_key(&second));
    assert_eq!(service.mounts.len(), MAX_MOUNTS);
    assert!(service.mounts[&second].native_exported && service.mounts[&second].unmounting);
    assert!(service.pending.contains_key(&cleanup));
    service.event(unmounted_event(cleanup, first, None));
    assert!(service.mounts.contains_key(&second));
    assert_eq!(service.mounts.len(), MAX_MOUNTS);
    assert!(service.mounts[&second].native_exported && service.mounts[&second].unmounting);
    assert!(service.pending.contains_key(&cleanup));
    drop(service);
    let commands = host.commands.lock().unwrap().len();
    dispatch_ok(&shared, unmount);
    assert_eq!(host.commands.lock().unwrap().len(), commands);
    let mut service = shared.lock().unwrap();
    service.event(unmounted_event(cleanup, second.clone(), Some(busy())));
    assert!(service.mounts[&second].native_exported);
    assert!(!service.mounts[&second].unmounting);
    assert_eq!(service.mounts.len(), MAX_MOUNTS);
    drop(service);
    dispatch_ok(
        &shared,
        Request::Unmount {
            mount: second.clone(),
        },
    );
    let mut service = shared.lock().unwrap();
    let cleanup = pending_unmount(&service, &second);
    assert!(service.mounts[&second].unmounting);
    service.event(unmounted_event(cleanup, second.clone(), None));
    assert!(!service.mounts.contains_key(&second));
    assert!(!service.pending.contains_key(&cleanup));
    assert!(!service.reserved_attempts.contains_key(&waiting));
    assert_eq!(service.mounts.len(), MAX_MOUNTS - 1);
    drop(service);

    let (projecting, projection_host) = self::shared();
    let (_caller, attempt) = reserve(&projecting);
    let mount = requests::dispatch(&projecting, mount_request(&attempt), None)
        .mount
        .unwrap();
    let effects = projecting.lock().unwrap().event(Event::Mounted {
        handle: mount.clone(),
        advertised_root: Some("/runtime/gvfs/projecting-source".into()),
        capabilities: capabilities(),
    });
    assert!(matches!(
        effects.as_slice(),
        [Effect::Confirm { handle, .. }] if handle == &mount
    ));
    {
        let service = projecting.lock().unwrap();
        let record = &service.mounts[&mount];
        assert!(matches!(record.view.readiness, Readiness::Starting));
        assert!(record.native_exported);
        assert!(!record.unmounting);
        assert!(record.view.actual_root.is_none());
    }
    let unmount = Request::Unmount {
        mount: mount.clone(),
    };
    dispatch_ok(&projecting, unmount.clone());
    let cleanup = projection_host
        .commands
        .lock()
        .unwrap()
        .iter()
        .find_map(|command| match command {
            Command::Unmount { ticket, handle } if handle == &mount => Some(*ticket),
            _ => None,
        })
        .unwrap();
    {
        let mut service = projecting.lock().unwrap();
        assert_eq!(service.mounts.len(), 1);
        assert!(service.mounts[&mount].revoked && service.mounts[&mount].unmounting);
        assert!(matches!(
            service.pending.get(&cleanup),
            Some(Pending::Unmount { handle, reply: None }) if handle == &mount
        ));
        assert!(service.snapshot().mounts.is_empty());
        service.event(Event::RootConfirmed {
            handle: mount.clone(),
            root: "/shared/bridge/projecting-source".into(),
        });
        assert!(service.mounts[&mount].view.actual_root.is_none());
        assert!(matches!(
            service.mounts[&mount].view.readiness,
            Readiness::Starting
        ));
        assert!(service.snapshot().mounts.is_empty());
        assert!(service.pending.contains_key(&cleanup));
    }
    let commands = projection_host.commands.lock().unwrap().len();
    dispatch_ok(&projecting, unmount);
    assert_eq!(projection_host.commands.lock().unwrap().len(), commands);
    let mut service = projecting.lock().unwrap();
    service.event(unmounted_event(cleanup, mount, None));
    assert!(service.mounts.is_empty());
    assert!(service.pending.is_empty());
    assert!(!service.reserved_attempts.contains_key(&attempt));
    drop(service);

    let (legacy, legacy_host) = self::shared();
    let attempt = legacy.lock().unwrap().identity();
    let request = Request::MountUri {
        service: attempt.service.clone(),
        attempt,
        interactive: false,
        transport: Transport::Smb,
        uri: "smb://server/legacy".into(),
        title: "Legacy recovery".into(),
    };
    let mount = requests::dispatch(&legacy, request.clone(), None)
        .mount
        .unwrap();
    dispatch_ok(
        &legacy,
        Request::Unmount {
            mount: mount.clone(),
        },
    );
    let commands = legacy_host.commands.lock().unwrap().len();
    assert_stale(requests::dispatch(&legacy, request, None));
    assert_eq!(legacy_host.commands.lock().unwrap().len(), commands);
    assert!(legacy.lock().unwrap().mounts[&mount].revoked);
    assert_eq!(legacy.lock().unwrap().attempts.len(), 1);
}

#[test]
fn lease_descriptors_require_connected_streams_and_ignore_readable_bytes() {
    let directory = std::fs::File::open("/").unwrap();
    assert_eq!(
        runtime::lease_endpoint(directory.into())
            .err()
            .unwrap()
            .kind,
        FailureKind::Unsupported
    );
    let (datagram, _peer) = UnixDatagram::pair().unwrap();
    assert_eq!(
        runtime::lease_endpoint(datagram.into()).err().unwrap().kind,
        FailureKind::Unsupported
    );
    let (mut caller, endpoint) = lease();
    caller.write_all(b"lifetime is still live").unwrap();
    assert!(seeddesk_wait::ready(
        &endpoint.0,
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Now
    )
    .unwrap());
    assert_ended(&endpoint.0, false);
    assert!(!runtime::lease_ended(&endpoint));
    caller.shutdown(Shutdown::Both).unwrap();
    assert_ended(&endpoint.0, true);
    assert!(runtime::lease_ended(&endpoint));
}

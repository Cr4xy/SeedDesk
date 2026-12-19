//! Generic lease tests start at the authenticated pending-request boundary.
//! The generation receives real adoption/revocation events and canonical
//! deltas, but feature-specific authorization is deliberately outside this
//! fixture. Every endpoint is a real Unix socket, never a camera/device.

use super::*;
use crate::desktop_protocol::{
    DesktopServiceSocketLease, MAX_SERVICE_SOCKET_LEASES_PER_APPLICATION,
};
use crate::socket_end::EndOnDrop;
use seeddesk_test_seal::descriptors::ForkedDescriptorHolder;

fn start() -> HeadlessSession {
    HeadlessSession::start_with(HeadlessStart::default_display().capture_logs())
}

fn process(pid: u32) -> DesktopApplicationInstance {
    DesktopApplicationInstance::Process {
        pid,
        start_ticks: process_start_ticks(pid).unwrap(),
    }
}

fn me() -> DesktopApplicationInstance {
    process(std::process::id())
}

fn pair(kind: i32) -> (OwnedFd, OwnedFd) {
    let mut ends = [-1; 2];
    // SAFETY: space for both returned descriptors.
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                kind | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
                ends.as_mut_ptr(),
            )
        },
        0
    );
    // SAFETY: successful socketpair returned two new owned descriptors.
    unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) }
}

/// Stand at the broker's immutable authenticated-request boundary. A real
/// generation's service policy chooses the action after admission; these
/// tests choose generic actions directly without adding a feature service.
fn registration(
    session: &mut HeadlessSession,
    owner: DesktopApplicationInstance,
    helper: DesktopApplicationInstance,
    descriptor: OwnedFd,
) -> (u64, EndOnDrop<OwnedFd>) {
    let (caller, connection) = pair(libc::SOCK_SEQPACKET);
    let request = session.runtime.next_desktop_service_request;
    session.runtime.next_desktop_service_request += 1;
    let ending_watch = crate::compositor::service_sockets::LifetimeWatch::new(
        &session.runtime.loop_handle,
        &connection,
        helper,
        owner,
        None,
    );
    session
        .runtime
        .desktop_service_requests
        .push(PendingDesktopServiceRequest {
            ending_watch,
            request,
            lifetime: DesktopServiceLifetime::Pending,
            subscription_needs_restore: false,
            application_id: "fixture-service".into(),
            application_instance: owner,
            active_desktop: false,
            transport_retired: false,
            helper_process: helper,
            confined_caller: false,
            subject: None,
            connection: EndOnDrop::new(connection),
            descriptor: Some(EndOnDrop::new(descriptor)),
        });
    (request, EndOnDrop::new(caller))
}

fn action(session: &mut HeadlessSession, action: DesktopAction) {
    session.runtime.handle_desktop_action_with_resources(
        action,
        &mut PreparedPreferenceWrite::untagged(),
        &mut PreparedExecutableResponse::empty(),
    );
    session.settle();
}

fn adopt(session: &mut HeadlessSession, request: u64, owner: DesktopApplicationInstance) {
    action(
        session,
        DesktopAction::AdoptServiceSocket {
            request,
            application_instance: owner,
        },
    );
}

fn fact(session: &HeadlessSession, request: u64) -> DesktopServiceSocketLease {
    *session
        .runtime
        .wayland
        .desktop_service_sockets
        .iter()
        .find(|lease| lease.request == request)
        .unwrap()
}

fn live(endpoint: &OwnedFd) -> bool {
    let mut byte = 0_u8;
    // SAFETY: one writable byte, held socket, read-only and nonblocking probe.
    let result = unsafe {
        libc::recv(
            endpoint.as_raw_fd(),
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    if result < 0 {
        assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
        true
    } else {
        result != 0
    }
}

fn exchange(sender: &OwnedFd, receiver: &OwnedFd, byte: u8) {
    // SAFETY: one byte of storage, held stream endpoints, nonblocking I/O.
    assert_eq!(
        unsafe {
            libc::send(
                sender.as_raw_fd(),
                (&raw const byte).cast(),
                1,
                libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
            )
        },
        1
    );
    let mut received = 0;
    assert_eq!(
        unsafe {
            libc::recv(
                receiver.as_raw_fd(),
                (&raw mut received).cast(),
                1,
                libc::MSG_DONTWAIT,
            )
        },
        1
    );
    assert_eq!(received, byte);
}

#[test]
fn exact_request_owner_and_descriptor_are_consumed_once_and_foreign_facts_cannot_revoke() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let owner = me();
    let (socket, peer) = pair(libc::SOCK_STREAM);
    let duplicate = socket.try_clone().unwrap();
    let (request, _caller) = registration(&mut session, owner, owner, socket);
    let (other_socket, other_peer) = pair(libc::SOCK_STREAM);
    let (other_request, _other_caller) = registration(&mut session, owner, owner, other_socket);
    adopt(&mut session, request + 1000, owner);
    adopt(
        &mut session,
        request,
        DesktopApplicationInstance::Launch { serial: 987 },
    );
    assert!(session
        .runtime
        .desktop_service_requests
        .iter()
        .all(|pending| pending.descriptor.is_some()));
    assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
    session
        .runtime
        .desktop_service_requests
        .iter_mut()
        .find(|p| p.request == request)
        .unwrap()
        .active_desktop = true;
    adopt(&mut session, request, owner);
    assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
    assert!(session
        .runtime
        .desktop_service_requests
        .iter()
        .find(|p| p.request == request)
        .unwrap()
        .descriptor
        .is_some());
    session
        .runtime
        .desktop_service_requests
        .iter_mut()
        .find(|p| p.request == request)
        .unwrap()
        .active_desktop = false;
    adopt(&mut session, request, owner);
    let lease = fact(&session, request);
    assert!(session
        .runtime
        .desktop_service_requests
        .iter()
        .find(|p| p.request == request)
        .unwrap()
        .descriptor
        .is_none());
    assert!(session
        .runtime
        .desktop_service_requests
        .iter()
        .find(|p| p.request == other_request)
        .unwrap()
        .descriptor
        .is_some());
    adopt(&mut session, request, owner);
    assert_eq!(session.runtime.wayland.desktop_service_sockets, [lease]);
    for foreign in [
        DesktopServiceSocketLease {
            request: other_request,
            ..lease
        },
        DesktopServiceSocketLease {
            application_instance: DesktopApplicationInstance::Launch { serial: 987 },
            ..lease
        },
        DesktopServiceSocketLease {
            id: lease.id + 1,
            ..lease
        },
    ] {
        action(
            &mut session,
            DesktopAction::RevokeServiceSockets {
                leases: vec![foreign],
            },
        );
        assert_eq!(session.runtime.wayland.desktop_service_sockets, [lease]);
    }
    exchange(&peer, &duplicate, 42);
    let _fork = ForkedDescriptorHolder::fork();
    action(
        &mut session,
        DesktopAction::RevokeServiceSockets {
            leases: vec![lease, lease],
        },
    );
    assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
    assert!(!live(&peer));
    assert!(!live(&duplicate));
    assert!(live(&other_peer));
    adopt(&mut session, other_request, owner);
    assert!(fact(&session, other_request).id > lease.id);
}

#[test]
fn only_live_connected_unix_streams_are_adopted_and_refusals_end_duplicate_endpoints() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let owner = me();
    for kind in [libc::SOCK_SEQPACKET, libc::SOCK_DGRAM, libc::SOCK_STREAM] {
        let (socket, peer) = pair(kind);
        let duplicate = socket.try_clone().unwrap();
        if kind == libc::SOCK_STREAM {
            crate::socket_end::end_socket(&peer);
        }
        let _fork = ForkedDescriptorHolder::fork();
        let (request, _caller) = registration(&mut session, owner, owner, socket);
        adopt(&mut session, request, owner);
        assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
        assert!(session
            .runtime
            .desktop_service_requests
            .iter()
            .find(|p| p.request == request)
            .unwrap()
            .descriptor
            .is_none());
        // Linux datagram recv(MSG_DONTWAIT) can still return EAGAIN after
        // shutdown. Sending must fail in both directions for every kind,
        // including while duplicate and forked descriptors remain held.
        for endpoint in [&duplicate, &peer] {
            let byte = 1_u8;
            // SAFETY: one readable byte and a held socket, with no blocking
            // or SIGPIPE if the refusal correctly ended the endpoint.
            let sent = unsafe {
                libc::send(
                    endpoint.as_raw_fd(),
                    (&raw const byte).cast(),
                    1,
                    libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
                )
            };
            let error = io::Error::last_os_error();
            assert_eq!(sent, -1, "refused socket kind {kind} can still send");
            assert_eq!(error.raw_os_error(), Some(libc::EPIPE), "kind {kind}");
        }
        if kind != libc::SOCK_DGRAM {
            assert!(!live(&duplicate), "kind {kind}");
        }
        session
            .runtime
            .answer_desktop_service_request(request, b"{}".to_vec());
    }
    let listener = UnixListener::bind(session.directory().join("invalid-lease-listener")).unwrap();
    let (request, _caller) = registration(&mut session, owner, owner, listener.into());
    adopt(&mut session, request, owner);
    assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
    session
        .runtime
        .answer_desktop_service_request(request, b"{}".to_vec());
    let file = File::open("/dev/null").unwrap();
    let (request, _caller) = registration(&mut session, owner, owner, file.into());
    adopt(&mut session, request, owner);
    assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
}

struct Helper(Child);
impl Helper {
    fn start() -> Self {
        Self(
            Command::new("/bin/cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
    fn finish(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}
impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn helper_and_owner_kernel_birth_loss_revoke_even_with_live_registration_copies() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    for helper_departure in [true, false] {
        let mut departed = Helper::start();
        let birth = process(departed.0.id());
        let owner = if helper_departure { me() } else { birth };
        let helper = if helper_departure { birth } else { me() };
        let (socket, peer) = pair(libc::SOCK_STREAM);
        let (request, caller) = registration(&mut session, owner, helper, socket);
        adopt(&mut session, request, owner);
        let registration_copy = caller.try_clone().unwrap();
        assert_eq!(session.runtime.wayland.desktop_service_sockets.len(), 1);
        departed.finish();
        session.settle();
        assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
        assert!(!live(&peer));
        drop(registration_copy);
    }
}

#[test]
fn registration_answer_peer_closure_and_backpressure_revoke_synchronously() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    for end in 0..4 {
        let (socket, peer) = pair(libc::SOCK_STREAM);
        let (request, caller) = registration(&mut session, me(), me(), socket);
        adopt(&mut session, request, me());
        match end {
            0 => {
                session
                    .runtime
                    .answer_desktop_service_request(request, b"{}".to_vec());
            }
            1 => {
                crate::socket_end::end_socket(&*caller);
                session.settle();
            }
            2 => {
                // Fill the real nonblocking registration socket without any
                // wall-clock wait. A bounded send refusal retires it.
                while session
                    .runtime
                    .desktop_service_requests
                    .iter()
                    .any(|p| p.request == request)
                {
                    session.runtime.send_desktop_service_event(
                        request,
                        vec![1; MAX_DESKTOP_SERVICE_MESSAGE_BYTES],
                    );
                }
            }
            _ => {
                session.runtime.send_desktop_service_event(
                    request,
                    vec![0; MAX_DESKTOP_SERVICE_MESSAGE_BYTES + 1],
                );
            }
        }
        assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
        assert!(!live(&peer));
        assert!(!session
            .runtime
            .desktop_service_requests
            .iter()
            .any(|p| p.request == request));
        session.settle();
    }
}

#[test]
fn native_session_deactivation_shutdowns_every_duplicate() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (socket, peer) = pair(libc::SOCK_STREAM);
    let duplicate = socket.try_clone().unwrap();
    let (request, _caller) = registration(&mut session, me(), me(), socket);
    adopt(&mut session, request, me());
    session.switch_away(10);
    assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
    assert!(!live(&peer));
    assert!(!live(&duplicate));
    // A late policy response behind the inactive seat must also shut down
    // the offered socket and cannot resurrect the old grant.
    let (socket, peer) = pair(libc::SOCK_STREAM);
    let (request, _caller) = registration(&mut session, me(), me(), socket);
    session.runtime.adopt_service_socket(request, me());
    assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
    assert!(!live(&peer));
}

#[test]
fn accepted_and_rejected_reload_preserve_canonical_facts_windows_and_endpoint_bytes() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect();
    client.create_window(&mut session, "Standing client", (500, 300), None);
    let window = session.window_id("Standing client");
    let (socket, peer) = pair(libc::SOCK_STREAM);
    let duplicate = socket.try_clone().unwrap();
    let (request, _caller) = registration(&mut session, me(), me(), socket);
    let birth = seeddesk_core::service_principal::DelegatedProcessIdentity {
        pid: std::process::id(),
        start_ticks: process_start_ticks(std::process::id()).unwrap(),
    };
    session
        .runtime
        .desktop_service_requests
        .iter_mut()
        .find(|p| p.request == request)
        .unwrap()
        .subject = Some(super::super::service_sockets::ServiceSubject::pin(birth).unwrap());
    adopt(&mut session, request, me());
    let lease = fact(&session, request);
    let before = session.runtime.wayland.desktop_snapshot();
    for changed in [
        DesktopServiceSocketLease {
            id: lease.id + 1,
            ..lease
        },
        DesktopServiceSocketLease {
            request: lease.request + 1,
            ..lease
        },
        DesktopServiceSocketLease {
            application_instance: DesktopApplicationInstance::Launch { serial: 4 },
            ..lease
        },
    ] {
        let mut candidate = before.clone();
        candidate.service_sockets[0] = changed;
        assert!(validate_migration(&before, &candidate)
            .unwrap_err()
            .to_string()
            .contains("service socket"));
        assert_eq!(fact(&session, request), lease);
        exchange(&peer, &duplicate, 17);
    }
    let candidate = session.reload_canonical_generation("socket replacement", "");
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    let generation = session.generation_process_id();
    assert_eq!(fact(&session, request), lease);
    exchange(&peer, &duplicate, 29);
    let failures = session.logged("desktop_reload_failed").len();
    session.write_canonical_reference("invalid-socket-replacement\n");
    session.press_reload();
    assert_eq!(session.logged("desktop_reload_failed").len(), failures + 1);
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(session.window_id("Standing client"), window);
    assert_eq!(fact(&session, request), lease);
    exchange(&duplicate, &peer, 53);
    session.roundtrip(&mut client);
}

#[test]
fn capacity_refusal_consumes_and_shutdowns_only_its_exact_offered_endpoint() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut callers = Vec::new();
    let mut peers = Vec::new();
    for _ in 0..MAX_SERVICE_SOCKET_LEASES_PER_APPLICATION {
        let (socket, peer) = pair(libc::SOCK_STREAM);
        let (request, caller) = registration(&mut session, me(), me(), socket);
        adopt(&mut session, request, me());
        callers.push(caller);
        peers.push(peer);
    }
    let original = session.runtime.wayland.desktop_service_sockets.clone();
    let (socket, peer) = pair(libc::SOCK_STREAM);
    let duplicate = socket.try_clone().unwrap();
    let (request, _caller) = registration(&mut session, me(), me(), socket);
    adopt(&mut session, request, me());
    assert_eq!(session.runtime.wayland.desktop_service_sockets, original);
    assert!(!live(&peer));
    assert!(!live(&duplicate));
    assert!(peers.iter().all(live));
    session
        .runtime
        .close_desktop_service_requests_for_instance(me());
    assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
    assert!(peers.iter().all(|peer| !live(peer)));
}

#[test]
fn session_end_revokes_before_the_session_stops() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (socket, peer) = pair(libc::SOCK_STREAM);
    let (request, _caller) = registration(&mut session, me(), me(), socket);
    adopt(&mut session, request, me());
    session
        .runtime
        .execute_session_directive(SessionDirective::EndSession);
    assert!(!session.runtime.running.load(Ordering::SeqCst));
    assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
    assert!(!live(&peer));
}

#[test]
fn ending_the_session_is_a_logout() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session
        .runtime
        .execute_session_directive(SessionDirective::EndSession);
    assert!(!session.runtime.running.load(Ordering::SeqCst));
    assert!(session.runtime.logout_requested);
}

#[test]
fn delegated_caller_exit_retires_registration_and_lease_with_helper_and_fork_copies_alive() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    for phase in 0..3 {
        let mut caller_process = Helper::start();
        let subject = seeddesk_core::service_principal::DelegatedProcessIdentity {
            pid: caller_process.0.id(),
            start_ticks: process_start_ticks(caller_process.0.id()).unwrap(),
        };
        let pinned = super::super::service_sockets::ServiceSubject::pin(subject).unwrap();
        let (socket, peer) = pair(libc::SOCK_STREAM);
        let duplicate = socket.try_clone().unwrap();
        let (request, caller) = registration(&mut session, me(), me(), socket);
        session
            .runtime
            .desktop_service_requests
            .iter_mut()
            .find(|p| p.request == request)
            .unwrap()
            .subject = Some(pinned);
        let registration_copy = caller.try_clone().unwrap();
        // Deliberately retain copies of the registration and leased endpoint
        // while ending only the authenticated subject, whose Launch owner and
        // relay helper can still be alive. No timer/thread race decides this.
        let _fork = ForkedDescriptorHolder::fork();
        if phase == 0 {
            adopt(&mut session, request, me());
            assert_eq!(session.runtime.wayland.desktop_service_sockets.len(), 1);
        }
        caller_process.finish();
        if phase == 1 {
            // A response already on its way cannot consume a late privilege
            // just because the retained request/helper/socket still exists.
            session.runtime.adopt_service_socket(request, me());
            assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
            assert!(!live(&duplicate));
        }
        session.settle();
        assert!(session.runtime.wayland.desktop_service_sockets.is_empty());
        assert!(!session
            .runtime
            .desktop_service_requests
            .iter()
            .any(|p| p.request == request));
        assert!(!live(&peer));
        assert!(!live(&duplicate));
        assert!(!live(&registration_copy));
    }
}

use super::super::{
    encoded_packet, send, tests::listener as raw_listener, Call, SendFlags, SocketAddrUnix,
    SocketFlags,
};
use super::*;
use rustix::net::accept_with;

fn listener() -> (Call, SocketAddrUnix) {
    let (fd, address) = raw_listener();
    (Call(fd), address)
}

fn open() -> (SubscriptionCancel, CancelableSubscription, Call, Call) {
    let (listener, address) = listener();
    let (cancel, token) = subscription_pair();
    let subscription = token.subscribe_at(&address, b"mutate-once").unwrap();
    let peer = Call(accept_with(&listener, SocketFlags::CLOEXEC).unwrap());
    let mut request = vec![0; 256];
    let (read, complete) = recv(&peer, request.as_mut_slice(), RecvFlags::DONTWAIT).unwrap();
    assert_eq!(complete, read);
    assert_eq!(&request[..read], encoded_packet(b"mutate-once").unwrap());
    (cancel, subscription, peer, listener)
}

fn send_packet(peer: &Call, packet: &[u8]) {
    assert_eq!(
        send(peer, packet, SendFlags::NOSIGNAL).unwrap(),
        packet.len()
    );
}

fn assert_ended(peer: &Call) {
    let mut byte = [0];
    assert_eq!(recv(peer, &mut byte, RecvFlags::DONTWAIT).unwrap().0, 0);
}

#[test]
fn one_registration_carries_prequeued_messages_without_any_replay() {
    let (_cancel, mut subscription, peer, listener) = open();
    for body in [b"pending".as_slice(), b"changed".as_slice()] {
        send_packet(&peer, &encoded_packet(body).unwrap());
    }
    assert_eq!(subscription.next_message().unwrap(), b"pending");
    assert_eq!(subscription.next_message().unwrap(), b"changed");
    drop(subscription);
    assert_ended(&peer);
    assert_eq!(
        accept_with(&listener, SocketFlags::CLOEXEC).unwrap_err(),
        Errno::AGAIN
    );
}

#[test]
fn cancel_and_owner_drop_end_the_socket_even_with_other_descriptor_copies() {
    for explicit in [true, false] {
        let (cancel, mut subscription, peer, _listener) = open();
        let copied = rustix::io::fcntl_dupfd_cloexec(&subscription.subscription.socket, 0).unwrap();
        if explicit {
            cancel.cancel();
        }
        drop(cancel);
        assert_eq!(
            subscription.next_message(),
            Err(SubscriptionError::Cancelled)
        );
        assert_ended(&peer);
        let mut byte = [0];
        assert_eq!(recv(&copied, &mut byte, RecvFlags::DONTWAIT).unwrap().0, 0);
    }
}

#[test]
fn cancelling_before_open_never_connects_or_sends() {
    let (listener, address) = listener();
    let (cancel, token) = subscription_pair();
    drop(cancel);
    assert!(matches!(
        token.subscribe_at(&address, b"never-sent"),
        Err(SubscriptionError::Cancelled)
    ));
    assert_eq!(
        accept_with(&listener, SocketFlags::CLOEXEC).unwrap_err(),
        Errno::AGAIN
    );
}

#[test]
fn cancellation_releases_the_owned_waiting_worker() {
    let (cancel, mut subscription, peer, _listener) = open();
    let worker = std::thread::spawn(move || subscription.next_message().map(<[u8]>::to_vec));
    cancel.cancel();
    assert_eq!(worker.join().unwrap(), Err(SubscriptionError::Cancelled));
    assert_ended(&peer);
}

#[test]
fn dropped_worker_ends_its_registration_while_the_ui_owner_still_exists() {
    let (_cancel, subscription, peer, _listener) = open();
    let _copy = rustix::io::fcntl_dupfd_cloexec(&subscription.subscription.socket, 0).unwrap();
    drop(subscription);
    assert_ended(&peer);
}

#[test]
fn malformed_truncated_oversized_and_disconnected_packets_never_become_bodies() {
    let mut wrong_magic = encoded_packet(b"pending").unwrap();
    wrong_magic[0] = b'X';
    let mut origin = encoded_packet(b"pending").unwrap();
    origin[16] = 1;
    let mut wrong_length = encoded_packet(b"pending").unwrap();
    wrong_length[8..12].copy_from_slice(&1_u32.to_le_bytes());
    let oversized = vec![0; SERVICE_HEADER_BYTES + MAX_SERVICE_BODY_BYTES + 1];
    for packet in [wrong_magic, origin, wrong_length, oversized, vec![0; 8]] {
        let (_cancel, mut subscription, peer, _listener) = open();
        send_packet(&peer, &packet);
        assert_eq!(
            subscription.next_message(),
            Err(SubscriptionError::InvalidMessage)
        );
        drop(subscription);
        assert_ended(&peer);
    }
    let (_cancel, mut subscription, peer, _listener) = open();
    drop(peer);
    assert_eq!(
        subscription.next_message(),
        Err(SubscriptionError::Disconnected)
    );
}

#[test]
fn readiness_expiries_do_not_apply_the_ordinary_call_deadline_to_confirmation() {
    let (_cancel, mut subscription, peer, _listener) = open();
    let packet = encoded_packet(b"human-confirmed").unwrap();
    let start = Instant::now();
    let mut clock = start;
    let mut reads = 0;
    let answer = subscription
        .next_message_using(|_, buffer| {
            reads += 1;
            // Inject ready checks, advancing only the manual clock. The prompt
            // remains pending past the four-second ordinary call cap.
            clock += CANCELLATION_CHECK;
            if reads <= 40 {
                Err(Errno::AGAIN)
            } else {
                buffer[..packet.len()].copy_from_slice(&packet);
                Ok((packet.len(), packet.len()))
            }
        })
        .unwrap();
    assert_eq!(answer, b"human-confirmed");
    assert_eq!(clock - start, CANCELLATION_CHECK * 41);
    assert_eq!(reads, 41);
    drop(subscription);
    assert_ended(&peer);
}

#[test]
fn cancellation_during_a_ready_check_discards_the_arriving_packet() {
    let (cancel, mut subscription, peer, _listener) = open();
    let packet = encoded_packet(b"late-terminal").unwrap();
    assert_eq!(
        subscription.next_message_using(|_, buffer| {
            buffer[..packet.len()].copy_from_slice(&packet);
            cancel.cancel();
            Ok((packet.len(), packet.len()))
        }),
        Err(SubscriptionError::Cancelled)
    );
    assert_ended(&peer);
}

#[test]
fn a_hide_during_bounded_setup_also_ends_the_just_sent_registration() {
    let (listener, address) = listener();
    let (cancel, token) = subscription_pair();
    let socket = send_request(&address, b"sent-once", None, &mut Instant::now).unwrap();
    let copy = rustix::io::fcntl_dupfd_cloexec(&socket, 0).unwrap();
    let peer = Call(accept_with(&listener, SocketFlags::CLOEXEC).unwrap());
    let mut bytes = [0; 128];
    let (read, _) = recv(&peer, &mut bytes, RecvFlags::DONTWAIT).unwrap();
    assert_eq!(decoded_answer(&bytes[..read]).unwrap(), b"sent-once");
    // Cancellation precedes installation of the duplicated shutdown handle.
    drop(cancel);
    assert!(matches!(
        token.attach(Subscription {
            socket,
            packet: vec![0; SERVICE_HEADER_BYTES + MAX_SERVICE_BODY_BYTES],
        }),
        Err(SubscriptionError::Cancelled)
    ));
    assert_ended(&peer);
    let mut byte = [0];
    assert_eq!(recv(&copy, &mut byte, RecvFlags::DONTWAIT).unwrap().0, 0);
}

use super::*;
use std::{os::unix::net::UnixStream, time::Duration};

fn connected() -> (Channel, UnixStream) {
    let (stream, peer) = UnixStream::pair().unwrap();
    peer.set_nonblocking(true).unwrap();
    let mut connection = Connection::over_for_test(stream);
    connection.next_serial = 17;
    connection.unique_name = ":1.42".into();
    connection.read_timeout = Duration::from_secs(10);
    (Channel::new(connection).unwrap(), peer)
}

fn call() -> Message {
    Message::call(
        "org.example.Service",
        "/example",
        "org.example.Service",
        "Wait",
        vec![],
    )
}

// Both endpoints are nonblocking and this thread owns every read/write. A
// turn drains after each attempted write, so no socket capacity is assumed.
fn inject(
    channel: &mut Channel,
    peer: &mut UnixStream,
    bytes: &[u8],
    count: usize,
) -> Vec<Message> {
    let mut at = 0;
    let mut messages = Vec::new();
    while at < bytes.len() || messages.len() < count {
        let before = (at, messages.len(), channel.incoming.len());
        if at < bytes.len() {
            match peer.write(&bytes[at..]) {
                Ok(0) => panic!("fixture peer closed"),
                Ok(written) => at += written,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => panic!("fixture write failed: {error}"),
            }
        }
        messages.extend(channel.receive().unwrap());
        assert_ne!(
            (at, messages.len(), channel.incoming.len()),
            before,
            "an interleaved fixture turn must progress"
        );
    }
    assert_eq!(messages.len(), count);
    messages
}

fn drain(channel: &mut Channel, peer: &mut UnixStream) -> Vec<u8> {
    let mut received = Vec::new();
    loop {
        let before = (received.len(), channel.queued_bytes);
        channel.flush().unwrap();
        loop {
            let mut bytes = [0_u8; 8192];
            match peer.read(&mut bytes) {
                Ok(0) => panic!("fixture channel closed"),
                Ok(count) => received.extend_from_slice(&bytes[..count]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => panic!("fixture read failed: {error}"),
            }
        }
        if !channel.wants_write() {
            return received;
        }
        assert_ne!(
            (received.len(), channel.queued_bytes),
            before,
            "an interleaved fixture turn must progress"
        );
    }
}

#[test]
fn fragmented_headers_and_bodies_preserve_serials_and_order() {
    let (mut channel, mut peer) = connected();
    let first = call().encode(31);
    let second = call().encode(32);
    for byte in &first[..first.len() - 1] {
        peer.write_all(&[*byte]).unwrap();
        assert!(channel.receive().unwrap().is_empty());
    }
    let mut tail = first[first.len() - 1..].to_vec();
    tail.extend_from_slice(&second);
    let messages = inject(&mut channel, &mut peer, &tail, 2);
    assert_eq!(
        messages.iter().map(|m| m.serial).collect::<Vec<_>>(),
        [31, 32]
    );
    assert!(!channel.has_buffered_message());
}

#[test]
fn deferred_calls_do_not_prevent_receiving_cancel_or_other_replies() {
    let (mut channel, mut peer) = connected();
    let serial = channel.send(call()).unwrap();
    assert_eq!(serial, 17);
    let mut cancel = call();
    cancel.member = Some("Cancel".into());
    let mut reply = Message::reply_to(&call());
    reply.reply_serial = Some(serial);
    let bytes = [call().encode(40), cancel.encode(41), reply.encode(42)].concat();
    let received = inject(&mut channel, &mut peer, &bytes, 3);
    assert_eq!(received.len(), 3);
    assert_eq!(received[1].member.as_deref(), Some("Cancel"));
    assert_eq!(received[2].reply_serial, Some(serial));
    let answer = Message::reply_to(&received[0]);
    let expected = [call().encode(17), answer.encode(18)].concat();
    assert_eq!(channel.send(answer).unwrap(), 18);
    assert_eq!(drain(&mut channel, &mut peer), expected);
    assert!(!channel.wants_write());
}

#[test]
fn output_and_dispatch_are_bounded_and_buffered_messages_stay_ready() {
    let (mut channel, mut peer) = connected();
    for _ in 0..QUEUE_MESSAGES {
        channel.send(call()).unwrap();
    }
    let next = channel.connection.next_serial;
    assert!(channel.send(call()).is_err());
    assert_eq!(
        channel.connection.next_serial, next,
        "backpressure must not consume a reply serial"
    );
    let expected: Vec<u8> = (17..17 + QUEUE_MESSAGES as u32)
        .flat_map(|serial| call().encode(serial))
        .collect();
    assert_eq!(drain(&mut channel, &mut peer), expected);
    assert!(!channel.wants_write());
    assert_eq!(
        channel.send(call()).unwrap(),
        next,
        "the retained metadata can be retried after drainage"
    );
    assert_eq!(drain(&mut channel, &mut peer), call().encode(next));
    // Pure backlog setup: do not require forty frames to fit a kernel queue
    // before the fair-turn decoder is allowed to drain any of them.
    for serial in 1..=40 {
        channel.incoming.extend_from_slice(&call().encode(serial));
    }
    assert_eq!(channel.receive().unwrap().len(), TURN_MESSAGES);
    assert!(channel.has_buffered_message());
    assert_eq!(channel.receive().unwrap().len(), 40 - TURN_MESSAGES);
}

#[test]
fn oversized_and_invalid_headers_are_refused_before_allocating_their_body() {
    for mut header in [call().encode(1)[..16].to_vec(), vec![0; 16]] {
        if header[0] != 0 {
            header[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        }
        let (mut channel, mut peer) = connected();
        for (at, byte) in header.iter().enumerate() {
            peer.write_all(&[*byte]).unwrap();
            let received = channel.receive();
            if at + 1 == header.len() {
                assert!(received.is_err());
            } else {
                assert!(received.unwrap().is_empty());
            }
        }
        assert!(channel.incoming.len() <= 16);
    }
}

#[test]
fn ending_a_channel_ends_even_a_retained_socket_copy() {
    let (channel, mut peer) = connected();
    let _copy = channel.connection.stream.try_clone().unwrap();
    drop(channel);
    assert_eq!(peer.read(&mut [0_u8; 1]).unwrap(), 0);
}

#[test]
fn a_large_output_is_retained_across_bounded_flush_turns() {
    let (mut channel, mut peer) = connected();
    let mut message = call();
    message.body = vec![super::super::Value::Str("x".repeat(TURN_BYTES * 2))];
    let expected = message.encode(17);
    channel.send(message).unwrap();
    channel.flush().unwrap();
    assert!(
        channel.wants_write(),
        "one fair flush cannot write this entire frame"
    );
    let received = drain(&mut channel, &mut peer);
    assert!(!channel.wants_write());
    assert_eq!(received, expected);
}

#[test]
fn only_wholly_unsent_frames_can_be_retracted() {
    let (mut channel, mut peer) = connected();
    let serial = channel.send(call()).unwrap();
    assert_eq!(channel.discard_pending(), Some(vec![serial]));
    assert!(!channel.wants_write());
    let mut message = call();
    message.body = vec![super::super::Value::Str("x".repeat(TURN_BYTES * 2))];
    channel.send(message).unwrap();
    channel.flush().unwrap();
    assert!(
        channel.discard_pending().is_none(),
        "a partial frame requires shutdown"
    );
    let written = channel.offset;
    let mut bytes = Vec::new();
    while bytes.len() < written {
        let mut part = [0_u8; 8192];
        let limit = part.len().min(written - bytes.len());
        let count = peer.read(&mut part[..limit]).unwrap();
        assert_ne!(count, 0);
        bytes.extend_from_slice(&part[..count]);
    }
    assert!(!bytes.is_empty());
    drop(channel);
    assert_eq!(
        peer.read(&mut [0_u8; 1]).unwrap(),
        0,
        "revocation must not complete the partial frame"
    );
}

#[test]
fn conversion_preserves_previously_buffered_messages_and_unique_name() {
    let (mut channel, _peer) = connected();
    channel
        .connection
        .stray
        .push_back(Message::decode(&call().encode(55)).unwrap());
    let mut converted = Channel::new(channel.connection).unwrap();
    assert_eq!(converted.unique_name(), ":1.42");
    assert!(converted.has_buffered_message());
    let messages = converted.receive().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].serial, 55);
    assert!(!converted.has_buffered_message());
}

#[test]
fn only_reply_requesting_method_calls_expect_an_answer() {
    let mut request = call();
    assert!(request.expects_reply());
    request.flags |= super::super::FLAG_NO_REPLY_EXPECTED;
    assert!(!request.expects_reply());
    let reply = Message::reply_to(&call());
    assert!(!reply.expects_reply());
}

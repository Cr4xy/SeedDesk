//! Positive handle release and malformed-close evidence, with fork-held descriptors.
use super::*;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
};
#[test]
fn closed_ack_is_required_and_socket_shutdown_releases_even_fork_retained_handles() {
    for packet in [
        vec![4u32, 1, 0, 0],
        vec![4, 2, 0, 0], // theme-ratchet: content; wrong GVfs sequence.
        vec![0, 1, 0, 0], // theme-ratchet: content; wrong GVfs reply.
        vec![1, 1, 0, 0], // theme-ratchet: content; wrong GVfs reply.
        vec![4],
    ] {
        let valid = packet == [4, 1, 0, 0]; // theme-ratchet: content; GVfs CLOSED packet.
        let (mut stream, mut backend) = UnixStream::pair().unwrap();
        let held = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
        let (released, receipt) = mpsc::sync_channel(1).unwrap();
        let worker = std::thread::spawn(move || {
            let mut request = [0; 20];
            backend.read_exact(&mut request).unwrap();
            assert_eq!(
                request
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| u32::from_be_bytes(*b))
                    .collect::<Vec<_>>(),
                [2, 1, 0, 0, 0]
            );
            backend
                .write_all(
                    &packet
                        .into_iter()
                        .flat_map(u32::to_be_bytes)
                        .collect::<Vec<_>>(),
                )
                .unwrap();
            seeddesk_core::socket_end::end_socket(&backend);
            released.send(()).unwrap();
        });
        assert_eq!(close(&mut stream, &seeddesk_wait::Forever).is_ok(), valid);
        seeddesk_core::socket_end::end_socket(&stream);
        receipt.recv().unwrap();
        worker.join().unwrap();
        drop(held);
    }
}
#[test]
fn invalid_stream_descriptors_are_refused_before_any_probe_command() {
    use crate::dbus::{Message, Value};
    let mut message = Message::signal("/a", "org.example.Test", "Reply");
    message.body = vec![Value::UnixFd(0), Value::Bool(false)];
    assert_eq!(finish(&message, &seeddesk_wait::Forever), None);
    message
        .attach_unix_fd(std::fs::File::open("/").unwrap().into())
        .unwrap();
    assert_eq!(finish(&message, &seeddesk_wait::Forever), None);
    message
        .attach_unix_fd(std::fs::File::open("/").unwrap().into())
        .unwrap();
    assert_eq!(finish(&message, &seeddesk_wait::Forever), None);
}

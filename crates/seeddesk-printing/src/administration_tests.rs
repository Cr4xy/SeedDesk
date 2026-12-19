use super::*;

fn scheduler() -> SchedulerIdentity {
    SchedulerIdentity {
        boot: "87ead91f-0d16-47ba-9d09-e68fc94ec0fa".into(),
        pid: 37,
        start: 42,
        socket_device: 12,
        socket_inode: 91,
    }
}
const PRINTER_ID: u32 = 17;

#[test]
fn receipts_require_the_exact_printer_id_and_confirmed_stage() {
    let scheduler = scheduler();
    let receipt = |kind: &str, id: &str| format!("seeddesk-printing-admin-v1\t{kind}\t{id}\n");
    assert_eq!(
        parse_receipt(receipt("ok", "17").as_bytes(), &scheduler, Some(PRINTER_ID)).unwrap(),
        QueueIdentity {
            scheduler: scheduler.clone(),
            printer_id: PRINTER_ID
        }
    );
    assert_eq!(
        parse_receipt(receipt("ok", "18").as_bytes(), &scheduler, None)
            .unwrap()
            .printer_id,
        18
    );
    for bytes in [
        b"".as_slice(),
        b"unexpected",
        b"seeddesk-printing-admin-v2\tok\t17\n",
        receipt("ok", "-").as_bytes(),
        receipt("ok", "0").as_bytes(),
        receipt("ok", "017").as_bytes(),
        receipt("ok", "+17").as_bytes(),
        receipt("ok", "2147483648").as_bytes(),
        // A deleted queue's receipt must name the queue that was asked for.
        receipt("ok", "18").as_bytes(),
    ] {
        assert_eq!(
            parse_receipt(bytes, &scheduler, Some(PRINTER_ID))
                .unwrap_err()
                .kind,
            AdministrationFailure::Uncertain
        );
    }
    let collision =
        parse_receipt(receipt("collision", "-").as_bytes(), &scheduler, None).unwrap_err();
    assert_eq!(collision.kind, AdministrationFailure::Collision);
    assert!(!collision.created);
    let incomplete = parse_receipt(
        receipt("created-incomplete", "17").as_bytes(),
        &scheduler,
        None,
    )
    .unwrap_err();
    assert!(incomplete.created);
    assert_eq!(incomplete.kind, AdministrationFailure::Uncertain);
}

#[test]
fn read_identity_is_the_printer_id_of_an_identified_scheduler_never_its_name_derived_uuid() {
    let mut group = Group::new();
    group.insert(
        "printer-uuid".into(),
        Attribute::Text(vec!["urn:uuid:bd05b65c-4f38-42a0-bc99-e1219dad37c5".into()]),
    );
    let mut response = IppResponse {
        status: 0,
        groups: vec![],
        scheduler: Some(scheduler()),
    };
    assert!(queue_identity(&response, &group).is_none());
    for refused in [vec![], vec![0], vec![1 << 31], vec![17, 18]] {
        group.insert("printer-id".into(), Attribute::Integer(refused));
        assert!(queue_identity(&response, &group).is_none());
    }
    group.insert("printer-id".into(), Attribute::Integer(vec![PRINTER_ID]));
    assert_eq!(
        queue_identity(&response, &group),
        Some(QueueIdentity {
            scheduler: scheduler(),
            printer_id: PRINTER_ID
        })
    );
    response.scheduler = None;
    assert!(queue_identity(&response, &group).is_none());
}

#[test]
fn an_unidentified_scheduler_refuses_before_authorization() {
    // The fixture's scheduler runs as this account, never as root, so its
    // replies identify no scheduler the privileged helper may reach.
    let fixture = crate::spooler_fixture::Fixture::new();
    let client = fixture.client();
    assert_eq!(
        client
            .add_printer("New", "ipp://printer.test/ipp/print")
            .unwrap_err()
            .kind,
        AdministrationFailure::Unavailable
    );
    let printer = client.printer("Fixture").unwrap();
    assert!(printer.identity.is_none());
    assert_eq!(
        client.delete_printer(&printer).unwrap_err().kind,
        AdministrationFailure::Unsupported
    );
}

#[test]
fn inherited_connection_identifies_the_response_writer_instead_of_its_creator() {
    use std::{os::fd::OwnedFd, process::Stdio};
    let (client, server) = UnixStream::pair().unwrap();
    // A socket inherited by another process keeps its creator in SO_PEERCRED,
    // just as a systemd-created listener keeps systemd's credentials.
    // SAFETY: ucred contains integer fields and the buffer size is exact.
    let mut listener: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of_val(&listener) as libc::socklen_t;
    // SAFETY: getsockopt writes the supplied live ucred buffer.
    assert_eq!(
        unsafe {
            libc::getsockopt(
                client.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut listener as *mut libc::ucred).cast(),
                &mut length,
            )
        },
        0
    );
    assert_eq!(listener.pid as u32, std::process::id());
    let mut stream = ResponseStream::new(client).unwrap();
    let mut writer = Command::new("/bin/sh")
        .args(["-c", "printf reply"])
        .stdout(Stdio::from(OwnedFd::from(server)))
        .spawn()
        .unwrap();
    let writer_pid = writer.id();
    let mut reply = [0; 5];
    let result = stream.read_exact(&mut reply);
    let status = writer.wait().unwrap();
    result.unwrap();
    assert!(status.success());
    assert_eq!(&reply, b"reply");
    let sender = stream.sender.unwrap();
    assert_eq!(sender.pid as u32, writer_pid);
    assert_ne!(sender.pid, listener.pid);
    // Ordinary account fixtures may read IPP, but cannot become scheduler
    // identities that authorize the privileged helper.
    assert_eq!(
        SchedulerIdentity::responded(
            ResponseCredentials { uid: 1, ..sender },
            Path::new("/unused")
        ),
        Err(Error::Unavailable)
    );
}

#[test]
fn response_stream_refuses_a_later_writer_and_missing_credentials() {
    use std::{os::fd::OwnedFd, process::Stdio};
    let (client, mut server) = UnixStream::pair().unwrap();
    let mut stream = ResponseStream::new(client).unwrap();
    server.write_all(b"A").unwrap();
    let mut reply = [0];
    stream.read_exact(&mut reply).unwrap();
    assert_eq!(reply, *b"A");
    let first = stream.sender.unwrap();
    let mut writer = Command::new("/bin/sh")
        .args(["-c", "printf B"])
        .stdout(Stdio::from(OwnedFd::from(server)))
        .spawn()
        .unwrap();
    let result = stream.read_exact(&mut reply);
    assert!(writer.wait().unwrap().success());
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(stream.sender, Some(first));

    let (client, mut server) = UnixStream::pair().unwrap();
    let mut stream = ResponseStream::new(client).unwrap();
    let disabled: libc::c_int = 0;
    // SAFETY: setsockopt reads a live integer of the supplied size.
    assert_eq!(
        unsafe {
            libc::setsockopt(
                stream.stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&disabled as *const libc::c_int).cast(),
                std::mem::size_of_val(&disabled) as _,
            )
        },
        0
    );
    server.write_all(b"A").unwrap();
    assert_eq!(
        stream.read_exact(&mut reply).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(stream.sender.is_none());
}

#[test]
fn refused_response_descriptors_are_closed_even_when_control_is_truncated() {
    use std::os::fd::FromRawFd;
    for descriptors in [1, 80] {
        let (client, server) = UnixStream::pair().unwrap();
        let mut stream = ResponseStream::new(client).unwrap();
        let mut pipe = [-1; 2];
        // SAFETY: pipe2 writes exactly two new descriptors into live storage.
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        // SAFETY: these two successful pipe2 results are uniquely owned.
        let reader = unsafe { std::os::fd::OwnedFd::from_raw_fd(pipe[0]) };
        // SAFETY: as above, for the distinct writing descriptor.
        let writer = unsafe { std::os::fd::OwnedFd::from_raw_fd(pipe[1]) };
        // SAFETY: CMSG_SPACE is pure size arithmetic.
        let size =
            unsafe { libc::CMSG_SPACE((descriptors * std::mem::size_of::<libc::c_int>()) as _) }
                as usize;
        let mut control = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let mut byte = b'A';
        let mut iovec = libc::iovec {
            iov_base: (&mut byte as *mut u8).cast(),
            iov_len: 1,
        };
        // SAFETY: zeroed msghdr is valid before setting its buffer fields.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut iovec;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = size;
        // SAFETY: the aligned buffer fits this header and its descriptor array.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len =
                libc::CMSG_LEN((descriptors * std::mem::size_of::<libc::c_int>()) as _) as usize;
            for index in 0..descriptors {
                libc::CMSG_DATA(header)
                    .cast::<libc::c_int>()
                    .add(index)
                    .write(writer.as_raw_fd());
            }
            assert_eq!(
                libc::sendmsg(server.as_raw_fd(), &message, libc::MSG_NOSIGNAL),
                1
            );
        }
        drop(writer);
        assert_eq!(
            stream.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        // No write end remains, including descriptors delivered before CTRUNC.
        // SAFETY: poll reads/writes the one supplied initialized entry.
        let mut pending = libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut pending, 1, 0) }, 1);
        assert_ne!(pending.revents & libc::POLLHUP, 0);
    }
}

#[test]
fn changed_response_sender_after_a_mutating_write_is_uncertain_without_replay() {
    use std::{
        os::fd::OwnedFd,
        os::unix::net::UnixListener,
        process::Stdio,
        sync::atomic::{AtomicUsize, Ordering},
    };
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    for mutation in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "sd-print-sender-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let listener = UnixListener::bind(&path).unwrap();
        let server = listener.try_clone().unwrap();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(request.len() < 16 * 1024);
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let header = std::str::from_utf8(&request).unwrap();
            let length = header
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .unwrap()
                .parse::<usize>()
                .unwrap();
            assert!(length < 4096);
            let mut body = vec![0; length];
            stream.read_exact(&mut body).unwrap();
            assert_eq!(&body[2..4], &0x4003u16.to_be_bytes());
            // The first sender supplies a genuine complete HTTP header. A
            // second process supplies the body on that SAME connection.
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nContent-Length: 1\r\n\r\n").unwrap();
            let mut writer = Command::new("/bin/sh")
                .args(["-c", "printf x"])
                .stdout(Stdio::from(OwnedFd::from(stream.try_clone().unwrap())))
                .spawn()
                .unwrap();
            let status = writer.wait().unwrap();
            // The failed request closes rather than writing another request.
            let mut extra = [0];
            let closed = stream.read(&mut extra);
            (status, closed)
        });
        let result = Client::at(path.clone(), "fixture-user".into()).request(
            0x4003,
            "/admin/",
            vec![],
            vec![],
            &[],
            mutation,
        );
        let (status, closed) = worker.join().unwrap();
        // A retry would make another accepted connection or send more bytes.
        listener.set_nonblocking(true).unwrap();
        let another = listener.accept();
        drop(listener);
        std::fs::remove_file(path).unwrap();
        assert!(status.success());
        assert_eq!(closed.unwrap(), 0);
        assert_eq!(another.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(
            matches!(result, Err(error) if error == if mutation { Error::Uncertain } else { Error::Unavailable })
        );
    }
}

#[test]
fn authorization_spawn_failure_is_certain_but_a_started_process_needs_a_receipt() {
    use crate::process::{run_authorized, RunFailure};
    let missing =
        std::env::temp_dir().join(format!("missing-printer-authorizer-{}", std::process::id()));
    assert!(!missing.exists());
    let result = run_authorized(&mut Command::new(missing), Duration::from_secs(135)).unwrap_err();
    assert!(matches!(result, RunFailure::NotStarted));
    let error = authorization_failure(result);
    assert_eq!(error.kind, AdministrationFailure::Unavailable);
    assert!(!error.created);
    for (exit, expected) in [
        (37, AdministrationFailure::Uncertain),
        (126, AdministrationFailure::Unauthorized),
    ] {
        let result = run_authorized(
            Command::new("/bin/sh").args(["-c", &format!("exit {exit}")]),
            Duration::from_secs(135),
        )
        .unwrap_err();
        assert!(matches!(result, RunFailure::Started(_)));
        assert_eq!(authorization_failure(result).kind, expected);
    }
    let bytes = run_authorized(
        Command::new("/bin/sh").args(["-c", "printf incomplete"]),
        Duration::from_secs(135),
    )
    .unwrap();
    assert_eq!(
        parse_receipt(&bytes, &scheduler(), None).unwrap_err().kind,
        AdministrationFailure::Uncertain
    );
}

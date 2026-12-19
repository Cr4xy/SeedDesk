use super::*;
use std::{
    fs::File,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
};

fn call(mut options: Vec<(&str, Value)>) -> Message {
    if !options.iter().any(|(key, _)| *key == "handle_token") {
        options.push(("handle_token", Value::Str("email_test".into())));
    }
    Message::call(
        "org.freedesktop.portal.Desktop",
        super::super::PORTAL_PATH,
        INTERFACE,
        "ComposeEmail",
    )
    .with_body(vec![
        Value::Str(String::new()),
        super::super::dictionary(options),
    ])
}

fn decode(bytes: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
            decoded.push(u8::from_str_radix(hex, 16).unwrap());
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    decoded
}

#[test]
fn email_compose_fields_escaping_validation_and_transport_limits() {
    let input = parse(&call(vec![("handle_token", Value::Str("empty".into()))])).unwrap();
    assert_eq!(input.handle_token, "empty");
    assert!(input.parent.is_empty() && input.activation_token.is_none());
    assert!(input.fields == Fields::default());
    assert_eq!(input.mailto(&[]).unwrap(), "mailto:");
    let empty_text = Fields {
        subject: Some(String::new()),
        body: Some(String::new()),
        ..Fields::default()
    };
    assert_eq!(empty_text.mailto(&[]).unwrap(), "mailto:?subject=&body=");

    let subject = "  Grüße & subject=?%{body}  ";
    let body = "line one\r\nline two\n + % = & ? # ' \" $(cmd) 中文 \t";
    let input = parse(&call(vec![
        ("handle_token", Value::Str("fields".into())),
        ("address", Value::Str("First+tag@Example.COM".into())),
        (
            "addresses",
            Value::strings([
                "a&b?c%def@example.com".into(),
                "First+tag@Example.COM".into(),
            ]),
        ),
        (
            "cc",
            Value::strings(["cc@example.com".into(), "cc@example.com".into()]),
        ),
        ("bcc", Value::strings(["bcc@example.com".into()])),
        ("subject", Value::Str(subject.into())),
        ("body", Value::Str(body.into())),
        ("activation_token", Value::Str("opaque-token".into())),
    ]))
    .unwrap();
    assert_eq!(input.activation_token.as_deref(), Some("opaque-token"));
    let uri = input.mailto(&[]).unwrap();
    let (recipients, query) = uri
        .strip_prefix("mailto:")
        .unwrap()
        .split_once('?')
        .unwrap();
    let recipients: Vec<_> = recipients
        .split(',')
        .map(|p| String::from_utf8(decode(p.as_bytes())).unwrap())
        .collect();
    assert_eq!(
        recipients,
        [
            "First+tag@Example.COM",
            "a&b?c%def@example.com",
            "First+tag@Example.COM"
        ]
    );
    let query: Vec<_> = query
        .split('&')
        .map(|part| {
            let (k, v) = part.split_once('=').unwrap();
            (k, String::from_utf8(decode(v.as_bytes())).unwrap())
        })
        .collect();
    assert_eq!(
        query,
        [
            ("cc", "cc@example.com,cc@example.com".into()),
            ("bcc", "bcc@example.com".into()),
            ("subject", subject.into()),
            ("body", body.into())
        ]
    );
    assert!(
        input.fields
            == serde_json::from_slice::<Fields>(&serde_json::to_vec(&input.fields).unwrap())
                .unwrap()
    );

    let path = b"/folder/a &%?#'\xFF.txt";
    let file_uri = crate::program::file_uri(path);
    let uri = Fields::default()
        .mailto(std::slice::from_ref(&file_uri))
        .unwrap();
    assert_eq!(
        uri,
        "mailto:?attachment=file%3A%2F%2F%2Ffolder%2Fa%2520%2526%2525%253F%2523%2527%25FF.txt"
    );
    let received_file_uri = decode(uri.split_once("attachment=").unwrap().1.as_bytes());
    assert_eq!(received_file_uri, file_uri.as_bytes());
    assert_eq!(
        decode(received_file_uri.strip_prefix(b"file://").unwrap()),
        path
    );
    for invalid in [
        "https://example.com/file",
        "file://remote/file",
        "file:///bad name",
        "file:///bad%",
        "file:///bad%GG",
    ] {
        assert_eq!(
            Fields::default().mailto(&[invalid.into()]),
            Err(Invalid::Attachment)
        );
    }

    for options in [
        vec![("address", Value::ObjectPath("/wrong".into()))],
        vec![("addresses", Value::Str("not-an-array@example.com".into()))],
        vec![(
            "cc",
            Value::Array {
                element: "o".into(),
                items: vec![Value::ObjectPath("/wrong".into())],
            },
        )],
        vec![("bcc", Value::Bool(true))],
        vec![("subject", Value::Uint32(9))],
        vec![("body", Value::Bool(false))],
        vec![(
            "attachment_fds",
            Value::strings(["/unmediated/file".into()]),
        )],
        vec![("activation_token", Value::Bool(true))],
        vec![("handle_token", Value::Str("bad/path".into()))],
        vec![
            ("subject", Value::Str("first".into())),
            ("subject", Value::Str("second".into())),
        ],
        vec![("attachments", Value::strings(["/unmediated/file".into()]))],
    ] {
        assert!(parse(&call(options)).is_err());
    }
    let mut malformed = call(Vec::new());
    malformed.body[0] = Value::ObjectPath("/wrong".into());
    assert!(matches!(parse(&malformed), Err(Invalid::Envelope)));
    malformed.body = vec![Value::Str(String::new())];
    assert!(matches!(parse(&malformed), Err(Invalid::Envelope)));
    let mut signal = call(Vec::new());
    signal.kind = crate::dbus::MessageKind::Signal;
    assert!(matches!(parse(&signal), Err(Invalid::Envelope)));

    for address in [
        "x@example.com",
        "a.!#$%&'*+/=?^_{}|~-@localhost",
        "x@XN--domain.example",
    ] {
        assert!(valid_address(address));
    }
    for address in [
        "",
        "x",
        "@example.com",
        "x@",
        "x@@example.com",
        "x@-example.com",
        "x@example-.com",
        "x@example..com",
        "name <x@example.com>",
        "x@example.com\nbcc:y@example.com",
        "x@éxample.com",
    ] {
        assert!(!valid_address(address));
    }
    assert!(!valid_address(&format!("x@{}.example", "a".repeat(64))));
    let mut fields = Fields {
        subject: Some("界".repeat(200)),
        ..Fields::default()
    };
    assert!(fields.validate().is_ok());
    fields.subject = Some("界".repeat(201));
    assert_eq!(fields.validate(), Err(Invalid::Subject));
    for s in ["a\nb", "a\rb", "a\0b"] {
        fields.subject = Some(s.into());
        assert_eq!(fields.validate(), Err(Invalid::Subject));
    }
    fields.subject = None;
    fields.body = Some("x".repeat(MAX_TEXT_BYTES + 1));
    assert_eq!(fields.validate(), Err(Invalid::ContentLimit));
    fields.body = Some("x".repeat(MAX_FIELD_BYTES));
    fields.bcc = vec!["y@example.com".into()];
    assert_eq!(fields.validate(), Err(Invalid::ContentLimit));
    fields.body = Some("x".repeat(128 * 1024));
    fields.cc = vec!["x@example.com".into(); 300];
    assert!(fields.validate().is_ok());

    let draft = parse(&call(vec![
        ("address", Value::Str("To+tag@Example.com".into())),
        ("addresses", Value::strings(["second@example.com".into()])),
        ("cc", Value::strings(["cc@example.com".into()])),
        ("bcc", Value::strings(["bcc@example.com".into()])),
        ("subject", Value::Str(String::new())),
        ("body", Value::Str(" &%🦀\r\n{opaque}$(command)".into())),
    ]))
    .unwrap();
    let uri = draft.mailto(&[]).unwrap();
    let before = serde_json::to_vec(&draft.fields).unwrap();
    assert!(uri.contains("&subject=&body=%20%26%25%F0%9F%A6%80%0D%0A"));
    for limit in [0, 6, uri.len() - 1] {
        assert_eq!(
            draft.mailto_for_transport(&[], limit),
            Err(Invalid::TransportLimit)
        );
    }
    for limit in [uri.len(), uri.len() + 1, MAX_URI_BYTES] {
        assert_eq!(draft.mailto_for_transport(&[], limit).unwrap(), uri);
    }
    assert_eq!(serde_json::to_vec(&draft.fields).unwrap(), before);
    assert_eq!(
        Fields::default().mailto_for_transport(&[], 7).unwrap(),
        "mailto:"
    );
    let large = Fields {
        body: Some("🦀%".repeat(32 * 1024)),
        ..Fields::default()
    };
    assert!(large.validate().is_ok());
    assert_eq!(
        large.mailto_for_transport(&[], 32 * 1024),
        Err(Invalid::TransportLimit)
    );

    let attachments = [
        "file:///tmp/raw%20%FF.txt".to_string(),
        "file:///tmp/other.txt".to_string(),
    ];
    let full = Fields::default().mailto(&attachments).unwrap();
    assert_eq!(
        Fields::default()
            .mailto_for_transport(&attachments, full.len())
            .unwrap(),
        full
    );
    assert_eq!(
        Fields::default().mailto_for_transport(&attachments, full.len() - 1),
        Err(Invalid::TransportLimit)
    );
    assert_eq!(
        draft.mailto_for_transport(&attachments, 0),
        Err(Invalid::Attachment)
    );
}

#[test]
fn email_compose_attachment_descriptors_and_opath_contracts() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("attachment.txt");
    seeddesk_atomic_file::write(&path, b"attachment bytes").unwrap();

    let mut message = call(Vec::new());
    let descriptor = message
        .attach_unix_fd(File::open(&path).unwrap().into())
        .unwrap();
    message.body[1] = super::super::dictionary(vec![(
        "attachment_fds",
        Value::Array {
            element: "h".into(),
            items: vec![descriptor.clone(), descriptor],
        },
    )]);
    let input = parse(&message).unwrap();
    drop(message);
    assert_eq!(input.attachments.len(), 2);
    for fd in &input.attachments {
        // SAFETY: F_GETFD reads this owned, live descriptor without mutation.
        assert_ne!(
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        assert!(File::from(fd.try_clone().unwrap())
            .metadata()
            .unwrap()
            .is_file());
    }
    assert_eq!(input.mailto(&[]), Err(Invalid::Attachment));
    let uri = crate::program::file_uri(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()));
    assert_eq!(input.mailto(&[uri]), Err(Invalid::Attachment));
    drop(input);

    let mut message = call(Vec::new());
    let path_fd = File::options()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
        .open(&path)
        .unwrap();
    let value = message.attach_unix_fd(path_fd.into()).unwrap();
    assert!(matches!(parse(&message), Err(Invalid::Descriptor)));
    message.body[1] = super::super::dictionary(vec![(
        "attachment_fds",
        Value::Array {
            element: "h".into(),
            items: vec![value],
        },
    )]);
    let input = parse(&message).unwrap();
    assert_eq!(input.attachments.len(), 1);
    // SAFETY: F_GETFL only reads this live descriptor's access mode.
    assert_ne!(
        unsafe { libc::fcntl(input.attachments[0].as_raw_fd(), libc::F_GETFL) } & libc::O_PATH,
        0
    );
    message.body[1] = super::super::dictionary(vec![(
        "attachment_fds",
        Value::Array {
            element: "h".into(),
            items: vec![Value::UnixFd(99)],
        },
    )]);
    assert!(matches!(parse(&message), Err(Invalid::Descriptor)));
}

#[test]
fn controlled_peer_wire_preserves_compose_fields_and_owned_attachment_objects() {
    use crate::dbus::Connection;
    use std::os::unix::{ffi::OsStringExt, net::UnixStream};
    let source = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    let path = source
        .path()
        .join(std::ffi::OsString::from_vec(b"wire &%\xFF.txt".to_vec()));
    seeddesk_atomic_file::write(&path, b"wire attachment bytes\0\xFF").unwrap();
    let subject = "Opaque &?%{body} subject";
    let body = "line one\r\nline two &?%{subject} $(command)";
    let mut outgoing = call(vec![
        ("address", Value::Str("First+tag@Example.COM".into())),
        ("cc", Value::strings(["copy@example.com".into()])),
        ("bcc", Value::strings(["private@example.com".into()])),
        ("subject", Value::Str(subject.into())),
        ("body", Value::Str(body.into())),
        ("activation_token", Value::Str("opaque-activation".into())),
    ]);
    outgoing.body[0] = Value::Str("wayland:opaque-exported-parent".into());
    let fd = outgoing
        .attach_unix_fd(
            File::options()
                .read(true)
                .custom_flags(libc::O_CLOEXEC)
                .open(&path)
                .unwrap()
                .into(),
        )
        .unwrap();
    let Value::Array { items, .. } = &mut outgoing.body[1] else {
        panic!("the options are a dictionary");
    };
    items.push(Value::DictEntry(
        Box::new(Value::Str("attachment_fds".into())),
        Box::new(Value::Variant(Box::new(Value::Array {
            element: "h".into(),
            items: vec![fd],
        }))),
    ));
    // A controlled peer exercises bytes and SCM_RIGHTS only. It deliberately
    // supplies no authenticated bus/caller facts and grants no launch authority.
    let (sending, receiving) = UnixStream::pair().unwrap();
    let mut sending = Connection::from_peer(sending).unwrap();
    let mut receiving = Connection::from_peer(receiving).unwrap();
    sending.send(outgoing).unwrap();
    sending.flush().unwrap();
    assert!(!sending.wants_write());
    let received = receiving.receive().unwrap();
    assert_eq!(received.len(), 1);
    let mut input = parse(&received[0]).unwrap();
    assert_eq!(input.parent, "wayland:opaque-exported-parent");
    assert_eq!(input.activation_token.as_deref(), Some("opaque-activation"));
    assert_eq!(
        input.fields.address.as_deref(),
        Some("First+tag@Example.COM")
    );
    assert_eq!(input.fields.cc, ["copy@example.com"]);
    assert_eq!(input.fields.bcc, ["private@example.com"]);
    assert_eq!(input.fields.subject.as_deref(), Some(subject));
    assert_eq!(input.fields.body.as_deref(), Some(body));
    drop(received);
    sending.close();
    receiving.close();
    std::fs::remove_file(path).unwrap();
    let prepared = attachments::Batch::stage(
        staging.path(),
        std::mem::take(&mut input.attachments),
        || false,
    )
    .unwrap();
    assert_eq!(prepared.paths().len(), 1);
    assert_eq!(
        std::fs::read(&prepared.paths()[0]).unwrap(),
        b"wire attachment bytes\0\xFF"
    );
    assert!(prepared.uris()[0].ends_with("/wire%20%26%25%FF.txt"));
    let uri = input.fields.mailto(&prepared.uris()).unwrap();
    assert!(uri.contains("attachment=file%3A"));
    let staged = prepared.paths()[0].clone();
    drop(input);
    assert_eq!(
        std::fs::read(&staged).unwrap(),
        b"wire attachment bytes\0\xFF"
    );
    drop(prepared);
    assert!(!staged.exists());
}

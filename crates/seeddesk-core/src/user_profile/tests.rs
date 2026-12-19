use super::*;
use std::collections::VecDeque;

fn properties(uid: u64, name: &str, icon: &str) -> Vec<Value> {
    vec![Value::Array {
        element: "{sv}".into(),
        items: [
            ("Uid", Value::Uint64(uid)),
            ("UserName", Value::Str("person".into())),
            ("RealName", Value::Str(name.into())),
            ("IconFile", Value::Str(icon.into())),
        ]
        .into_iter()
        .map(|(key, value)| {
            Value::DictEntry(
                Box::new(Value::Str(key.into())),
                Box::new(Value::Variant(Box::new(value))),
            )
        })
        .collect(),
    }]
}
fn response(body: Vec<Value>) -> Message {
    Message::reply_to(&Message::call(SERVICE, PATH, SERVICE, "FindUserById"), body)
}
struct Fake {
    replies: VecDeque<Result<Message, Error>>,
    calls: Vec<Message>,
}
impl Transport for Fake {
    fn call(&mut self, message: Message) -> Result<Message, Error> {
        self.calls.push(message);
        self.replies
            .pop_front()
            .expect("unexpected account request")
    }
}
fn fake(replies: Vec<Result<Message, Error>>) -> Client<Fake> {
    Client::from_transport(
        1001,
        Fake {
            replies: replies.into(),
            calls: Vec::new(),
        },
    )
}
fn found() -> Result<Message, Error> {
    Ok(response(vec![Value::ObjectPath(format!(
        "{PATH}/User1001"
    ))]))
}
fn read(name: &str, icon: &str) -> Result<Message, Error> {
    Ok(response(properties(1001, name, icon)))
}

#[test]
fn reads_find_the_bound_uid_and_never_cache_or_mutate_an_account() {
    let mut client = fake(vec![
        found(),
        read("Full Name", ""),
        found(),
        read("Changed Elsewhere", ""),
    ]);
    assert_eq!(client.read().unwrap().real_name, "Full Name");
    assert_eq!(client.read().unwrap().real_name, "Changed Elsewhere");
    let methods: Vec<_> = client
        .transport
        .calls
        .iter()
        .map(|c| c.member.as_deref().unwrap())
        .collect();
    assert_eq!(
        methods,
        ["FindUserById", "GetAll", "FindUserById", "GetAll"]
    );
    assert_eq!(client.transport.calls[0].body, [Value::Int64(1001)]);
}

#[test]
fn another_uid_or_malformed_property_shape_is_rejected_before_a_write() {
    let mut client = fake(vec![Ok(response(vec![Value::ObjectPath(format!(
        "{PATH}/User1002"
    ))]))]);
    assert!(client.set_real_name("Mine").is_err());
    assert_eq!(client.transport.calls.len(), 1);
    let mut client = fake(vec![
        found(),
        Ok(response(properties(1002, "Other Person", ""))),
    ]);
    assert!(client.set_real_name("Mine").is_err());
    assert_eq!(client.transport.calls.len(), 2);
    let valid = properties(1001, "Name", "");
    assert!(parse_profile(1001, &valid).is_ok());
    for bad in [
        vec![],
        vec![Value::Str("not properties".into())],
        properties(1002, "Name", ""),
        properties(1001, "Name", "relative.png"),
        properties(1001, "Name\nInjected", ""),
    ] {
        assert!(parse_profile(1001, &bad).is_err());
    }
    let mut duplicate = valid.clone();
    if let Value::Array { items, .. } = &mut duplicate[0] {
        items.push(items[0].clone());
    }
    assert!(parse_profile(1001, &duplicate).is_err());
    let mut unwrapped = valid;
    if let Value::Array { items, .. } = &mut unwrapped[0] {
        items[0] = Value::DictEntry(
            Box::new(Value::Str("Uid".into())),
            Box::new(Value::Uint64(1001)),
        );
    }
    assert!(parse_profile(1001, &unwrapped).is_err());
}

#[test]
fn name_writes_are_confirmed_by_a_fresh_authoritative_read() {
    let mut client = fake(vec![
        found(),
        read("Before", ""),
        Ok(response(vec![])),
        found(),
        read("After", ""),
    ]);
    assert_eq!(client.set_real_name("After").unwrap().real_name, "After");
    assert_eq!(
        client.transport.calls[2].member.as_deref(),
        Some("SetRealName")
    );
    let mut client = fake(vec![
        found(),
        read("Before", ""),
        Ok(response(vec![])),
        found(),
        read("Before", ""),
    ]);
    assert_eq!(client.set_real_name("After"), Err(Error::Uncertain));
    let mut client = fake(vec![found(), read("Before", ""), Err(Error::Denied)]);
    assert_eq!(client.set_real_name("After"), Err(Error::Denied));
    assert_eq!(client.transport.calls.len(), 3);
}

#[test]
fn icon_writes_accept_the_services_copied_path_and_reset_default() {
    let mut client = fake(vec![
        found(),
        read("Name", ""),
        Ok(response(vec![])),
        found(),
        read("Name", "/var/lib/AccountsService/icons/person"),
    ]);
    assert_eq!(
        client
            .set_icon_file("/home/person/submitted.png")
            .unwrap()
            .icon_file,
        "/var/lib/AccountsService/icons/person"
    );
    for default in ["", "/home/person/.face"] {
        let mut client = fake(vec![
            found(),
            read("Name", "/var/lib/AccountsService/icons/person"),
            Ok(response(vec![])),
            found(),
            read("Name", default),
        ]);
        assert_eq!(client.set_icon_file("").unwrap().icon_file, default);
        assert_eq!(client.transport.calls[2].body, [Value::Str(String::new())]);
    }
}

fn bus() -> SystemBus {
    let (stream, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    SystemBus {
        connection: Connection::from_peer(stream).unwrap(),
        cancel: Arc::new(Flag::new().unwrap()),
        uid: 1001,
        owner: Some(":1.7".into()),
        dirty: false,
    }
}
#[test]
fn watcher_handles_owner_loss_replacement_and_only_its_own_users_events() {
    let mut bus = bus();
    let mut message = Message::signal(&format!("{PATH}/User1002"), USER_INTERFACE, "Changed");
    message.sender = Some(":1.7".into());
    bus.signal(&message);
    assert!(!bus.dirty);
    message.path = Some(format!("{PATH}/User1001"));
    message.sender = Some(":1.8".into());
    bus.signal(&message);
    assert!(!bus.dirty);
    message.sender = Some(":1.7".into());
    bus.signal(&message);
    assert!(bus.dirty);
    bus.dirty = false;
    let mut owner = Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
        Value::Str(SERVICE.into()),
        Value::Str(":1.7".into()),
        Value::Str("".into()),
    ]);
    owner.sender = Some(BUS_SERVICE.into());
    bus.signal(&owner);
    assert!(bus.dirty);
    assert!(bus.owner.is_none());
    owner.body[2] = Value::Str(":1.9".into());
    bus.signal(&owner);
    assert_eq!(bus.owner.as_deref(), Some(":1.9"));
    bus.dirty = false;
    bus.signal(&message);
    assert!(!bus.dirty);
    message.sender = Some(":1.9".into());
    bus.signal(&message);
    assert!(bus.dirty);
}

#[test]
fn cancellation_refuses_a_call_before_sending_anything() {
    let mut bus = bus();
    bus.cancel.raise();
    assert_eq!(
        bus.call(Message::call(SERVICE, PATH, SERVICE, "FindUserById")),
        Err(Error::Cancelled)
    );
}

#[test]
fn managed_photo_decode_is_bounded_and_failure_preserves_identity() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("photo.png");
    seeddesk_atomic_file::write(
        &path,
        crate::png::encode_rgba(256, 128, &vec![255; 256 * 128 * 4]).unwrap(),
    )
    .unwrap();
    let profile = Profile {
        uid: 1001,
        username: "person".into(),
        real_name: "Name".into(),
        icon_file: path.to_str().unwrap().into(),
    };
    let snapshot = snapshot(profile.clone());
    assert_eq!(snapshot.profile, profile);
    let image = snapshot.thumbnail.unwrap();
    assert_eq!(
        (image.width, image.height, image.pixels.len()),
        (128, 128, 128 * 128 * 4)
    );
    let failed = snapshot_for_missing(profile);
    assert!(failed.thumbnail.is_none());
    assert!(failed.picture_error.is_some());
    assert_eq!(failed.profile.real_name, "Name");
}
fn snapshot_for_missing(mut profile: Profile) -> Snapshot {
    profile.icon_file = "/a/file/that/does/not/exist.png".into();
    snapshot(profile)
}

#[test]
fn submitted_photo_lifetime_covers_service_copy_and_removes_the_file_on_drop() {
    let directory = tempfile::tempdir().unwrap();
    let png = crate::png::encode_rgba(2, 2, &[255; 16]).unwrap();
    let submitted = SubmittedIcon::create_in(&png, directory.path()).unwrap();
    let submitted_path = submitted.path().to_path_buf();
    assert_eq!(std::fs::read(&submitted_path).unwrap(), png);
    let copied = directory.path().join("service-copy.png");
    seeddesk_atomic_file::write(&copied, &png).unwrap();
    let profile = Profile {
        uid: 1001,
        username: "person".into(),
        real_name: "Name".into(),
        icon_file: copied.to_str().unwrap().into(),
    };
    assert_eq!(submitted.confirm(&profile), Ok(()));
    seeddesk_atomic_file::write(&copied, b"wrong copy").unwrap();
    assert_eq!(submitted.confirm(&profile), Err(Error::Uncertain));
    drop(submitted);
    assert!(!submitted_path.exists());
}

#[test]
fn refresh_discards_queued_and_slow_observations_from_the_previous_epoch() {
    let result = |name: &str| {
        Ok(Snapshot {
            profile: Profile {
                uid: 1001,
                username: "person".into(),
                real_name: name.into(),
                icon_file: String::new(),
            },
            thumbnail: None,
            picture_error: None,
        })
    };
    let mut mailbox = Mailbox {
        epoch: 0,
        value: None,
        ended: false,
    };
    let old_read = mailbox.epoch;
    mailbox.invalidate(); // local mutation readback supersedes a slow photo read.
    assert!(!mailbox.publish(old_read, result("Old Name")));
    assert!(mailbox.value.is_none());
    let new_read = mailbox.epoch;
    assert!(mailbox.publish(new_read, result("Saved Name")));
    assert_eq!(
        mailbox.value.take().unwrap().unwrap().profile.real_name,
        "Saved Name"
    );
    assert!(mailbox.publish(new_read, result("Already Queued")));
    mailbox.invalidate();
    assert!(mailbox.value.is_none()); // refresh also clears unread queued results.
    assert!(!mailbox.publish(new_read, Err(Error::Unavailable)));
    assert!(mailbox.value.is_none());
    assert!(mailbox.publish(mailbox.epoch, result("Fresh Read")));
    assert_eq!(
        mailbox.value.unwrap().unwrap().profile.real_name,
        "Fresh Read"
    );
}

use super::*;

fn state() -> (tempfile::TempDir, PortalState) {
    let root = tempfile::tempdir().unwrap();
    let publisher = Publisher::at(root.path(), ServiceKind::Portal, None).unwrap();
    (root, PortalState::new(publisher))
}

fn call(sender: &str, path: &str, interface: &str, member: &str, body: Vec<Value>) -> Message {
    let mut call = Message::call(PORTAL_NAME, path, interface, member).with_body(body);
    call.sender = Some(sender.into());
    call
}

fn create_call(sender: &str, token: &str) -> Message {
    call(
        sender,
        PORTAL_PATH,
        INHIBIT_INTERFACE,
        "CreateMonitor",
        vec![
            Value::Str(String::new()),
            Value::Array {
                element: "{sv}".into(),
                items: vec![
                    entry("handle_token", Value::Str(format!("request_{token}"))),
                    entry("session_handle_token", Value::Str(token.into())),
                ],
            },
        ],
    )
}

fn monitor(state: &mut PortalState, sender: &str, token: &str) -> String {
    assert_eq!(
        answer(&create_call(sender, token), state, None).kind,
        MessageKind::MethodReturn
    );
    state.monitors.last().unwrap().handle.clone()
}

fn published(root: &Path) -> ServiceRecord {
    session_control::read_service_record(root, ServiceKind::Portal)
        .unwrap()
        .unwrap()
}

fn command(root: &Path, state: &mut PortalState, transaction: u64, phase: EndSessionPhase) {
    session_control::write_end_session_command(
        root,
        session_control::EndSessionCommand::new(transaction, phase),
    )
    .unwrap();
    state.sync_monitor_command().unwrap();
}

fn ack(state: &mut PortalState, sender: &str, handle: &str) -> Message {
    answer(
        &call(
            sender,
            PORTAL_PATH,
            INHIBIT_INTERFACE,
            "QueryEndResponse",
            vec![Value::ObjectPath(handle.into())],
        ),
        state,
        None,
    )
}

fn change_state(message: &Message) -> Option<u32> {
    assert!(message.is(INHIBIT_INTERFACE, "StateChanged"));
    message.body[1]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|item| match item {
            Value::DictEntry(key, value) if key.as_str() == Some("session-state") => match value
                .as_ref()
            {
                Value::Variant(value) => value.as_i64().and_then(|value| u32::try_from(value).ok()),
                _ => None,
            },
            _ => None,
        })
}

#[test]
fn monitor_query_inhibit_end_and_cancel_share_the_published_transaction() {
    let (root, mut state) = state();
    state.set_monitor_lock(false);
    let handle = monitor(&mut state, ":1.10", "monitor");
    assert!(state.monitor_messages[0].is(REQUEST_INTERFACE, "Response"));
    assert_eq!(
        state.monitor_messages[0].body,
        vec![
            Value::Uint32(0),
            Value::Array {
                element: "{sv}".into(),
                items: vec![entry("session_handle", Value::Str(handle.clone()))]
            }
        ]
    );
    assert_eq!(change_state(&state.monitor_messages[1]), Some(1));
    assert_eq!(
        published(root.path()).participants[0].state,
        ParticipantState::Registered
    );
    state.monitor_messages.clear();

    command(root.path(), &mut state, 41, EndSessionPhase::Query);
    assert_eq!(change_state(&state.monitor_messages[0]), Some(2));
    assert_eq!(
        state.monitor_messages[0].destination.as_deref(),
        Some(":1.10")
    );
    assert_eq!(
        ack(&mut state, ":1.11", &handle).error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.AccessDenied")
    );
    assert_eq!(
        published(root.path()).participants[0].state,
        ParticipantState::QueryPending
    );
    let inhibit_call = call(
        ":1.10",
        PORTAL_PATH,
        INHIBIT_INTERFACE,
        "Inhibit",
        vec![
            Value::Str(String::new()),
            Value::Uint32(1),
            Value::Array {
                element: "{sv}".into(),
                items: vec![entry("handle_token", Value::Str("save".into()))],
            },
        ],
    );
    let inhibitor = answer(&inhibit_call, &mut state, None).body[0]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        ack(&mut state, ":1.10", &handle).kind,
        MessageKind::MethodReturn
    );
    let ready = published(root.path());
    assert_eq!(ready.inhibitors, vec![PublishedInhibitor { flags: 1 }]);
    assert_eq!(
        ready.participants[0],
        PublishedParticipant {
            transaction: Some(41),
            state: ParticipantState::QueryApproved
        }
    );
    assert_eq!(ack(&mut state, ":1.10", &handle).kind, MessageKind::Error);

    answer(
        &call(":1.10", &inhibitor, REQUEST_INTERFACE, "Close", Vec::new()),
        &mut state,
        None,
    );
    state.monitor_messages.clear();
    command(root.path(), &mut state, 41, EndSessionPhase::End);
    assert_eq!(change_state(&state.monitor_messages[0]), Some(3));
    state.monitor_messages_flushed().unwrap();
    assert_eq!(
        published(root.path()).participants[0].state,
        ParticipantState::EndPending,
        "queued Ending cannot count as delivered"
    );
    state.monitor_messages.clear(); // The connection has sent the signal.
    state.monitor_messages_flushed().unwrap();
    assert_eq!(
        published(root.path()).participants[0].state,
        ParticipantState::EndApproved
    );
    command(root.path(), &mut state, 41, EndSessionPhase::Cancel);
    assert_eq!(change_state(&state.monitor_messages[0]), Some(1));
    assert_eq!(
        published(root.path()).participants[0],
        PublishedParticipant {
            transaction: None,
            state: ParticipantState::Registered
        }
    );
    state.monitor_messages.clear();
    command(root.path(), &mut state, 42, EndSessionPhase::Query);
    assert_eq!(published(root.path()).participants[0].transaction, Some(42));
    state.remove_sender(":1.10");
    assert!(state.monitors.is_empty());
    assert!(state.monitor_messages.is_empty());
    assert!(
        session_control::read_service_record(root.path(), ServiceKind::Portal)
            .unwrap()
            .is_none()
    );
}

#[test]
fn monitor_admission_close_and_replies_preserve_caller_and_transaction_ownership() {
    let (root, mut state) = state();
    let handle = monitor(&mut state, ":1.10", "first");
    let second = monitor(&mut state, ":1.11", "second");
    let foreign = call(":1.11", &handle, SESSION_INTERFACE, "Close", Vec::new());
    assert_eq!(
        answer(&foreign, &mut state, None).error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.AccessDenied")
    );
    state.monitor_messages.clear();
    command(root.path(), &mut state, 7, EndSessionPhase::End);
    assert!(
        state.monitor_messages.is_empty(),
        "End never skips an unapproved Query"
    );
    assert_eq!(ack(&mut state, ":1.10", &handle).kind, MessageKind::Error);
    assert_eq!(
        answer(&create_call(":1.12", "late"), &mut state, None).kind,
        MessageKind::Error
    );
    command(root.path(), &mut state, 7, EndSessionPhase::Cancel);
    let close_call = call(":1.10", &handle, SESSION_INTERFACE, "Close", Vec::new());
    assert_eq!(
        answer(&close_call, &mut state, None).kind,
        MessageKind::MethodReturn
    );
    assert!(state
        .monitor_messages
        .last()
        .unwrap()
        .is(SESSION_INTERFACE, "Closed"));
    assert_eq!(
        answer(&create_call(":1.10", "first"), &mut state, None)
            .error_name
            .as_deref(),
        Some("org.freedesktop.portal.Error.Exists")
    );
    state.remove_sender(":1.10");
    assert_eq!(state.monitors.len(), 1);
    assert_eq!(state.monitors[0].handle, second);
    seeddesk_atomic_file::write(
        root.path()
            .join(session_control::RECORD_DIRECTORY)
            .join(session_control::COMMAND_RECORD),
        b"invalid",
    )
    .unwrap();
    assert_eq!(
        answer(&create_call(":1.12", "unreadable"), &mut state, None).kind,
        MessageKind::Error
    );
    assert_eq!(state.monitors.len(), 1);
}

#[test]
fn monitor_lock_changes_do_not_repeat_queries_or_write_participant_state() {
    let (root, mut state) = state();
    monitor(&mut state, ":1.10", "monitor");
    state.monitor_messages.clear();
    command(root.path(), &mut state, 5, EndSessionPhase::Query);
    let before = published(root.path());
    state.monitor_messages.clear();
    state.set_monitor_lock(true);
    assert_eq!(state.monitor_messages.len(), 1);
    assert_eq!(
        change_state(&state.monitor_messages[0]),
        None,
        "lock is a changed field, never another query"
    );
    assert_eq!(
        state.monitor_messages[0].body[1],
        Value::Array {
            element: "{sv}".into(),
            items: vec![entry("screensaver-active", Value::Bool(true))]
        }
    );
    state.set_monitor_lock(true);
    assert_eq!(state.monitor_messages.len(), 1);
    assert_eq!(published(root.path()), before);
}

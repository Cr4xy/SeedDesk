//! What this crate adds to the shared engine: its D-Bus codec, its text
//! fields and its geometry. The engine's own protocol behaviour is tested in
//! `seeddesk_ui::accessibility`.

use super::{incoming, outgoing, Action, Range, WindowSnapshot};
use crate::dbus::{Message, Value};
use seeddesk_ui::accessibility as engine;
use serde_json::{json, Value as Json};

fn control(label: &str, role: &str, focused: bool) -> Json {
    json!({"parent":null,"label":label,"role":role,
        "interaction":{"interactive":true,"enabled":true,"supports_press":true,"focused":focused,"checked":null,"selected":null,"expanded":null},
        "sources":[{"build_id":"fixture","file":"src/view.rs","line":1,"column":1,"purpose":"draw"}],
        "region":{"spans":[{"rectangle":{"x":10240,"y":20480,"width":102400,"height":30720},"coverage":255}]}})
}
fn window(nodes: Vec<Json>, focused: bool) -> WindowSnapshot {
    WindowSnapshot::new(
        0,
        "Example",
        focused,
        (640, 480),
        &Some(json!({"nodes_complete":true,"nodes":nodes})),
    )
}
fn call(path: &str, interface: &str, member: &str, body: Vec<Value>) -> engine::Message {
    let mut call = Message::call(":1.7", path, interface, member, body);
    call.serial = 12;
    call.sender = Some(":1.8".into());
    incoming(Message::decode(&call.encode(12)).unwrap())
}
fn answer(bridge: &mut engine::Bridge, call: engine::Message) -> Message {
    let engine::Reply::Message(reply) = bridge.handle(&call) else {
        panic!("unexpected operation");
    };
    Message::decode(&outgoing(reply).encode(13)).unwrap()
}
fn leaf(bridge: &mut engine::Bridge) -> String {
    let children = |bridge: &mut engine::Bridge, path: &str| -> Vec<String> {
        answer(
            bridge,
            call(path, engine::ACCESSIBLE, "GetChildren", vec![]),
        )
        .body[0]
            .as_items()
            .unwrap()
            .iter()
            .map(|v| v.as_items().unwrap()[1].as_str().unwrap().to_owned())
            .collect()
    };
    let frame = children(bridge, engine::ROOT).remove(0);
    children(bridge, &frame).remove(0)
}
fn bridge(snapshot: WindowSnapshot) -> engine::Bridge {
    let mut bridge = engine::Bridge::new(":1.7", "fixture");
    bridge.update(&[snapshot.0]);
    bridge
}

#[test]
fn the_cache_and_states_cross_the_application_codec_with_standard_wire_types() {
    let mut node = control("Remember", "checkbox", true);
    node["interaction"]["checked"] = json!(true);
    let mut bridge = bridge(window(vec![node], true));
    let path = leaf(&mut bridge);
    let state = answer(
        &mut bridge,
        call(&path, engine::ACCESSIBLE, "GetState", vec![]),
    );
    assert_eq!(state.body[0].signature(), "au");
    let cache = answer(
        &mut bridge,
        call(engine::CACHE, "org.a11y.atspi.Cache", "GetItems", vec![]),
    );
    assert_eq!(cache.body[0].signature(), "a((so)(so)(so)iiassusau)");
    assert_eq!(cache.body[0].as_items().unwrap().len(), 3);
    assert_eq!(cache.reply_serial, Some(12));
    assert_eq!(cache.destination.as_deref(), Some(":1.8"));
}

#[test]
fn every_value_survives_the_application_codec_both_ways() {
    let value = Value::Struct(vec![
        Value::Byte(1),
        Value::Bool(true),
        Value::U16(2),
        Value::I16(-3),
        Value::U32(4),
        Value::I32(-5),
        Value::U64(6),
        Value::I64(-7),
        Value::Double(0.5),
        Value::Str("é文".into()),
        Value::ObjectPath("/org/a11y/atspi/null".into()),
        Value::Signature("a{sv}".into()),
        Value::Array {
            element: "{sv}".into(),
            items: vec![Value::DictEntry(
                Box::new(Value::Str("key".into())),
                Box::new(Value::Variant(Box::new(Value::U32(9)))),
            )],
        },
    ]);
    let mut message = Message::call(":1.7", "/x", "x.y", "Z", vec![value.clone()]);
    message.serial = 4;
    let through = Message::decode(&outgoing(incoming(message.clone())).encode(4)).unwrap();
    assert_eq!(through.body, [value]);
}

#[test]
fn a_shared_field_exports_character_offsets_and_its_selection_as_an_operation() {
    let node = control("Search", "text-field", true);
    let mut snapshot = window(vec![node], true);
    let mut field = crate::field::Field::new("é文 hello");
    field.place_caret(0, false);
    field.place_caret(5, true);
    snapshot.field(crate::geom::Rect::new(10, 20, 100, 30), &field);
    let mut bridge = bridge(snapshot);
    let path = leaf(&mut bridge);
    let caret = answer(
        &mut bridge,
        call(
            &path,
            "org.freedesktop.DBus.Properties",
            "Get",
            vec![
                Value::Str("org.a11y.atspi.Text".into()),
                Value::Str("CaretOffset".into()),
            ],
        ),
    );
    assert_eq!(caret.body, [Value::Variant(Box::new(Value::I32(2)))]);
    let text = answer(
        &mut bridge,
        call(
            &path,
            "org.a11y.atspi.Text",
            "GetText",
            vec![Value::I32(0), Value::I32(2)],
        ),
    );
    assert_eq!(text.body, [Value::Str("é文".into())]);
    let engine::Reply::Action(target, action) = bridge.handle(&call(
        &path,
        "org.a11y.atspi.Text",
        "SetSelection",
        vec![Value::I32(0), Value::I32(1), Value::I32(2)],
    )) else {
        panic!("selection not dispatched");
    };
    assert_eq!(action, Action::Selection(1, 2));
    assert_eq!(target.window, 0);
}

#[test]
fn a_secret_field_exports_no_text_and_accepts_no_editing() {
    let mut snapshot = window(vec![control("Password", "field", true)], true);
    let mut secret = crate::field::Field::secret();
    secret.insert("do not export");
    snapshot.field(crate::geom::Rect::new(10, 20, 100, 30), &secret);
    let mut bridge = bridge(snapshot);
    let path = leaf(&mut bridge);
    assert_eq!(
        answer(
            &mut bridge,
            call(&path, engine::ACCESSIBLE, "GetRole", vec![])
        )
        .body,
        [Value::U32(40)]
    );
    let reply = answer(
        &mut bridge,
        call(
            &path,
            "org.a11y.atspi.Text",
            "GetText",
            vec![Value::I32(0), Value::I32(-1)],
        ),
    );
    assert!(reply.error_name.is_some());
    assert!(!String::from_utf8_lossy(&reply.encode(1)).contains("do not export"));
}

#[test]
fn a_range_attaches_to_the_control_its_area_is_drawn_in() {
    let mut snapshot = window(vec![control("Playhead", "slider", false)], true);
    snapshot.range(
        crate::geom::Rect::new(10, 20, 100, 30),
        Range {
            current: 0.25,
            minimum: 0.0,
            maximum: 1.0,
            increment: 0.01,
            writable: true,
        },
    );
    let mut bridge = bridge(snapshot.clone());
    let path = leaf(&mut bridge);
    let engine::Reply::Action(target, action) = bridge.handle(&call(
        &path,
        "org.freedesktop.DBus.Properties",
        "Set",
        vec![
            Value::Str("org.a11y.atspi.Value".into()),
            Value::Str("CurrentValue".into()),
            Value::Variant(Box::new(Value::Double(0.8))),
        ],
    )) else {
        panic!("value not dispatched");
    };
    assert_eq!(action, Action::Value(0.8));
    assert!(snapshot.confirms(&target, &action));
}

#[test]
fn editing_uses_shared_field_history_limits_and_unicode_boundaries() {
    let mut field = crate::field::Field::new("é文 hello");
    assert!(super::edit_field(&mut field, &Action::Selection(0, 2)));
    assert_eq!(field.selected(), "é文");
    assert!(super::edit_field(
        &mut field,
        &Action::Insert(2, "!".into())
    ));
    assert_eq!(field.text(), "é文! hello");
    assert!(super::edit_field(&mut field, &Action::Delete(0, 2)));
    assert_eq!(field.text(), "! hello");
    assert!(super::edit_field(
        &mut field,
        &Action::Replace("new\nline".into())
    ));
    assert_eq!(field.text(), "newline");
    assert!(super::edit_field(
        &mut field,
        &Action::Replace(String::new())
    ));
    assert_eq!(field.text(), "");
    assert!(!super::edit_field(&mut field, &Action::Caret(1)));
    let mut limited = crate::field::Field::new("ab").with_limit(2);
    assert!(super::edit_field(
        &mut limited,
        &Action::Replace("é文rest".into())
    ));
    assert_eq!(limited.text(), "é文");
    assert!(limited.undo());
    assert_eq!(limited.text(), "ab");
    let mut secret = crate::field::Field::secret();
    secret.insert("secret");
    assert!(!super::edit_field(
        &mut secret,
        &Action::Replace("replacement".into())
    ));
    assert_eq!(secret.text(), "secret");
}

/// Deterministic codec-backed bus test: verifies the serving loop handles a registry callback
/// arriving before the Embed reply and dispatches a press confirmed by the UI loop, without
/// threads, sleeps, clocks, or host services.
#[test]
fn registration_crosses_the_application_codec_and_dispatches_then_confirms_actions() {
    use std::collections::VecDeque;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Mutex,
    };
    struct Registry<'a> {
        stop: &'a AtomicBool,
        incoming: VecDeque<Message>,
        actions: Receiver<engine::Request>,
        replies: SyncSender<engine::Message>,
        snapshot: WindowSnapshot,
        serial: u32,
        embedded: bool,
        callback_answered: bool,
        action_answered: bool,
    }
    impl engine::Bus for Registry<'_> {
        fn unique_name(&self) -> &str {
            ":1.7"
        }
        fn send(&mut self, message: engine::Message) -> std::io::Result<u32> {
            self.serial += 1;
            let decoded = Message::decode(&outgoing(message).encode(self.serial))
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            if !self.embedded {
                assert_eq!(decoded.addressed(), ("org.a11y.atspi.Socket", "Embed"));
                self.embedded = true;
                let mut cache = Message::call(
                    ":1.7",
                    engine::CACHE,
                    "org.a11y.atspi.Cache",
                    "GetItems",
                    vec![],
                );
                cache.sender = Some(":1.0".into());
                self.incoming.push_back(cache);
                let mut returned = Message::reply_to(&decoded);
                returned.reply_serial = Some(self.serial);
                returned.body = vec![Value::Struct(vec![
                    Value::Str(":1.0".into()),
                    Value::ObjectPath(engine::ROOT.into()),
                ])];
                self.incoming.push_back(returned);
                let mut press = Message::call(
                    ":1.7",
                    "/org/a11y/atspi/accessible/node_1",
                    "org.a11y.atspi.Action",
                    "DoAction",
                    vec![Value::I32(0)],
                );
                press.sender = Some(":1.0".into());
                self.incoming.push_back(press);
            } else if decoded.kind == crate::dbus::MESSAGE_TYPE_METHOD_RETURN {
                if decoded
                    .body
                    .first()
                    .is_some_and(|value| value.signature() == "a((so)(so)(so)iiassusau)")
                {
                    self.callback_answered = true;
                }
                if decoded.body == [Value::Bool(true)] {
                    self.action_answered = true;
                }
            }
            Ok(self.serial)
        }
        fn wait_for_message(
            &mut self,
            _wait: std::time::Duration,
        ) -> std::io::Result<Option<engine::Message>> {
            if let Some(message) = self.incoming.pop_front() {
                self.serial += 1;
                return Ok(Some(incoming(
                    Message::decode(&message.encode(self.serial))
                        .map_err(|error| std::io::Error::other(error.to_string()))?,
                )));
            }
            if let Ok(request) = self.actions.try_recv() {
                assert!(self.snapshot.confirms(&request.target, &request.action));
                let mut reply = engine::Message::reply_to(&request.call);
                reply.body = vec![engine::Value::Bool(true)];
                self.replies.try_send(reply).unwrap();
                return Ok(None);
            }
            assert!(self.callback_answered && self.action_answered);
            self.stop.store(true, Ordering::Relaxed);
            Ok(None)
        }
    }
    let snapshot = window(vec![control("Press me", "button", false)], true);
    let published = Mutex::new((1, vec![snapshot.0.clone()]));
    let stop = AtomicBool::new(false);
    let (send_actions, actions) = mpsc::sync_channel(32);
    let (replies, receive_replies) = mpsc::sync_channel(32);
    let mut registry = Registry {
        stop: &stop,
        incoming: VecDeque::new(),
        actions,
        replies,
        snapshot,
        serial: 0,
        embedded: false,
        callback_answered: false,
        action_answered: false,
    };
    engine::serve_on(
        "fixture",
        &published,
        &send_actions,
        &receive_replies,
        &stop,
        &mut registry,
        None,
        None,
    )
    .unwrap();
    assert!(registry.callback_answered && registry.action_answered);
}

/// Describing a window asks the app about every control it shows, which cost
/// File Explorer a third of a second before each frame. Nothing is described
/// while the session has not asked for screen-reader access.
#[test]
fn windows_are_described_only_while_the_session_wants_screen_reader_access() {
    let session = super::Session::detached();
    let shown = [(0, "Example", true, (640, 480))];
    assert!(!session.needs_update(&shown, true));
    session.set_wanted(true);
    assert_eq!(session.enabled_changed(), Some(true));
    assert!(session.needs_update(&shown, false));
    session.update(vec![window(
        vec![control("Press me", "button", false)],
        true,
    )]);
    assert!(!session.needs_update(&shown, false));
}

#[test]
fn codec_protocol_and_access_denied_errors_keep_their_permanent_class() {
    let malformed = crate::dbus::Message::decode(&[0; 16]).unwrap_err();
    assert!(matches!(malformed, crate::dbus::Error::Protocol(_)));
    assert_eq!(super::io(malformed).kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        super::io(crate::dbus::Error::Remote {
            name: "org.freedesktop.DBus.Error.AccessDenied".into(),
            text: "not allowed".into(),
        })
        .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        super::io(crate::dbus::Error::Transport("offline".into())).kind(),
        std::io::ErrorKind::Other
    );
}

#[test]
fn application_socket_permission_failures_retry_but_named_access_denied_replies_stop() {
    use crate::test_harness::NeverBus;
    use std::{
        collections::VecDeque,
        io,
        os::unix::net::UnixStream,
        path::Path,
        sync::{mpsc, Arc, Mutex},
        time::Duration,
    };
    struct Script {
        answers: VecDeque<crate::dbus::Error>,
        events: Arc<Mutex<Vec<&'static str>>>,
        finished: mpsc::Sender<()>,
    }
    impl engine::Transport for Script {
        type Bus = NeverBus;
        fn connect(&mut self, _: &Path, _: Duration) -> io::Result<NeverBus> {
            self.events.lock().unwrap().push("connect");
            Err(super::io(
                self.answers
                    .pop_front()
                    .expect("no third connection after AccessDenied"),
            ))
        }
        fn interrupter(&self, _: &NeverBus) -> io::Result<UnixStream> {
            unreachable!()
        }
    }
    impl Drop for Script {
        fn drop(&mut self) {
            self.finished.send(()).unwrap();
        }
    }
    for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::InvalidInput] {
        let events = Arc::new(Mutex::new(Vec::new()));
        let (finished, ended) = mpsc::channel();
        let transport = Script {
            answers: VecDeque::from([
                crate::dbus::Error::Transport(
                    io::Error::new(kind, "socket connect failed").to_string(),
                ),
                crate::dbus::Error::Remote {
                    name: "org.freedesktop.DBus.Error.AccessDenied".into(),
                    text: "denied by the bus".into(),
                },
            ]),
            events: events.clone(),
            finished,
        };
        let observed = events.clone();
        let reported = events.clone();
        let session = engine::Session::start_with_recovery(
            "fixture",
            engine::Discovery::SessionBus("/session".into()),
            transport,
            Arc::new(|| {}),
            move |_, delay| {
                assert_eq!(delay, Duration::from_secs(5));
                observed.lock().unwrap().push("retry");
                Ok(true)
            },
            move || reported.lock().unwrap().push("reported"),
        );
        ended.recv().unwrap();
        drop(session);
        assert_eq!(
            *events.lock().unwrap(),
            ["connect", "reported", "retry", "connect"]
        );
    }
}

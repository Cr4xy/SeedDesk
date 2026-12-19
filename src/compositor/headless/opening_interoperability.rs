//! Public opening services through a launch's real private bus. Explorer's
//! side uses the authenticated application relay, as the file chooser tests do.
use super::bus_client::BusClient;
use super::launches::{HeadlessLaunch, StartedLaunch};
use super::private_bus::launch_terminal;
use super::*;
use crate::dbus::{Message, MessageKind, Value};
use serde_json::{json, Value as Json};
use std::os::unix::ffi::OsStringExt;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const REQUEST: &str = "org.freedesktop.portal.Request";

fn bus_call(session: &mut HeadlessSession, client: &mut BusClient, call: Message) -> Message {
    let serial = client.begin_call(call);
    let mut reply = None;
    session.wait_for("the opening service to answer", |_| {
        reply = client.poll_reply(serial);
        reply.is_some()
    });
    reply
        .expect("the wait observed a reply")
        .expect("the opening service accepted the call")
}

fn explorer(session: &mut HeadlessSession, before: usize) -> StartedLaunch {
    session.wait_for("the opening service to start Explorer", |session| {
        session.launches().len() > before
    });
    match &session.launches()[before..] {
        [HeadlessLaunch::Started(launch)] if launch.application_id == "file-explorer" => {
            launch.clone()
        }
        other => panic!("expected one Explorer delivery, received {other:?}"),
    }
}

fn ticket(launch: &StartedLaunch) -> String {
    launch
        .environment
        .get("SEEDDESK_DESKTOP_REQUEST")
        .and_then(|value| value.to_str())
        .expect("the launch carries its exact task ticket")
        .to_owned()
}

fn app_call(session: &mut HeadlessSession, launch: &StartedLaunch, request: Json) -> Json {
    let call = session.call_desktop_service_as(launch, &serde_json::to_vec(&request).unwrap());
    serde_json::from_slice(&session.answer(&call)).expect("the app service answered JSON")
}

#[test]
fn a_public_link_question_can_be_cancelled_or_withdrawn_without_launching_a_handler() {
    seeddesk_test_seal::seal_test!();
    let mut session = super::file_chooser::start();
    let terminal = launch_terminal(&mut session);
    let bus = session.private_bus_without_document_services(&terminal);
    let mut client = bus.client();
    client.subscribe(&format!(
        "type='signal',interface='{REQUEST}',member='Response'"
    ));

    for (handle, withdraw) in [("cancel_link", false), ("withdraw_link", true)] {
        let before = session.launches().len();
        let options = Value::Array {
            element: "{sv}".into(),
            items: vec![
                super::file_chooser::entry("handle_token", Value::Str(handle.into())),
                super::file_chooser::entry("ask", Value::Bool(true)),
            ],
        };
        let reply = bus_call(
            &mut session,
            &mut client,
            Message::call(
                PORTAL,
                PORTAL_PATH,
                "org.freedesktop.portal.OpenURI",
                "OpenURI",
            )
            .with_body(vec![
                Value::Str(String::new()),
                Value::Str("https://example.test/a%2Fb?q=exact#part".into()),
                options,
            ]),
        );
        assert_eq!(reply.kind, MessageKind::MethodReturn);
        let [Value::ObjectPath(path)] = reply.body.as_slice() else {
            panic!("the portal returned no request handle: {:?}", reply.body)
        };
        let launch = explorer(&mut session, before);
        let task = ticket(&launch);
        assert!(task.starts_with("resource-choice:"));
        let mut window = session.connect_launch(&launch);
        let slot = window.create_window(&mut session, "Resource choice", (720, 520), None);
        let claim = app_call(
            &mut session,
            &launch,
            json!({"service":"resource_choice","version":1,"ticket":task,"operation":{"operation":"claim"}}),
        );
        assert_eq!(claim["result"], "asked", "{claim}");
        assert_eq!(
            claim["question"]["resource"]["uri"],
            json!(b"https://example.test/a%2Fb?q=exact#part".to_vec())
        );

        if withdraw {
            bus_call(
                &mut session,
                &mut client,
                Message::call(PORTAL, path, REQUEST, "Close"),
            );
            session.wait_for("the withdrawn opening question to close", |session| {
                session.roundtrip(&mut window);
                window.state.windows[slot].close_requested
            });
            let late = app_call(
                &mut session,
                &launch,
                json!({"service":"resource_choice","version":1,"ticket":task,"operation":{"operation":"cancel"}}),
            );
            assert_eq!(
                late["result"], "unavailable",
                "a withdrawn task accepted a late answer: {late}"
            );
        } else {
            let cancelled = app_call(
                &mut session,
                &launch,
                json!({"service":"resource_choice","version":1,"ticket":task,"operation":{"operation":"cancel"}}),
            );
            assert_eq!(cancelled["result"], "cancelled", "{cancelled}");
            let mut response = None;
            session.wait_for("the public opening request to report cancellation", |_| {
                response = client
                    .take_signals(|signal| {
                        signal.path.as_deref() == Some(path) && signal.is(REQUEST, "Response")
                    })
                    .into_iter()
                    .next();
                response.is_some()
            });
            assert!(matches!(
                response.unwrap().body.first(),
                Some(Value::Uint32(1))
            ));
        }
        assert_eq!(
            session.launches().len(),
            before + 1,
            "cancelling a resource choice launched a handler"
        );
        window.close_window(&mut session, slot);
    }
}

#[test]
fn public_show_items_preserves_raw_filename_bytes_and_pins_the_delivery_to_its_explorer() {
    seeddesk_test_seal::seal_test!();
    let mut session = super::file_chooser::start();
    let folder = session.directory().join("reveal");
    fs::create_dir(&folder).unwrap();
    let path = folder.join(std::ffi::OsString::from_vec(b"raw-\xff%name".to_vec()));
    seeddesk_atomic_file::write(&path, b"fixture").unwrap();
    // The fixture's directory is ASCII; only the filename requires encoding.
    let uri = format!("file://{}/raw-%FF%25name", folder.to_str().unwrap());
    let terminal = launch_terminal(&mut session);
    let bus = session.private_bus_without_document_services(&terminal);
    let mut client = bus.client();
    let before = session.launches().len();
    let reply = bus_call(
        &mut session,
        &mut client,
        Message::call(
            "org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1",
            "ShowItems",
        )
        .with_body(vec![
            Value::Array {
                element: "s".into(),
                items: vec![Value::Str(uri)],
            },
            Value::Str(String::new()),
        ]),
    );
    assert_eq!(reply.kind, MessageKind::MethodReturn);
    assert!(reply.body.is_empty());
    let launch = explorer(&mut session, before);
    // Register the launch's holder, which retains its broker-authenticated
    // service context just as a running Explorer process does.
    let _explorer_bus = session.private_bus(&launch);
    let task = ticket(&launch);
    assert!(task.starts_with("file-manager-"));

    let foreign = app_call(
        &mut session,
        &terminal,
        json!({"service":"file_manager","version":1,"operation":"claim","ticket":task}),
    );
    assert_eq!(
        foreign["result"], "unavailable",
        "another launch claimed Explorer's delivery: {foreign}"
    );
    let claimed = app_call(
        &mut session,
        &launch,
        json!({"service":"file_manager","version":1,"operation":"claim","ticket":task}),
    );
    assert_eq!(claimed["result"], "intent", "{claimed}");
    assert_eq!(claimed["intent"]["kind"], "items");
    assert_eq!(
        claimed["intent"]["directory"],
        json!(folder.as_os_str().as_encoded_bytes())
    );
    assert_eq!(
        claimed["intent"]["selection"],
        json!([path.as_os_str().as_encoded_bytes()])
    );
    assert_eq!(claimed["intent"]["startup_id"], "");
    let ack = app_call(
        &mut session,
        &launch,
        json!({"service":"file_manager","version":1,"operation":"acknowledge","correlation":claimed["intent"]["correlation"]}),
    );
    assert_eq!(ack["result"], "finished", "{ack}");
    let duplicate = app_call(
        &mut session,
        &launch,
        json!({"service":"file_manager","version":1,"operation":"claim","ticket":task}),
    );
    assert_eq!(
        duplicate["result"], "unavailable",
        "the one-shot ticket was reused: {duplicate}"
    );
}

#[test]
fn a_public_open_directory_descriptor_produces_the_exact_reveal_intent() {
    seeddesk_test_seal::seal_test!();
    let mut session = super::file_chooser::start();
    let folder = session.directory().join("descriptor-reveal");
    fs::create_dir(&folder).unwrap();
    let path = folder.join(std::ffi::OsString::from_vec(b"named-\xff%file".to_vec()));
    seeddesk_atomic_file::write(&path, b"fixture").unwrap();
    let terminal = launch_terminal(&mut session);
    let bus = session.private_bus_without_document_services(&terminal);
    let mut client = bus.client();
    client.subscribe(&format!(
        "type='signal',interface='{REQUEST}',member='Response'"
    ));
    let mut call = Message::call(
        PORTAL,
        PORTAL_PATH,
        "org.freedesktop.portal.OpenURI",
        "OpenDirectory",
    );
    let descriptor = call
        .attach_unix_fd(fs::File::open(&path).unwrap().into())
        .unwrap();
    call.body = vec![
        Value::Str(String::new()),
        descriptor,
        Value::Array {
            element: "{sv}".into(),
            items: vec![super::file_chooser::entry(
                "handle_token",
                Value::Str("descriptor_reveal".into()),
            )],
        },
    ];
    let before = session.launches().len();
    let reply = bus_call(&mut session, &mut client, call);
    let [Value::ObjectPath(handle)] = reply.body.as_slice() else {
        panic!("OpenDirectory returned no request handle: {:?}", reply.body)
    };
    let launch = explorer(&mut session, before);
    let _explorer_bus = session.private_bus(&launch);
    let claimed = app_call(
        &mut session,
        &launch,
        json!({"service":"file_manager","version":1,"operation":"claim","ticket":ticket(&launch)}),
    );
    assert_eq!(claimed["result"], "intent", "{claimed}");
    assert_eq!(claimed["intent"]["kind"], "items");
    assert_eq!(
        claimed["intent"]["directory"],
        json!(folder.as_os_str().as_encoded_bytes())
    );
    assert_eq!(
        claimed["intent"]["selection"],
        json!([path.as_os_str().as_encoded_bytes()])
    );
    let mut response = None;
    session.wait_for("the descriptor reveal to report dispatch", |_| {
        response = client
            .take_signals(|signal| {
                signal.path.as_deref() == Some(handle) && signal.is(REQUEST, "Response")
            })
            .into_iter()
            .next();
        response.is_some()
    });
    assert!(matches!(
        response.unwrap().body.first(),
        Some(Value::Uint32(0))
    ));
    let ack = app_call(
        &mut session,
        &launch,
        json!({"service":"file_manager","version":1,"operation":"acknowledge","correlation":claimed["intent"]["correlation"]}),
    );
    assert_eq!(ack["result"], "finished", "{ack}");
}

//! Real portal discovery/refusal and standing-client continuity. Successful
//! mutation/activation is covered by generation manual-worker fixtures; this
//! lightweight bus deliberately supplies no executable or sandbox attestation.
use super::bus_client::BusClient;
use super::private_bus::{launch_terminal, start_with_a_terminal};
use super::*;
use crate::dbus::{Message, Value, PROPERTIES_INTERFACE};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const INTERFACE: &str = "org.freedesktop.portal.DynamicLauncher";

fn call(
    session: &mut HeadlessSession,
    client: &mut BusClient,
    message: Message,
) -> Result<Message> {
    let serial = client.begin_call(message);
    let mut answer = None;
    session.wait_for("the real DynamicLauncher portal reply", |_| {
        answer = client.poll_reply(serial);
        answer.is_some()
    });
    answer.unwrap()
}
fn property(session: &mut HeadlessSession, client: &mut BusClient, name: &str) -> Vec<Value> {
    call(
        session,
        client,
        Message::call(PORTAL, PATH, PROPERTIES_INTERFACE, "Get")
            .with_body(vec![Value::Str(INTERFACE.into()), Value::Str(name.into())]),
    )
    .unwrap()
    .body
}

#[test]
fn dynamic_launcher_v1_private_bus_refuses_silent_tokens_and_unbound_callers_across_reload() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_with_a_terminal();
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let bus_pid = bus.process_id();
    let mut client = bus.client();
    let mut wayland = session.connect_launch(&launch);
    wayland.create_window(&mut session, "Launcher caller continuity", (400, 300), None);
    let window = session.window_id("Launcher caller continuity");
    let before = session
        .runtime
        .wayland
        .windows
        .iter()
        .map(|w| (w.id, w.client_connection))
        .collect::<Vec<_>>();
    let generation = session.generation_process_id();
    for replacement in [false, true] {
        if replacement {
            let candidate = session.stage_generation(generations::Bundle {
                desktop: "launcher portal replacement",
                applications: "",
            });
            session.select_canonical(&candidate);
            session.press_reload();
            assert_ne!(session.generation_process_id(), generation);
        }
        assert_eq!(
            property(&mut session, &mut client, "version"),
            vec![Value::Variant(Box::new(Value::Uint32(1)))]
        );
        assert_eq!(
            property(&mut session, &mut client, "SupportedLauncherTypes"),
            vec![Value::Variant(Box::new(Value::Uint32(1)))]
        );
        let introspection = call(
            &mut session,
            &mut client,
            Message::call(
                PORTAL,
                PATH,
                "org.freedesktop.DBus.Introspectable",
                "Introspect",
            ),
        )
        .unwrap();
        let [Value::Str(xml)] = introspection.body.as_slice() else {
            panic!("portal introspection")
        };
        for method in [
            "PrepareInstall",
            "Install",
            "Uninstall",
            "GetDesktopEntry",
            "GetIcon",
            "Launch",
            "RequestInstallToken",
        ] {
            assert!(
                xml.contains(&format!("<method name=\"{method}\"")),
                "missing {method}"
            );
        }
        let before_launches = session.launches().len();
        let silent = call(
            &mut session,
            &mut client,
            Message::call(PORTAL, PATH, INTERFACE, "RequestInstallToken").with_body(vec![
                Value::Str("Untrusted application".into()),
                Value::Variant(Box::new(Value::Struct(vec![
                    Value::Str("bytes".into()),
                    Value::Variant(Box::new(Value::Bytes(vec![1, 2, 3]))),
                ]))),
                Value::Array {
                    element: "{sv}".into(),
                    items: Vec::new(),
                },
            ]),
        );
        assert!(silent
            .unwrap_err()
            .to_string()
            .contains("org.freedesktop.portal.Error.NotAllowed"));
        let foreign = call(
            &mut session,
            &mut client,
            Message::call(PORTAL, PATH, INTERFACE, "GetDesktopEntry").with_body(vec![Value::Str(
                "org.example.Other.launcher.desktop".into(),
            )]),
        );
        let error = foreign.unwrap_err().to_string();
        assert!(
            error.contains("org.freedesktop.portal.Error.NotAllowed"),
            "unbound caller refusal (replacement={replacement}): {error}"
        );
        assert_eq!(session.launches().len(), before_launches);
        session.roundtrip(&mut wayland);
        assert_eq!(session.window_id("Launcher caller continuity"), window);
        assert_eq!(
            session
                .runtime
                .wayland
                .windows
                .iter()
                .map(|w| (w.id, w.client_connection))
                .collect::<Vec<_>>(),
            before
        );
        assert_eq!(bus.process_id(), bus_pid);
    }
}

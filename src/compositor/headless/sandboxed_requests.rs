//! A sandboxed launch reaches the desktop's services only through a relay
//! the broker verified for it.
//!
//! The launch is a genuine one: its private bus runs the generation's relay
//! helper, which the broker verifies as that launch's relay
//! (`trusted_launchers.rs`), beside a client program that asks the desktop
//! directly. The launch is then recorded as sandboxed
//! (`HeadlessSession::confine_launch`). A helper speaking for the program
//! before the broker verified it is refused; the verified relay is admitted,
//! and so is a helper outside the sandbox asking for itself. A process inside
//! a sandbox reaches no desktop socket at all, while the services its bus
//! starts outside the sandbox keep the endpoints they need.

use super::bus_client::BusClient;
use super::trusted_launchers::{TrustedLauncher, UNREGISTERED_PROBE};
use super::*;
use crate::dbus::{Message, Value};
use crate::desktop_protocol::NetworkCapability;

/// How many requests the broker refused for coming from a sandboxed launch
/// without a verified relay.
fn refusals(session: &HeadlessSession) -> usize {
    session
        .logged("desktop_service_request_refused")
        .iter()
        .filter(|line| line["reason"] == serde_json::json!("sandboxed_without_verified_relay"))
        .count()
}

fn answered(session: &mut HeadlessSession, launcher: &mut TrustedLauncher, serial: u32) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        session.wait_for("the fixture's call to come back", |_| {
            launcher.client().poll_reply(serial).is_some()
        });
    }));
    if let Err(panic) = outcome {
        eprintln!(
            "refused while waiting: {:?}",
            session.logged("desktop_service_request_refused")
        );
        std::panic::resume_unwind(panic);
    }
}

fn desktop_answer(
    session: &mut HeadlessSession,
    launcher: &mut TrustedLauncher,
    serial: u32,
) -> serde_json::Value {
    let mut reply = None;
    session.wait_for("the verified launch's desktop reply", |_| {
        reply = launcher.client().poll_reply(serial);
        reply.is_some()
    });
    let answer = reply.unwrap().unwrap();
    let [Value::Bytes(bytes)] = answer.body.as_slice() else {
        panic!("expected a service packet");
    };
    serde_json::from_slice(bytes).unwrap()
}

#[test]
fn a_sandboxed_launch_reaches_the_desktop_only_through_its_verified_relay() {
    seeddesk_test_seal::seal_test!();
    let application_id = "settings";
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 800, 600)])
            .application(launches::StandIn::settings())
            .power_services()
            .capture_logs(),
    );
    // Only an active login can reveal windows. The broker publishes
    // session_active when it polls the login's power services.
    session.wait_for("the active login", |session| {
        session.runtime.wayland.desktop_power.session_active
    });
    let parameters = session.runtime.application_registry.applications[application_id]
        .spec
        .arguments
        .iter()
        .filter_map(|value| match value {
            crate::desktop_protocol::ApplicationValue::LaunchParameter { name, .. } => {
                Some((name.clone(), b"/tmp/probe".to_vec()))
            }
            _ => None,
        })
        .collect();
    let launch = session.launch_service_application(application_id, parameters);
    let mut launcher = session.trusted_launcher(&launch);
    session.confine_launch(&launch);

    // A helper of the launch that speaks for the program before the broker
    // verified it as the launch's relay: refused.
    let unverified = br#"{"service":"headless-sandboxed-unverified"}"#;
    let serial = launcher.client().begin_call(
        Message::call(
            UNREGISTERED_PROBE,
            "/org/seeddesk/HeadlessRelay",
            UNREGISTERED_PROBE,
            "Call",
        )
        .with_body(vec![Value::Bytes(unverified.to_vec())]),
    );
    answered(&mut session, &mut launcher, serial);
    assert_eq!(refusals(&session), 1, "an unverified relay is refused");

    session.take_service_authentication();
    let relayed = br#"{"service":"headless-sandboxed-relayed"}"#;
    let serial = launcher.begin_probe(relayed);
    answered(&mut session, &mut launcher, serial);
    let observed = session
        .take_service_authentication()
        .into_iter()
        .find(|entry| entry.body == relayed)
        .expect("the relayed request reached the broker's admission");
    assert!(observed.authenticated_relay, "{observed:?}");
    assert_eq!(refusals(&session), 1, "the verified relay is admitted");

    // The relay authenticates the caller, but permission comes only from
    // the launch. Inspect alone reveals the window but cannot run its
    // command. Control alone runs the same command and gets its real reply.
    let mut provider = session.connect();
    let surface = provider.create_window(&mut session, "Editor", (320, 240), None);
    let window = session.window_id("Editor");
    provider.offer_app_calls(&mut session, surface);
    let invoke = serde_json::json!({"call":"command","command":14});
    let request = serde_json::json!({
        "service":"desktop_access","version":1,"operation":"invoke",
        "window":window,"invoke":invoke
    })
    .to_string();
    let windows = br#"{"service":"desktop_access","version":1,"operation":"windows"}"#;
    for (inspect, control) in [(false, false), (true, false), (false, true)] {
        let child = session
            .runtime
            .application_children
            .iter_mut()
            .find(|child| {
                child.instance
                    == DesktopApplicationInstance::Launch {
                        serial: launch.serial,
                    }
            })
            .unwrap();
        let sandbox = child.sandbox.as_mut().unwrap();
        sandbox.inspect_desktop = inspect;
        sandbox.control_desktop = control;
        let serial = launcher.begin_probe(windows);
        let packet = desktop_answer(&mut session, &mut launcher, serial);
        if inspect {
            assert!(
                packet["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["window"] == window),
                "{packet}"
            );
        } else {
            assert_eq!(packet["result"], "refused", "{packet}");
        }

        let serial = launcher.begin_probe(request.as_bytes());
        if control {
            session.wait_for("the authorized app call or its refusal", |session| {
                if let Some(answer) = launcher.client().poll_reply(serial) {
                    panic!(
                        "the broker answered before the window: {:?}",
                        answer.unwrap().body
                    );
                }
                session.runtime.wayland.app_call_deadline().is_some()
            });
            let calls = provider.app_calls(&mut session, surface);
            assert_eq!(calls.len(), 1);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&calls[0].1).unwrap(),
                invoke
            );
            let mut reply = seeddesk_ui::app_calls::Reply::done(serde_json::Value::Null);
            reply.message = "Command 14 ran.".into();
            provider.answer_app_call(
                &mut session,
                surface,
                calls[0].0,
                &serde_json::to_string(&reply).unwrap(),
                None,
            );
            let packet = desktop_answer(&mut session, &mut launcher, serial);
            assert_eq!(
                packet["reply"],
                serde_json::to_value(reply).unwrap(),
                "{packet}"
            );
        } else {
            let packet = desktop_answer(&mut session, &mut launcher, serial);
            assert_eq!(packet["result"], "refused", "{packet}");
            assert!(provider.app_calls(&mut session, surface).is_empty());
        }
    }

    // A process of the launch outside its sandbox asking for itself, as the
    // launch's own helpers do: admitted too.
    let direct = br#"{"service":"headless-sandboxed-direct"}"#;
    let serial = launcher.begin_direct(direct);
    answered(&mut session, &mut launcher, serial);
    assert_eq!(refusals(&session), 1, "a helper's own request is admitted");

    // Verified relays and direct helpers share the launch's network policy (no links offline,
    // declared domains only), except Control Desktop apps which are unrestricted because they can
    // already send via other apps.
    let link = |uri: &str| {
        serde_json::json!({
            "service": "resource_open", "version": 1,
            "handle": "/org/freedesktop/portal/desktop/request/1_1/offline",
            "operation": {
                "operation": "prepare",
                "resource": {"kind": "uri", "uri": uri.as_bytes()},
                "mime_type": "x-scheme-handler/https",
                "default": null, "ask": false, "writable": false, "reveal": false,
                "activation_token": null
            }
        })
        .to_string()
    };
    const OFFLINE: &str = "This app was approved without internet access, so SeedDesk does not let it open links, hand files to other programs, start emails or control the keyboard and pointer.";
    const DOMAINS: &str =
        "This app may reach only the websites it declared, so SeedDesk opened nothing else.";
    // Showing an item in its folder hands nothing to another program and is
    // never refused for its network.
    let reveal = serde_json::json!({
        "service": "resource_open", "version": 1,
        "handle": "/org/freedesktop/portal/desktop/request/1_1/reveal",
        "operation": {
            "operation": "prepare",
            "resource": {"kind": "file", "path": b"/tmp/ledger.txt", "directory": false},
            "mime_type": "text/plain",
            "default": null, "ask": false, "writable": false, "reveal": true,
            "activation_token": null
        }
    })
    .to_string();
    for (network, control, uri, refusal) in [
        (
            NetworkCapability::None,
            false,
            "https://example.test/",
            Some(OFFLINE),
        ),
        (
            NetworkCapability::Domains {
                domains: vec!["example.test".to_owned()],
            },
            false,
            "https://elsewhere.test/",
            Some(DOMAINS),
        ),
        (
            NetworkCapability::Domains {
                domains: vec!["example.test".to_owned()],
            },
            false,
            "https://example.test/",
            None,
        ),
        (NetworkCapability::None, true, "https://example.test/", None),
        (
            NetworkCapability::Internet,
            false,
            "https://example.test/",
            None,
        ),
    ] {
        let child = session
            .runtime
            .application_children
            .iter_mut()
            .find(|child| {
                child.instance
                    == DesktopApplicationInstance::Launch {
                        serial: launch.serial,
                    }
            })
            .unwrap();
        let sandbox = child.sandbox.as_mut().unwrap();
        sandbox.network = network.clone();
        sandbox.control_desktop = control;
        let serial = launcher.begin_probe(reveal.as_bytes());
        let packet = desktop_answer(&mut session, &mut launcher, serial);
        assert!(
            packet["reason"] != OFFLINE && packet["reason"] != DOMAINS,
            "{network:?}: {packet}"
        );
        for relayed in [true, false] {
            let body = link(uri);
            let serial = if relayed {
                launcher.begin_probe(body.as_bytes())
            } else {
                launcher.begin_direct(body.as_bytes())
            };
            let packet = desktop_answer(&mut session, &mut launcher, serial);
            let reason = packet["reason"].as_str();
            match refusal {
                Some(refusal) => assert_eq!(
                    reason,
                    Some(refusal),
                    "{network:?} {uri} relayed={relayed}: {packet}"
                ),
                None => assert!(
                    reason != Some(OFFLINE) && reason != Some(DOMAINS),
                    "{network:?} control={control} {uri} relayed={relayed}: {packet}"
                ),
            }
        }
    }
}

#[test]
fn a_sandboxed_app_whose_network_failed_is_reported_with_the_reason() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .application(launches::StandIn::seedterm())
            .capture_logs(),
    );
    let launch = super::private_bus::launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    session.confine_launch(&launch);
    let runtime = session
        .runtime
        .application_children
        .iter()
        .find(|child| {
            child.instance
                == DesktopApplicationInstance::Launch {
                    serial: launch.serial,
                }
        })
        .expect("the launch is running")
        .runtime_directory
        .clone();
    // What the holder records when pasta refuses, before it ends the launch.
    let private = seeddesk_core::app_sandbox_launch::private_directory(&runtime)
        .expect("a private folder beside the runtime folder");
    std::fs::create_dir_all(&private).unwrap();
    seeddesk_core::app_sandbox_launch::write_network_failure(
        &private,
        "Failed to open() /dev/net/tun: No such file or directory",
    )
    .unwrap();
    // SAFETY: the bus daemon is this launch's process, started by the fixture.
    assert_eq!(unsafe { libc::kill(bus.process_id(), libc::SIGKILL) }, 0);
    session.wait_for("the plain notice for the failed connection", |session| {
        session.generation_state()["notifications"]["items"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    });
    let state = session.generation_state();
    let body = state["notifications"]["items"][0]["notification"]["body"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        body.ends_with(
            "could not open. Its internet connection could not be set up, so SeedDesk did not start it. The network tool said: Failed to open() /dev/net/tun: No such file or directory"
        ),
        "{body}"
    );
    assert_eq!(session.logged("application_network_unavailable").len(), 1);
}

/// Calls `call` on a program's bus and answers with its reply's body. The
/// services the call reaches may need the broker's loop, so the session turns
/// while the call is out.
fn answer(session: &mut HeadlessSession, program: &mut BusClient, call: Message) -> Vec<Value> {
    let member = call.member.clone().unwrap_or_default();
    let serial = program.begin_call(call);
    let mut reply = None;
    session.wait_for(&format!("the answer to {member}"), |_| {
        reply = program.poll_reply(serial);
        reply.is_some()
    });
    reply
        .expect("the reply that ended the wait")
        .unwrap_or_else(|error| panic!("{member} failed: {error:#}"))
        .body
}

/// Bus-activated services run outside the sandbox and refuse to start unless handed the broker
/// endpoint from the session layout. They inherit the launch holder's credentials so the session
/// manager starts and ScreenSaver cookies attribute to the launch.
#[test]
fn a_sandboxed_launchs_bus_starts_its_session_manager_and_holds_its_idle_inhibitor() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 800, 600)])
            .application(launches::StandIn::seedterm()),
    );
    let launch = super::private_bus::launch_terminal(&mut session);
    let bus = session.sandboxed_private_bus(&launch);
    let mut program = bus.client();

    let started = answer(
        &mut session,
        &mut program,
        Message::call(
            crate::dbus::BUS_SERVICE,
            crate::dbus::BUS_PATH,
            crate::dbus::BUS_INTERFACE,
            "StartServiceByName",
        )
        .with_body(vec![
            Value::Str("org.gnome.SessionManager".to_owned()),
            Value::Uint32(0),
        ]),
    );
    assert!(
        matches!(started.as_slice(), [Value::Uint32(1 | 2)]),
        "the session manager did not start: {started:?}"
    );

    let reply = answer(
        &mut session,
        &mut program,
        Message::call(
            "org.freedesktop.ScreenSaver",
            "/org/freedesktop/ScreenSaver",
            "org.freedesktop.ScreenSaver",
            "Inhibit",
        )
        .with_body(vec![
            Value::Str("sandboxed program".to_owned()),
            Value::Str("a video is playing".to_owned()),
        ]),
    );
    assert!(
        matches!(reply.as_slice(), [Value::Uint32(_)]),
        "Inhibit answered no cookie: {reply:?}"
    );
    assert_eq!(
        session
            .runtime
            .wayland
            .dbus_idle_inhibitors
            .iter()
            .map(|inhibitor| (inhibitor.application_id.clone(), inhibitor.count))
            .collect::<Vec<_>>(),
        [(Some(launch.application_id.clone()), 1)],
        "the broker does not hold the sandboxed launch's request"
    );
}

//! Dictation's authority, end to end on a headless session: Settings turns
//! dictation on, the desktop starts the dictation helper in the background,
//! and the helper's words reach the field the person was typing in only
//! through the desktop, as text.
//!
//! The helper here is the launch the desktop started, making the requests
//! the real helper makes through the authenticated service relay. It is
//! shown none of the protocols that read or send keys, its connection is
//! sent no key, its control characters never become keys, another program
//! cannot speak for it, and turning dictation off makes it inert.

use super::input_method::{keyboard as service, open_settings, TextField, TextInputEvent};
use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::private_bus::launch_terminal;
use super::probe::*;
use super::*;
use serde_json::{json, Value};

const DICTATION: &str = "dictation";
const H: u32 = 35;
const INPUT_METHOD_GLOBAL: &str = "zwp_input_method_manager_v2";
const VIRTUAL_KEYBOARD_GLOBAL: &str = "zwp_virtual_keyboard_manager_v1";

fn settings_body(enabled: bool) -> Value {
    json!({"operation": "set", "service": "dictation", "version": 1,
           "enabled": enabled, "model": "balanced", "language": "en"})
}

fn helper_body(operation: Value) -> Vec<u8> {
    let mut body = json!({"service": "dictation", "version": 1});
    body.as_object_mut()
        .expect("an object")
        .extend(operation.as_object().expect("an object").clone());
    serde_json::to_vec(&body).expect("a request")
}

fn ask(session: &mut HeadlessSession, launch: &StartedLaunch, operation: Value) -> Value {
    let call = session.call_desktop_service_as(launch, &helper_body(operation));
    session.answer_json(&call)
}

fn told(session: &mut HeadlessSession, watch: &ServiceCall) -> Value {
    session.answer_json(watch)
}

fn pressed(probe: &Probe, key: u32) -> bool {
    probe.has_key(key, true)
}

fn keys_received(probe: &Probe) -> usize {
    probe
        .state
        .events
        .iter()
        .filter(|event| matches!(event, ProbeEvent::Key { .. }))
        .count()
}

fn commits(program: &Probe) -> Vec<String> {
    program
        .state
        .input_method
        .text_input
        .iter()
        .filter_map(|event| match event {
            TextInputEvent::Commit(Some(text)) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn dictation_types_only_text_into_the_field_and_only_while_turned_on() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::settings())
            .application(StandIn::repository(DICTATION, "Dictation", (480, 320)).windowless()),
    );

    let control = open_settings(&mut session);
    let before = session.launches().len();
    let reply = service(&mut session, &control, settings_body(true));
    assert_eq!(reply["enabled"], true, "{reply}");
    // A repository app's launch reaches the ledger once its executable has
    // been prepared, which the broker does off its loop.
    session.wait_for("the dictation helper's launch", |session| {
        session.launches().len() > before
    });
    let helper = match &session.launches()[before..] {
        [HeadlessLaunch::Started(launch)] if launch.application_id == DICTATION => launch.clone(),
        other => panic!("the desktop did not start the dictation helper once: {other:?}"),
    };
    assert_eq!(
        helper.activation_source,
        LaunchActivationSource::Background,
        "the helper opens no window and is owed no focus"
    );

    // It is shown nothing that reads or sends keys.
    let mut helper_probe = session.connect_launch(&helper);
    assert!(
        !helper_probe.advertises(INPUT_METHOD_GLOBAL)
            && !helper_probe.advertises(VIRTUAL_KEYBOARD_GLOBAL),
        "the dictation helper was shown the keyboard"
    );

    let watch =
        session.call_desktop_service_as(&helper, &helper_body(json!({"operation": "watch"})));
    assert_eq!(
        told(&mut session, &watch),
        json!({"event": "run", "model": "balanced"})
    );
    let noted = ask(
        &mut session,
        &helper,
        json!({"operation": "model", "model": {"state": "ready"}}),
    );
    assert_eq!(noted["result"], "noted", "{noted}");

    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    program.create_window(&mut session, "SeedTerm", (940, 620), None);
    session.roundtrip(&mut program);
    let field = TextField::new(&program);
    session.roundtrip(&mut program);
    field.enable(&mut session, &mut program, (100, 200));

    session.key(keys::LEFT_META, true);
    session.key(H, true);
    let listen = told(&mut session, &watch);
    assert_eq!(listen["event"], "listen", "{listen}");
    assert_eq!(listen["language"], "en");
    let dictating = listen["session"].clone();

    session.key(keys::LEFT_META, false);
    session.tap(keys::A);
    session.roundtrip(&mut program);
    session.roundtrip(&mut helper_probe);
    assert!(pressed(&program, keys::A), "the program kept its keys");
    assert!(
        !pressed(&program, H),
        "the program was typed the shortcut's H"
    );
    assert_eq!(keys_received(&helper_probe), 0, "the helper was sent a key");

    session.key(H, false);
    assert_eq!(
        told(&mut session, &watch),
        json!({"event": "stop", "session": dictating})
    );

    let forged = ask(
        &mut session,
        &terminal,
        json!({"operation": "heard", "session": dictating, "text": "forged"}),
    );
    assert_ne!(forged["result"], "typed", "{forged}");

    // The helper's words arrive as one commit of characters: its line break
    // and Backspace never become keys.
    let keys_before = keys_received(&program);
    let typed = ask(
        &mut session,
        &helper,
        json!({"operation": "heard", "session": dictating, "text": " Hello\nworld\u{8}\u{1b}"}),
    );
    assert_eq!(typed["result"], "typed", "{typed}");
    session.roundtrip(&mut program);
    assert_eq!(commits(&program), ["Hello world"]);
    assert_eq!(keys_received(&program), keys_before, "dictation sent keys");

    let again = ask(
        &mut session,
        &helper,
        json!({"operation": "heard", "session": dictating, "text": "again"}),
    );
    assert_eq!(again["result"], "refused", "{again}");

    let reply = service(&mut session, &control, settings_body(false));
    assert_eq!(reply["enabled"], false);
    assert_eq!(
        told(&mut session, &watch),
        json!({"event": "quit", "remove": false})
    );
    let late = ask(
        &mut session,
        &helper,
        json!({"operation": "heard", "session": dictating, "text": "too late"}),
    );
    assert_eq!(late["result"], "refused", "{late}");
    let launches = session.launches().len();
    session.chord(&[keys::LEFT_META], H);
    session.roundtrip(&mut program);
    assert_eq!(commits(&program), ["Hello world"], "nothing more was typed");
    assert_eq!(
        session.launches().len(),
        launches,
        "nothing is started while dictation is off"
    );
}

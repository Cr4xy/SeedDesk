//! Private admission accounting crosses the real broker/generation protocol.
//! File effects belong to the independent disposable filesystem fixtures.
use super::generations::Bundle;
use super::private_bus::launch_terminal;
use super::*;
use serde_json::{json, Value};

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .application(launches::StandIn::seedterm())
            .capture_logs(),
    )
}

fn call(
    session: &mut HeadlessSession,
    launch: &launches::StartedLaunch,
    operation: Value,
    delegated: bool,
) -> ServiceCall {
    session.call_desktop_service_as_with_resources(
        launch,
        &serde_json::to_vec(&json!({"service":"trash","version":1,"operation":operation})).unwrap(),
        delegated.then(std::process::id),
        None,
    )
}

fn answer(session: &mut HeadlessSession, call: &ServiceCall) -> Value {
    serde_json::from_slice(&session.answer(call)).unwrap()
}

fn leases(session: &mut HeadlessSession) -> usize {
    session.generation_state()["portal_trash"]["leases"]
        .as_array()
        .unwrap()
        .len()
}

fn stage_old_schema_peer(session: &HeadlessSession) -> String {
    // Keep preflight/API/build matching so Hello reaches the schema check rather than failing
    // preflight.
    let mut manifest = session.runtime.wayland.desktop.manifest.clone();
    manifest.state_schema -= 1;
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\"'\"'"));
    let handshake = serde_json::to_string(&crate::desktop_protocol::WireResponse::Hello {
        manifest: manifest.clone(),
    })
    .unwrap();
    let script = format!(
        r#"#!/bin/sh
case "$1" in
    --seeddesk-desktop-contract-key) printf '%s\n' {}; exit 0 ;;
    --seeddesk-build-id) printf '%s\n' {}; exit 0 ;;
    --seeddesk-manifest) printf '%s\n' {}; exit 0 ;;
esac
IFS= read -r ignored || exit 1
trace="$HOME/trash-schema-fixture.log"
{{ if test -f "$trace"; then cat "$trace"; fi; printf 'hello\n'; }} > "$trace.next"
mv "$trace.next" "$trace"
printf '%s\n' {}
if IFS= read -r unexpected; then
    {{ cat "$trace"; printf 'restore\n'; }} > "$trace.next"
    mv "$trace.next" "$trace"
fi
exit 0
"#,
        quote(&manifest.contract_key.to_string()),
        quote(&manifest.build_id),
        quote(&serde_json::to_string(&manifest).unwrap()),
        quote(&handshake)
    );
    let program = session.directory().join("old-trash-schema-peer");
    seeddesk_atomic_file::write(&program, script.as_bytes()).unwrap();
    session
        .stage_program_as_generation(program.to_str().expect("the harness fixture root is UTF-8"))
}

#[test]
fn a_lost_trash_admission_reply_drains_without_releasing_unsettled_work_on_eof() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = launch_terminal(&mut session);
    let missing_origin = call(
        &mut session,
        &launch,
        json!({"kind":"begin","operation":1}),
        false,
    );
    assert_eq!(answer(&mut session, &missing_origin)["outcome"], "refused");
    let watch = call(
        &mut session,
        &launch,
        json!({"kind":"begin","operation":1}),
        true,
    );
    // Drop watch before receiving Begun to simulate loss after admission but before token receipt.
    assert_eq!(leases(&mut session), 1);
    crate::desktop_service::shutdown_call(&watch.caller);
    drop(watch);
    session.settle();
    assert_eq!(leases(&mut session), 1);
    assert_eq!(
        session.generation_state()["portal_trash"]["leases"][0]["closed"],
        true
    );
    let drained = call(
        &mut session,
        &launch,
        json!({"kind":"finish_unbegun","operation":1}),
        false,
    );
    assert_eq!(answer(&mut session, &drained)["outcome"], "finished");
    assert_eq!(leases(&mut session), 0);
    assert_eq!(session.clock().elapsed(), Duration::ZERO);
}

#[test]
fn trash_worker_admission_and_clients_survive_accepted_and_rejected_reloads() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = launch_terminal(&mut session);
    let mut program = session.connect_launch(&launch);
    let window = program.create_window(&mut session, "Trash caller", (450, 300), None);
    let id = session.window_id("Trash caller");
    let connection = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|w| w.id == id)
        .unwrap()
        .client_connection;
    let mut watches = Vec::new();
    let mut tokens = Vec::new();
    for operation in 1..=8 {
        let watch = call(
            &mut session,
            &launch,
            json!({"kind":"begin","operation":operation}),
            true,
        );
        let value = answer(&mut session, &watch);
        assert_eq!(value["outcome"], "begun");
        tokens.push(value["lease"].as_u64().unwrap());
        watches.push(watch);
    }
    let refused = call(
        &mut session,
        &launch,
        json!({"kind":"begin","operation":9}),
        true,
    );
    assert_eq!(answer(&mut session, &refused)["reason"], "limit");
    let commit = call(
        &mut session,
        &launch,
        json!({"kind":"commit","lease":tokens[0]}),
        true,
    );
    assert_eq!(answer(&mut session, &commit)["outcome"], "accepted");
    let candidate = session.stage_generation(Bundle {
        desktop: "Trash admission replacement",
        applications: "",
    });
    session.select_canonical(&candidate);
    let previous = session.generation_process_id();
    session.press_reload();
    assert_ne!(session.generation_process_id(), previous);
    assert_eq!(leases(&mut session), 8);
    let old_schema = stage_old_schema_peer(&session);
    session.select_canonical(&old_schema);
    let previous = session.generation_process_id();
    session.press_reload();
    assert_eq!(session.generation_process_id(), previous);
    assert_eq!(leases(&mut session), 8);
    assert_eq!(
        fs::read(session.directory().join("home/trash-schema-fixture.log")).unwrap(),
        b"hello\n",
        "the old schema peer must be refused before any opaque state reaches it"
    );
    let previous = session.generation_process_id();
    session.write_canonical_reference("invalid-trash-replacement\n");
    session.press_reload();
    assert_eq!(session.generation_process_id(), previous);
    assert_eq!(leases(&mut session), 8);
    let retry = call(
        &mut session,
        &launch,
        json!({"kind":"commit","lease":tokens[0]}),
        true,
    );
    assert_eq!(answer(&mut session, &retry)["reason"], "invalid_state");
    for (index, token) in tokens.into_iter().enumerate() {
        let completion = if index == 0 { "moved" } else { "not_moved" };
        let finish = call(
            &mut session,
            &launch,
            json!({"kind":"finish","lease":token,"completion":completion,"notice":null}),
            false,
        );
        assert_eq!(answer(&mut session, &finish)["outcome"], "finished");
    }
    assert_eq!(leases(&mut session), 0);
    assert_eq!(
        session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|w| w.id == id)
            .unwrap()
            .client_connection,
        connection
    );
    session.roundtrip(&mut program);
    assert!(!program.state.windows[window].close_requested);
    assert_eq!(session.clock().elapsed(), Duration::ZERO);
    drop(watches);
}

//! What a headless session does with the launches it is asked for: a launch
//! of a declared application is decided by the product's own launch path and
//! recorded where its process would have started, and the program connected
//! as that launch arrives as it; a launch of anything else is refused as the
//! product refuses it, recorded, and the session carries on.

use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::probe::*;
use super::*;
use crate::desktop_protocol::{LaunchActivationSource, LaunchActivationTarget};

/// Super+A, which opens the Mutator from the generation's own registry.
const MUTATOR_KEY: u32 = 30;

fn started(session: &HeadlessSession) -> Vec<StartedLaunch> {
    session
        .launches()
        .iter()
        .filter_map(HeadlessLaunch::started)
        .cloned()
        .collect()
}

#[test]
fn a_declared_launch_is_recorded_and_its_program_arrives_as_that_launch() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .application(StandIn::seedterm())
            .application(StandIn::repository("notepad", "Notepad", (700, 500)))
            .application(StandIn::generation("mutator")),
    );
    let display = session.layout()[0];
    session.move_pointer(middle(display));
    session.chord(&[keys::LEFT_META], keys::Q);
    let launches = started(&session);
    assert_eq!(
        launches.len(),
        1,
        "Super+Q asked for {:?}",
        session.launches()
    );
    let launch = launches[0].clone();
    assert_eq!(launch.application_id, "seedterm");
    assert!(
        launch.x_server,
        "the terminal was not given an X server of its own"
    );
    assert!(launch.desktop_initiated);
    assert_eq!(launch.activation_source, LaunchActivationSource::Desktop);
    assert_eq!(
        launch.activation_target,
        LaunchActivationTarget::RegisteredApplication
    );
    let token = launch
        .activation_token
        .clone()
        .expect("the desktop's own launch carries its intent to bring the window forward");
    assert!(
        launch.rectangle.x >= display.x
            && launch.rectangle.x + launch.rectangle.width <= display.x + display.width,
        "the terminal was not placed on the display: {:?}",
        launch.rectangle
    );

    let mut terminal = session.connect_launch(&launch);
    let window = terminal.create_window(&mut session, "SeedTerm", (940, 620), None);
    let id = session.window_id("SeedTerm");
    let record = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == id)
        .expect("the launched window is the desktop's");
    assert_eq!(record.application.as_deref(), Some("seedterm"));
    assert_eq!(
        record.application_instance,
        Some(DesktopApplicationInstance::Launch {
            serial: launch.serial
        })
    );
    assert_eq!(record.launch_context, launch.launch_context);
    assert_eq!(
        record.arrival,
        WindowArrival::Launched,
        "the window did not arrive as the launch the desktop asked for"
    );
    terminal.activate(&mut session, window, &token);
    session.roundtrip(&mut terminal);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(id),
        "the launched window did not take the keyboard with its launch's token"
    );
    assert!(session.in_front(id));

    // The Mutator, declared from the generation's own registry, is a launch
    // of it too, with no X server of its own.
    session.chord(&[keys::LEFT_META], MUTATOR_KEY);
    assert_eq!(
        started(&session)
            .iter()
            .map(|launch| (launch.application_id.as_str(), launch.x_server))
            .collect::<Vec<_>>(),
        [("seedterm", true), ("mutator", false)],
        "the declared Mutator was not launched: {:?}",
        session.launches()
    );
    assert!(
        !session
            .launches()
            .iter()
            .any(|launch| matches!(launch, HeadlessLaunch::Refused { .. })),
        "a declared launch was refused: {:?}",
        session.launches()
    );
}

#[test]
fn a_launch_of_an_application_nobody_declared_is_refused_and_the_session_carries_on() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    session.move_pointer(middle(session.layout()[0]));
    session.chord(&[keys::LEFT_META], MUTATOR_KEY);
    match session.launches() {
        [HeadlessLaunch::Refused {
            application_id,
            reason,
        }] => {
            assert_eq!(application_id, "mutator");
            assert!(
                reason.contains("undeclared application"),
                "the refusal is not the product's: {reason}"
            );
        }
        other => panic!("the undeclared launch was not refused: {other:?}"),
    }
    assert!(
        session.broker_running(),
        "a refused launch ended the session"
    );
    session.wait_for(
        "the undeclared application's plain failure notice",
        |session| {
            session.generation_state()["notifications"]["items"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        },
    );
    let state = session.generation_state();
    let body = state["notifications"]["items"][0]["notification"]["body"]
        .as_str()
        .unwrap();
    assert_eq!(
        body,
        "The application could not open. SeedDesk does not know this application."
    );
    session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
}

#[test]
fn a_declared_launch_failure_is_visible_with_do_not_disturb_and_keeps_the_desktop_alive() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::new(&[VirtualDisplay::new("Virtual-1",1280,800)])
        .application(StandIn::seedterm()).store(br#"{"schema":2,"displays":[],"generation":{"hidden_bars":[],"do_not_disturb":true}}"#.to_vec()));
    let mut client = session.connect();
    let window = client.create_window(&mut session, "Existing work", (300, 200), None);
    let id = session.window_id("Existing work");
    let rectangle = session.client_rectangle(id);
    session.click(middle(rectangle));
    session.roundtrip(&mut client);
    session
        .runtime
        .launch_stub
        .as_mut()
        .unwrap()
        .failures
        .insert(
            "seedterm".into(),
            "The program could not be started.".into(),
        );
    session.chord(&[keys::LEFT_META], keys::Q);
    session.wait_for("the correlated launch failure notice", |s| {
        s.generation_state()["notifications"]["items"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    });
    assert!(session.broker_running());
    assert_eq!(session.window_id("Existing work"), id);
    client.draw(&mut session, window);
    assert!(session
        .runtime
        .wayland
        .windows
        .iter()
        .any(|record| record.id == id && record.shell.alive()));
    let state = session.generation_state();
    assert!(state["launches"]["waiting"].as_array().unwrap().is_empty());
    assert!(state["launches"]["hold"].is_null());
    let notices = state["notifications"]["items"].as_array().unwrap();
    assert_eq!(notices.len(), 1);
    let notice = &notices[0]["notification"];
    assert!(notice["body"].as_str().unwrap().contains("SeedTerm"));
    assert!(notice["body"]
        .as_str()
        .unwrap()
        .contains("SeedDesk could not start it."));
    assert_eq!(
        state["notifications"]["popups"].as_array().unwrap().len(),
        1,
        "direct failure answers the person's press even under DND"
    );
    assert!(session
        .ui_inventory()
        .sources
        .iter()
        .flat_map(|source| &source.nodes)
        .any(|node| node.label == "Notification popup"));
    // A second press remains serviceable after the failed start.
    session.chord(&[keys::LEFT_META], keys::Q);
    assert!(session
        .launches()
        .iter()
        .any(|launch| launch.started().is_some()));
}

#[test]
fn a_late_launch_failure_retires_only_its_own_opening_frame() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .application(StandIn::seedterm()),
    );
    session.chord(&[keys::LEFT_META], keys::Q);
    session.chord(&[keys::LEFT_META], keys::Q);
    let before = session.generation_state();
    let pending = before["launches"]["waiting"].as_array().unwrap();
    assert_eq!(pending.len(), 2);
    let failed = pending[0]["context"].as_u64().unwrap();
    let surviving = pending[1]["context"].as_u64().unwrap();
    let (sender, _) = session
        .hold_launch_completion(None, move |runtime, ()| {
            runtime.report_application_launch_failure(
                "seedterm",
                failed,
                None,
                &anyhow!("The program could not be started."),
            )
        })
        .unwrap();
    sender
        .send((BrokerLaunchSlot::claim().unwrap(), ()))
        .unwrap();
    session.settle();
    let state = session.generation_state();
    let pending = state["launches"]["waiting"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["context"].as_u64(), Some(surviving));
    assert_eq!(state["notifications"]["items"].as_array().unwrap().len(), 1);
    assert!(session.broker_running());
    assert!(session.runtime.pending_launch_completions.is_empty());
}

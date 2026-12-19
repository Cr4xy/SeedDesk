//! Standard notifications, from a program's private session bus to the
//! desktop's popup, bar and notification center, on a headless session.
//!
//! A program calls `org.freedesktop.Notifications.Notify` on its own private
//! bus ([`HeadlessSession::private_bus`]); the bus activates the generation's
//! notification service, which hands the notification to the generation's
//! notification host, and the generation folds it into the shell. These are
//! the checks the desktop VM layer's `services` case made through panel
//! pixels, read here from the semantic UI inventory and the service's own
//! D-Bus answers, and timed on the session's clock: a timed notification
//! closes on the exact millisecond its timeout ends.

use super::bus_client::{notify, BusClient};
use super::private_bus::{launch_terminal, start_with_a_terminal};
use super::probe::middle;
use super::*;
use crate::dbus::{Message, Value};

const DELETE: u32 = 111;

const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";

const ALPHA_SOURCE: &str = "catalog:notification-alpha";
const BETA_SOURCE: &str = "catalog:notification-beta";

fn notification_controls_start(store: Option<Vec<u8>>) -> HeadlessSession {
    let mut start = HeadlessStart::default_display()
        .application(super::launches::StandIn::repository(
            "notification-alpha",
            "Notification Alpha",
            (600, 400),
        ))
        .application(super::launches::StandIn::repository(
            "notification-beta",
            "Notification Beta",
            (600, 400),
        ))
        .application(super::launches::StandIn::settings())
        .capture_logs();
    if let Some(store) = store {
        start = start.store(store);
    }
    HeadlessSession::start_with(start)
}

fn notification_launch(
    session: &mut HeadlessSession,
    label: &str,
) -> super::launches::StartedLaunch {
    session.tap(keys::LEFT_META);
    session.type_text(label);
    match session.launch_start_menu_entry(label) {
        super::launches::HeadlessLaunch::Started(launch) => launch,
        other => panic!("notification fixture launch refused: {other:?}"),
    }
}

fn notification_preferences(
    session: &mut HeadlessSession,
    settings: &super::launches::StartedLaunch,
    operation: &str,
    source: Option<&str>,
    mode: Option<&str>,
    enabled: Option<bool>,
) -> serde_json::Value {
    let mut request = serde_json::json!({
        "service":"notification_preferences", "version":1, "operation":operation, "offset":0,
    });
    if let Some(source) = source {
        request["source"] = source.into();
    }
    if let Some(mode) = mode {
        request["mode"] = mode.into();
    }
    if let Some(enabled) = enabled {
        request["enabled"] = enabled.into();
    }
    session.ask_desktop_service(settings, &request)
}

fn notification_history_has(session: &mut HeadlessSession, summary: &str) -> bool {
    // Export reads the retained model; an ordinary desktop request first
    // collects the notification host's bounded asynchronous queue.
    let _ = inventory(session);
    session.generation_state()["notifications"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|record| record["notification"]["summary"] == summary)
}

fn spoofed_notification(summary: &str) -> Message {
    let mut call = notify(
        "An identical claimed name",
        0,
        summary,
        "Private application text",
        0,
    );
    call.body[6] = Value::Array {
        element: "{sv}".into(),
        items: vec![
            Value::DictEntry(
                Box::new(Value::Str("desktop-entry".into())),
                Box::new(Value::Variant(Box::new(Value::Str(
                    "notification-beta".into(),
                )))),
            ),
            Value::DictEntry(
                Box::new(Value::Str("urgency".into())),
                Box::new(Value::Variant(Box::new(Value::Byte(2)))),
            ),
        ],
    };
    call
}

fn notification_retired(session: &mut HeadlessSession, client: &mut BusClient, id: u32) {
    let mut receipt = None;
    session.wait_for(
        "the desktop to retire the suppressed notification",
        |session| {
            let _ = inventory(session);
            receipt = client
                .take_signals(|signal| {
                    signal.is(NOTIFICATIONS, "NotificationClosed")
                        && signal.body.first() == Some(&Value::Uint32(id))
                })
                .into_iter()
                .next();
            receipt.is_some()
        },
    );
    assert_eq!(receipt.unwrap().body, [Value::Uint32(id), Value::Uint32(4)]);
}

#[test]
fn per_application_choices_follow_authenticated_private_buses_and_survive_reload() {
    seeddesk_test_seal::seal_test!();
    let mut session = notification_controls_start(None);
    let settings = notification_launch(&mut session, "Settings");
    let alpha = notification_launch(&mut session, "Notification Alpha");
    let beta = notification_launch(&mut session, "Notification Beta");
    let alpha_bus = session.private_bus(&alpha);
    let beta_bus = session.private_bus(&beta);
    let mut a = alpha_bus.client();
    let mut b = beta_bus.client();
    b.subscribe(&format!(
        "type='signal',interface='{NOTIFICATIONS}',member='NotificationClosed'"
    ));
    let changed = notification_preferences(
        &mut session,
        &settings,
        "set",
        Some(ALPHA_SOURCE),
        Some("history"),
        None,
    );
    assert!(changed["error"].is_null(), "{changed}");
    let a_id = notification_id(&a.call_ok(spoofed_notification("Alpha quiet")));
    let b_id = notification_id(&b.call_ok(spoofed_notification("Beta alert")));
    assert_eq!(
        a_id, b_id,
        "two private buses may independently allocate id one"
    );
    session.wait_for("both authenticated notifications", |session| {
        notification_history_has(session, "Alpha quiet")
            && notification_history_has(session, "Beta alert")
    });
    assert_eq!(
        popups(&inventory(&mut session)),
        1,
        "only Beta alerts despite identical claimed identities"
    );
    assert_eq!(bell(&inventory(&mut session)), "Notifications (2 unread)");

    notification_preferences(
        &mut session,
        &settings,
        "set",
        Some(BETA_SOURCE),
        Some("off"),
        None,
    );
    notification_retired(&mut session, &mut b, b_id);
    assert!(
        notification_history_has(&mut session, "Beta alert"),
        "turning Off keeps prior history"
    );
    assert_eq!(bell(&inventory(&mut session)), "Notifications (1 unread)");
    let discarded = notification_id(&b.call_ok(spoofed_notification("Beta discarded")));
    notification_retired(&mut session, &mut b, discarded);
    assert!(!notification_history_has(&mut session, "Beta discarded"));

    notification_preferences(&mut session, &settings, "set_dnd", None, None, Some(true));
    notification_preferences(
        &mut session,
        &settings,
        "set",
        Some(ALPHA_SOURCE),
        Some("alert"),
        None,
    );
    a.call_ok(spoofed_notification("Critical while DND"));
    session.wait_for("critical notification collected under DND", |session| {
        notification_history_has(session, "Critical while DND")
    });
    assert_eq!(
        popups(&inventory(&mut session)),
        0,
        "urgency grants no DND exception"
    );
    notification_preferences(&mut session, &settings, "set_dnd", None, None, Some(false));
    assert_eq!(
        popups(&inventory(&mut session)),
        0,
        "ending DND never replays prior arrivals"
    );
    a.call_ok(spoofed_notification("Alpha alert"));
    inventory_once(&mut session, "Alpha's newly allowed popup", |inventory| {
        popups(inventory) == 1
    });
    notification_preferences(
        &mut session,
        &settings,
        "set",
        Some(ALPHA_SOURCE),
        Some("history"),
        None,
    );
    assert_eq!(
        popups(&inventory(&mut session)),
        0,
        "live History only withdraws its current popup"
    );

    let alpha_again = notification_launch(&mut session, "Notification Alpha");
    let another_bus = session.private_bus(&alpha_again);
    let mut another_a = another_bus.client();
    let again_id =
        notification_id(&another_a.call_ok(spoofed_notification("Alpha after relaunch")));
    assert_eq!(again_id, a_id);
    session.wait_for("the same preference on a later private bus", |session| {
        notification_history_has(session, "Alpha after relaunch")
    });
    assert_eq!(popups(&inventory(&mut session)), 0);
    session.wait_for("notification choices to be durably written", |session| {
        session.stored().is_some_and(|stored| {
            stored["generation"]["notification_preferences"][ALPHA_SOURCE] == "history"
                && stored["generation"]["notification_preferences"][BETA_SOURCE] == "off"
        })
    });

    session.reload_canonical_generation("notification-policy-reload", "");
    assert!(notification_history_has(
        &mut session,
        "Alpha after relaunch"
    ));
    assert_eq!(popups(&inventory(&mut session)), 0);
    // A service observes its old host closing before its reconnect interval
    // starts. These replies follow the service's host pump; move the manual
    // clock across the interval only after all three observed that closure.
    round_trip(&mut a);
    round_trip(&mut b);
    round_trip(&mut another_a);
    session.advance(Duration::from_millis(200));
    round_trip(&mut a);
    round_trip(&mut b);
    round_trip(&mut another_a);
    let mut replacement = spoofed_notification("Alpha replacement after reload");
    replacement.body[1] = Value::Uint32(again_id);
    assert_eq!(notification_id(&another_a.call_ok(replacement)), again_id);
    session.wait_for("replacement on the retained application bus", |session| {
        notification_history_has(session, "Alpha replacement after reload")
    });
    assert_eq!(
        popups(&inventory(&mut session)),
        0,
        "reload does not erase History only"
    );
    let suppressed = notification_id(&b.call_ok(spoofed_notification("Beta still off")));
    notification_retired(&mut session, &mut b, suppressed);
    assert!(!notification_history_has(&mut session, "Beta still off"));
}

#[test]
fn notification_save_refusal_survives_reload_without_overwriting_unreadable_storage() {
    seeddesk_test_seal::seal_test!();
    let original = br#"{"schema":999,"displays":[],"generation":null}"#.to_vec();
    let mut session = notification_controls_start(Some(original.clone()));
    let settings = notification_launch(&mut session, "Settings");
    notification_preferences(
        &mut session,
        &settings,
        "set",
        Some(ALPHA_SOURCE),
        Some("off"),
        None,
    );
    session.wait_for("the refused notification choice save", |session| {
        let view = notification_preferences(session, &settings, "query", None, None, None);
        view["unsaved"] == true && view["saving"] == false && view["error"].is_string()
    });
    assert_eq!(
        fs::read(&session.runtime.desktop_store.path).unwrap(),
        original
    );
    session.reload_canonical_generation("notification-refusal-reload", "");
    let view = notification_preferences(&mut session, &settings, "query", None, None, None);
    assert_eq!(view["unsaved"], true);
    assert!(
        view["error"].is_string(),
        "a reload must retain the failed-save reason: {view}"
    );
    let alpha = notification_launch(&mut session, "Notification Alpha");
    let bus = session.private_bus(&alpha);
    let mut a = bus.client();
    a.subscribe(&format!(
        "type='signal',interface='{NOTIFICATIONS}',member='NotificationClosed'"
    ));
    let id = notification_id(&a.call_ok(spoofed_notification("Suppressed despite failed save")));
    notification_retired(&mut session, &mut a, id);
    assert!(!notification_history_has(
        &mut session,
        "Suppressed despite failed save"
    ));
    notification_preferences(&mut session, &settings, "retry", None, None, None);
    session.wait_for("the retry to report the protected store", |session| {
        let view = notification_preferences(session, &settings, "query", None, None, None);
        session.runtime.desktop_store.pending_read.is_none()
            && session.runtime.desktop_store.pending_recovery.is_none()
            && view["unsaved"] == true
            && view["saving"] == false
            && view["error"].is_string()
    });
    assert_eq!(
        fs::read(&session.runtime.desktop_store.path).unwrap(),
        original
    );
}

#[test]
fn notification_retry_recovers_repaired_storage_without_failing_the_generation() {
    seeddesk_test_seal::seal_test!();
    let original = br#"{"schema":999,"displays":[],"generation":null}"#.to_vec();
    let mut session = notification_controls_start(Some(original.clone()));
    let worker_before = session
        .runtime
        .wayland
        .desktop
        .worker_identity()
        .expect("live desktop generation worker");
    let settings = notification_launch(&mut session, "Settings");
    session.wait_for("the unreadable settings notice", |session| {
        session.generation_state()["preferences_read_error"].is_string()
    });
    let changed = notification_preferences(
        &mut session,
        &settings,
        "set",
        Some(ALPHA_SOURCE),
        Some("off"),
        None,
    );
    assert_eq!(changed["unsaved"], true);
    assert_eq!(changed["saving"], false);
    assert!(changed["error"].is_string());
    assert_eq!(
        fs::read(&session.runtime.desktop_store.path).unwrap(),
        original
    );

    let mut file_preferences = session.runtime.wayland.desktop_persistent_state.clone();
    file_preferences["notification_preferences"] = serde_json::json!({
        ALPHA_SOURCE: "history",
    });
    file_preferences["do_not_disturb"] = serde_json::json!(true);
    file_preferences["hidden_bars"] = serde_json::json!(["Away-display"]);
    let repaired = serde_json::to_vec(&DesktopStoreContents {
        schema: DESKTOP_STORE_SCHEMA,
        displays: Vec::new(),
        generation: file_preferences,
    })
    .unwrap();
    seeddesk_atomic_file::write(&session.runtime.desktop_store.path, repaired).unwrap();

    notification_preferences(&mut session, &settings, "retry", None, None, None);
    session.wait_for("repaired notification preferences to persist", |session| {
        let view = notification_preferences(session, &settings, "query", None, None, None);
        session.generation_state()["preferences_read_error"].is_null()
            && view["unsaved"] == false
            && view["saving"] == false
            && view["error"].is_null()
            && view["do_not_disturb"] == true
            && session.stored().is_some_and(|stored| {
                stored["generation"]["notification_preferences"][ALPHA_SOURCE] == "off"
                    && stored["generation"]["do_not_disturb"] == true
                    && stored["generation"]["hidden_bars"] == serde_json::json!(["Away-display"])
            })
    });
    assert_eq!(
        session.runtime.wayland.desktop.worker_identity(),
        Some(worker_before),
        "preference recovery must not fail or restart the desktop generation"
    );

    // Ordinary tagged notification saves still work after recovery.
    notification_preferences(
        &mut session,
        &settings,
        "set",
        Some(ALPHA_SOURCE),
        Some("history"),
        None,
    );
    session.wait_for("subsequent tagged notification save", |session| {
        let view = notification_preferences(session, &settings, "query", None, None, None);
        view["unsaved"] == false
            && view["saving"] == false
            && view["error"].is_null()
            && session.stored().is_some_and(|stored| {
                stored["generation"]["notification_preferences"][ALPHA_SOURCE] == "history"
            })
    });
    assert_eq!(
        session.runtime.wayland.desktop.worker_identity(),
        Some(worker_before)
    );
}

fn inventory(session: &mut HeadlessSession) -> Inventory {
    session.inventory()
}

fn popups(inventory: &Inventory) -> usize {
    inventory
        .all(|node| node.role == "panel" && node.label == "Notification popup")
        .len()
}

/// What the bar's notifications button says, which is where the unread mark
/// it draws is said in words.
fn bell(inventory: &Inventory) -> String {
    inventory
        .one("the notifications button", |node| {
            node.role == "button" && node.label.starts_with("Notifications")
        })
        .1
        .label
        .clone()
}

fn center_open(inventory: &Inventory) -> bool {
    !inventory
        .all(|node| node.role == "panel" && node.label == "Notification center")
        .is_empty()
}

/// Each row of the notification center, and whether it is the selected one.
fn rows(inventory: &Inventory) -> Vec<Option<bool>> {
    inventory
        .all(|node| node.role == "list_item" && node.label == "Notification")
        .into_iter()
        .map(|(_, node)| node.interaction.selected)
        .collect()
}

/// Waits in real time (without advancing the session clock) for the service thread to hand a
/// notification to the host, because each generation snapshots the host at request start.
fn inventory_once(
    session: &mut HeadlessSession,
    what: &str,
    done: impl Fn(&Inventory) -> bool,
) -> Inventory {
    let mut seen = None;
    session.wait_for(what, |session| {
        let now = inventory(session);
        let found = done(&now);
        seen = Some(now);
        found
    });
    seen.expect("the wait read an inventory")
}

/// Asks the service a question it answers at once, which is a service loop
/// turn: whatever the session's clock made due has been done — and signalled
/// ahead of this reply — by the time it returns.
fn round_trip(client: &mut BusClient) {
    client.call_ok(Message::call(
        NOTIFICATIONS,
        NOTIFICATIONS_PATH,
        NOTIFICATIONS,
        "GetServerInformation",
    ));
}

/// Every `NotificationClosed` this client was sent, as `(id, reason)`.
fn closed(client: &mut BusClient) -> Vec<(u32, u32)> {
    client
        .take_signals(|signal| signal.is(NOTIFICATIONS, "NotificationClosed"))
        .into_iter()
        .map(|signal| match signal.body.as_slice() {
            [Value::Uint32(id), Value::Uint32(reason)] => (*id, *reason),
            other => panic!("a NotificationClosed carrying {other:?}"),
        })
        .collect()
}

fn notification_id(reply: &[Value]) -> u32 {
    match reply {
        [Value::Uint32(id)] if *id > 0 => *id,
        other => panic!("Notify was answered with {other:?}, not a notification id"),
    }
}

/// Verifies a short-lived client (disconnecting right after Notify, like notify-send) pops up and
/// marks unread without stealing keyboard focus; opening the center marks read/selects, Delete
/// dismisses, and Escape restores window focus.
#[test]
fn a_programs_notification_pops_up_is_read_in_the_center_and_dismissed_there() {
    seeddesk_test_seal::seal_test!();
    // The program is a launched terminal: its window is the launch's, and
    // so is the bus it notifies on.
    let mut session = start_with_a_terminal();
    let launch = launch_terminal(&mut session);
    let mut terminal = session.connect_launch(&launch);
    let window = terminal.create_window(&mut session, "Terminal", (640, 400), None);
    terminal.activate(
        &mut session,
        window,
        launch
            .activation_token
            .as_deref()
            .expect("the desktop's own launch brings its window forward"),
    );
    let focused = session.window_id("Terminal");
    assert_eq!(session.runtime.wayland.focused_window, Some(focused));
    assert!(
        types_into(&mut session, &mut terminal),
        "the terminal has no keyboard"
    );
    let before = inventory(&mut session);
    assert_eq!(popups(&before), 0);
    assert_eq!(bell(&before), "Notifications");
    assert!(!center_open(&before));

    let bus = session.private_bus(&launch);
    let mut sender = bus.client();
    let id = notification_id(&sender.call_ok(notify(
        "SeedDesk VM",
        0,
        "Standard notification",
        "Delivered by an ordinary D-Bus client",
        0,
    )));
    drop(sender);

    let shown = inventory_once(&mut session, "the notification's popup", |inventory| {
        popups(inventory) == 1
    });
    assert_eq!(bell(&shown), "Notifications (1 unread)");
    assert!(!center_open(&shown));
    assert_eq!(
        session.clock().elapsed(),
        Duration::ZERO,
        "the notification needed the session's clock to move"
    );
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(focused),
        "the popup took the keyboard from the window a person was typing in"
    );
    assert!(
        types_into(&mut session, &mut terminal),
        "a key typed while the popup stood did not reach the terminal"
    );

    let (_, button) = shown.one("the notifications button", |node| {
        node.role == "button" && node.label.starts_with("Notifications")
    });
    session.click(centre(button));
    let opened = inventory(&mut session);
    assert!(center_open(&opened), "the bar's button opened no center");
    assert_eq!(popups(&opened), 0, "the popup stayed over the open center");
    assert_eq!(
        bell(&opened),
        "Notifications",
        "opening the center read nothing"
    );
    assert_eq!(
        rows(&opened),
        [Some(true)],
        "the center does not select its one row"
    );
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(focused),
        "opening the center changed which window is focused"
    );

    session.tap(DELETE);
    let dismissed = inventory(&mut session);
    assert!(center_open(&dismissed), "Delete closed the center");
    assert_eq!(
        rows(&dismissed),
        Vec::<Option<bool>>::new(),
        "Delete dismissed nothing"
    );

    session.tap(keys::ESCAPE);
    let closed = inventory(&mut session);
    assert!(!center_open(&closed), "Escape left the center open");
    assert_eq!(bell(&closed), "Notifications");
    assert_eq!(session.runtime.wayland.focused_window, Some(focused));
    assert!(
        types_into(&mut session, &mut terminal),
        "the terminal did not have the keyboard back once the center closed"
    );
    let _ = (window, id);
}

/// Whether a letter typed now reaches `probe`, and nothing else does.
fn types_into(session: &mut HeadlessSession, probe: &mut super::probe::Probe) -> bool {
    probe.forget_events(session);
    session.tap(keys::L);
    session.roundtrip(probe);
    probe.keys() == [(keys::L, true), (keys::L, false)]
}

#[test]
fn a_timed_notification_expires_on_the_exact_millisecond_and_a_dismissal_says_so() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_with_a_terminal();
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let mut program = bus.client();
    program.subscribe(&format!(
        "type='signal',interface='{NOTIFICATIONS}',member='NotificationClosed'"
    ));
    let timed = notification_id(&program.call_ok(notify(
        "Timer",
        0,
        "Five seconds",
        "This goes by itself",
        5_000,
    )));
    inventory_once(
        &mut session,
        "the timed notification's popup",
        |inventory| popups(inventory) == 1,
    );

    session.advance(Duration::from_millis(4_999));
    round_trip(&mut program);
    assert_eq!(
        closed(&mut program),
        [],
        "the notification closed before its five seconds were over"
    );
    assert_eq!(popups(&inventory(&mut session)), 1);

    session.advance(Duration::from_millis(1));
    round_trip(&mut program);
    assert_eq!(
        closed(&mut program),
        [(timed, 1)],
        "the notification did not expire when its five seconds ended"
    );
    inventory_once(&mut session, "the expired popup to go", |inventory| {
        popups(inventory) == 0
    });

    let kept = notification_id(&program.call_ok(notify(
        "Reminder",
        0,
        "Until dismissed",
        "This stays until a person deletes it",
        0,
    )));
    let shown = inventory_once(&mut session, "the lasting popup", |inventory| {
        popups(inventory) == 1
    });
    // Longer than any timeout the service would choose itself, and short of
    // the idle lock, which takes every popup down.
    session.advance(Duration::from_secs(60));
    round_trip(&mut program);
    assert_eq!(
        closed(&mut program),
        [],
        "a notification with no timeout expired"
    );
    let (_, delete) = shown.one("the popup's Delete", |node| {
        node.role == "button" && node.label == "Delete notification"
    });
    session.click(centre(delete));
    let signal = program.wait_for_signal("the dismissal's NotificationClosed", |signal| {
        signal.is(NOTIFICATIONS, "NotificationClosed")
    });
    assert_eq!(
        signal.body,
        [Value::Uint32(kept), Value::Uint32(2)],
        "the program was not told a person dismissed its notification"
    );
    assert_eq!(popups(&inventory(&mut session)), 0);

    // The same service must receive the key whose Delete went down, even if
    // a later notification arrives and its readiness interval ends while held.
    let a = notification_id(&program.call_ok(notify("Reminder", 0, "A", "Original", 0)));
    let shown = inventory_once(&mut session, "A to reach the desktop", |inventory| {
        popups(inventory) == 1
    });
    let (_, bell_button) = shown.one("the notifications button", |node| {
        node.role == "button" && node.label.starts_with("Notifications")
    });
    session.click(centre(bell_button));
    let opened = inventory(&mut session);
    let before_rows = rows(&opened).len();
    let (_, delete) = opened
        .all(|node| node.role == "button" && node.label == "Delete notification")
        .into_iter()
        .min_by(|(_, a), (_, b)| centre(a).y.total_cmp(&centre(b).y))
        .expect("A has the top Delete");
    let aimed = centre(delete);
    session.move_pointer(aimed);
    session.button(true);
    let _ = closed(&mut program);
    let b = notification_id(&program.call_ok(notify("Reminder", 0, "B", "Later arrival", 0)));
    session.wait_for("B to reach the live notification model", |session| {
        let _ = inventory(session);
        session.generation_state()["notifications"]["items"][0]["notification"]["key"]["id"]
            .as_u64()
            == Some(u64::from(b))
    });
    session.advance(Duration::from_millis(600));
    let held = inventory(&mut session);
    assert_eq!(
        rows(&held).len(),
        before_rows,
        "an arrival changed the held center rows"
    );
    session.button(false);
    let signal = program.wait_for_signal("the held Delete's NotificationClosed", |signal| {
        signal.is(NOTIFICATIONS, "NotificationClosed")
    });
    assert_eq!(signal.body, [Value::Uint32(a), Value::Uint32(2)]);
    round_trip(&mut program);
    assert!(
        !closed(&mut program).iter().any(|(id, _)| *id == b),
        "B received A's dismissal"
    );
    assert_eq!(
        rows(&inventory(&mut session)).len(),
        before_rows - 1,
        "deleting A must not reveal pending B under the resting pointer"
    );
    session.move_pointer(middle(session.layout()[0]));
    assert_eq!(
        rows(&inventory(&mut session)).len(),
        before_rows,
        "leaving the center reveals B, which survived A's captured Delete"
    );
    assert!(session.generation_state()["notifications"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["notification"]["key"]["id"].as_u64() == Some(u64::from(b))));
}

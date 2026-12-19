//! The session locking itself after the person left it idle, end to end on a
//! headless session.
//!
//! The broker counts every physical input as activity and hands the
//! generation its age; the generation turns the timeout the person chose into
//! one deadline on that age and asks to be woken for it; and anything a
//! program says to keep the session awake holds the deadline off, with a
//! fresh interval once the last such request ends. Here the clock is moved to
//! the microsecond on either side of each deadline instead of being slept
//! through, which is what made the VM case's real-time waits race a starved
//! guest.
//!
//! This is what the full VM layer's `idle-lock` case asserted with SeedTerm
//! and a PyGObject D-Bus client on a thirty-second timeout: typing into a
//! program resets the interval, the session locks when the interval runs out,
//! a shortcut behind the curtain starts nothing, unlocking starts a fresh
//! interval, the end of the last request to stay awake starts a fresh grace,
//! and the durable store keeps the timeout and a preference this generation
//! does not know. A program asks to stay awake in each of the three ways a
//! program can: a native `zwp_idle_inhibit_manager_v1` inhibitor on its
//! window, and on its own private session bus
//! ([`HeadlessSession::private_bus`]) the standard
//! `org.freedesktop.ScreenSaver` cookie, which the generation's ScreenSaver
//! service holds as a lease on the broker's idle-inhibitor socket, and the
//! desktop portal's `Inhibit`, which the generation's portal publishes as a
//! record in the launch's runtime directory. Either way the broker, not the
//! program, says which launch asked.

use super::bus_client::BusClient;
use super::launches::{HeadlessLaunch, StandIn};
use super::private_bus::launch_terminal;
use super::probe::*;
use super::*;
use crate::dbus::{Message, Value};
use crate::session_control::INHIBIT_IDLE;

const SCREENSAVER: &str = "org.freedesktop.ScreenSaver";
const SCREENSAVER_PATH: &str = "/org/freedesktop/ScreenSaver";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_INHIBIT: &str = "org.freedesktop.portal.Inhibit";

/// The timeout the VM case seeded, which the settings offer no button for but
/// the durable seconds contract accepts.
const LOCK_AFTER: Duration = Duration::from_secs(30);
const MICROSECOND: Duration = Duration::from_micros(1);

/// A store an earlier session wrote: a thirty-second timeout, and a
/// preference some later generation wrote that this one knows nothing about.
fn seeded_store() -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schema": 2,
        "displays": [],
        "generation": {
            "lock_after_seconds": LOCK_AFTER.as_secs(),
            "hidden_bars": [],
            "pinned": [],
            "full_window_buttons": false,
            "vm_future_preference": { "kept": true },
        },
    }))
    .expect("a store document")
}

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::default_display()
            .store(seeded_store())
            .application(StandIn::seedterm()),
    )
}

fn now(session: &HeadlessSession) -> Duration {
    session.clock().elapsed()
}

fn advance_to(session: &mut HeadlessSession, instant: Duration) {
    let now = now(session);
    assert!(instant >= now, "the clock cannot go back to {instant:?}");
    session.advance_through_wakes(instant - now);
}

fn locks_exactly_at(session: &mut HeadlessSession, deadline: Duration, what: &str) {
    advance_to(session, deadline - MICROSECOND);
    assert!(
        !session.locked(),
        "the session locked before {what} ran out"
    );
    advance_to(session, deadline);
    assert!(
        session.locked(),
        "the session did not lock when {what} ran out"
    );
}

fn keys_heard(probe: &Probe) -> usize {
    probe
        .state
        .events
        .iter()
        .filter(|event| matches!(event, ProbeEvent::Key { pressed: true, .. }))
        .count()
}

/// Unlocks at the end and triggers Super+Q so the locked curtain's refusal is proved not to be an
/// unwired shortcut.
#[test]
fn keys_typed_into_a_program_hold_the_lock_off_and_it_falls_exactly_when_left_idle() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut terminal, window) =
        session.open_window_as(ProbeIdentity::new("terminal", 1), "Terminal", (800, 500));
    session.click_window_titled("Terminal");
    session.roundtrip(&mut terminal);

    session.advance_through_wakes(LOCK_AFTER * 5 / 8);
    assert!(!session.locked());
    let heard = keys_heard(&terminal);
    session.type_text("ls");
    session.roundtrip(&mut terminal);
    assert_eq!(
        keys_heard(&terminal),
        heard + 2,
        "the keys typed were not the program's"
    );
    let typed = now(&session);
    session.advance_through_wakes(LOCK_AFTER * 5 / 8);
    assert!(
        !session.locked(),
        "keys typed into a program did not start a new interval"
    );

    locks_exactly_at(&mut session, typed + LOCK_AFTER, "the idle interval");
    let _ = window;

    session.chord(&[keys::LEFT_META], keys::Q);
    assert!(session.locked());
    assert_eq!(
        session.launches(),
        &[] as &[HeadlessLaunch],
        "a shortcut behind the lock screen asked for a launch"
    );

    session.unlock();
    let unlocked = now(&session);
    locks_exactly_at(
        &mut session,
        unlocked + LOCK_AFTER,
        "the interval after unlocking",
    );

    session.unlock();
    session.chord(&[keys::LEFT_META], keys::Q);
    let launches = session
        .launches()
        .iter()
        .map(|launch| match launch {
            HeadlessLaunch::Started(launch) => launch.application_id.clone(),
            HeadlessLaunch::Refused { application_id, .. } => format!("refused {application_id}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        launches,
        ["seedterm"],
        "Super+Q on an open session did not start the terminal"
    );
}

/// Verifies inhibitor refcounting: releasing one request while another stands changes nothing, and
/// only the last release starts a fresh grace period rather than locking for elapsed idle time.
#[test]
fn a_program_keeping_the_session_awake_holds_the_lock_off_and_its_last_release_starts_a_fresh_grace(
) {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut player = session.connect_as(ProbeIdentity::new("player", 1));
    let window = player.create_window(&mut session, "Player", (800, 500), None);
    let first = player.inhibit_idle(&mut session, window);
    let second = player.inhibit_idle(&mut session, window);

    session.advance_through_wakes(LOCK_AFTER * 3);
    assert!(
        !session.locked(),
        "the session locked while a program on the display asked it to stay awake"
    );
    player.release_idle_inhibitor(&mut session, first);
    session.advance_through_wakes(LOCK_AFTER * 2);
    assert!(
        !session.locked(),
        "the session locked while the program still had a request to stay awake standing"
    );

    player.release_idle_inhibitor(&mut session, second);
    let released = now(&session);
    locks_exactly_at(
        &mut session,
        released + LOCK_AFTER,
        "the grace after the last request to stay awake",
    );
}

#[test]
fn the_store_keeps_the_timeout_and_an_unknown_preference_through_a_write_and_a_restart() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();

    // The bar's own menu turns over one preference, which is a write of the
    // whole of what the generation keeps.
    let bar = {
        let inventory = session.inventory();
        centre(
            inventory
                .one("the bar", |node| {
                    node.role == "bar" && node.label == "Menu bar"
                })
                .1,
        )
    };
    session.secondary_click(bar);
    let inventory = session.inventory();
    let (_, row) = inventory.one("the full-size window buttons row", |node| {
        node.label == "Full-Size Window Buttons"
    });
    let row = centre(row);
    session.click(row);
    session.wait_for("the preference to reach the store", |session| {
        session.stored().is_some_and(|stored| {
            stored["generation"]["full_window_buttons"] == serde_json::json!(true)
        })
    });
    let stored = session.stored().expect("the store was written");
    assert_eq!(
        stored["generation"]["lock_after_seconds"],
        serde_json::json!(LOCK_AFTER.as_secs()),
        "the write lost the timeout: {stored}"
    );
    assert_eq!(
        stored["generation"]["vm_future_preference"],
        serde_json::json!({ "kept": true }),
        "the write lost a preference this generation does not know: {stored}"
    );

    let mut session = session.restart();
    assert!(!session.locked());
    let started = now(&session);
    session.move_pointer(middle(session.layout()[0]));
    assert_eq!(now(&session), started);
    locks_exactly_at(&mut session, started + LOCK_AFTER, "the restored timeout");
    let stored = session.stored().expect("the store outlived the restart");
    assert_eq!(
        stored["generation"]["lock_after_seconds"],
        serde_json::json!(LOCK_AFTER.as_secs())
    );
    assert_eq!(
        stored["generation"]["vm_future_preference"],
        serde_json::json!({ "kept": true })
    );
    assert_eq!(
        stored["generation"]["full_window_buttons"],
        serde_json::json!(true)
    );
}

/// Calls `call` on a program's bus while pumping the broker loop (needed to admit/acknowledge
/// ScreenSaver leases) with the session clock paused.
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

fn screensaver_requests(session: &HeadlessSession) -> Vec<(Option<String>, u32)> {
    session
        .runtime
        .wayland
        .dbus_idle_inhibitors
        .iter()
        .map(|inhibitor| (inhibitor.application_id.clone(), inhibitor.count))
        .collect()
}

fn portal_requests(session: &HeadlessSession) -> Vec<(String, u32)> {
    session
        .runtime
        .wayland
        .desktop_application_session_control
        .inhibitors
        .iter()
        .filter(|inhibitor| inhibitor.flags & INHIBIT_IDLE != 0)
        .map(|inhibitor| (inhibitor.application_id.clone(), inhibitor.count))
        .collect()
}

/// Verifies ScreenSaver D-Bus Inhibit/UnInhibit: the broker attributes the lease to the launch
/// regardless of the self-reported app name, and UnInhibit starts a fresh idle interval.
#[test]
fn a_programs_screensaver_cookie_holds_the_lock_off_until_it_releases_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let mut program = bus.client();

    // The service answers only once the broker admitted its lease and took
    // its count, so the broker already holds the request here.
    let reply = answer(
        &mut session,
        &mut program,
        Message::call(SCREENSAVER, SCREENSAVER_PATH, SCREENSAVER, "Inhibit").with_body(vec![
            Value::Str("caller text is not authority".to_owned()),
            Value::Str("a video is playing".to_owned()),
        ]),
    );
    let [Value::Uint32(cookie)] = reply.as_slice() else {
        panic!("Inhibit answered no cookie: {reply:?}");
    };
    assert_eq!(
        screensaver_requests(&session),
        [(Some(launch.application_id.clone()), 1)],
        "the broker does not hold the request as the launch's"
    );

    session.advance_through_wakes(LOCK_AFTER * 3);
    assert!(
        !session.locked(),
        "the session locked while a program's ScreenSaver cookie asked it to stay awake"
    );

    answer(
        &mut session,
        &mut program,
        Message::call(SCREENSAVER, SCREENSAVER_PATH, SCREENSAVER, "UnInhibit")
            .with_body(vec![Value::Uint32(*cookie)]),
    );
    assert_eq!(
        screensaver_requests(&session),
        [],
        "the broker still holds a released cookie"
    );
    let released = now(&session);
    locks_exactly_at(
        &mut session,
        released + LOCK_AFTER,
        "the grace after the program released its cookie",
    );
}

#[test]
fn a_programs_portal_request_holds_the_lock_off_until_the_program_leaves_its_bus() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let mut program = bus.client();

    let options = Value::Array {
        element: "{sv}".to_owned(),
        items: vec![
            Value::DictEntry(
                Box::new(Value::Str("handle_token".to_owned())),
                Box::new(Value::Variant(Box::new(Value::Str("idle_hold".to_owned())))),
            ),
            Value::DictEntry(
                Box::new(Value::Str("reason".to_owned())),
                Box::new(Value::Variant(Box::new(Value::Str(
                    "a video is playing".to_owned(),
                )))),
            ),
        ],
    };
    let reply = answer(
        &mut session,
        &mut program,
        Message::call(PORTAL, PORTAL_PATH, PORTAL_INHIBIT, "Inhibit").with_body(vec![
            Value::Str(String::new()),
            Value::Uint32(INHIBIT_IDLE),
            options,
        ]),
    );
    assert!(
        matches!(reply.as_slice(), [Value::ObjectPath(handle)] if handle.ends_with("/idle_hold")),
        "Inhibit answered no request handle: {reply:?}"
    );
    // The portal publishes its record and tells the broker without waiting
    // for it, so the broker reads it on a later turn.
    session.wait_for(
        "the broker to hold the program's portal request",
        |session| !portal_requests(session).is_empty(),
    );
    assert_eq!(
        portal_requests(&session),
        [(launch.application_id.clone(), 1)],
        "the broker does not hold the portal's request as the launch's"
    );

    session.advance_through_wakes(LOCK_AFTER * 3);
    assert!(
        !session.locked(),
        "the session locked while a program's portal request asked it to stay awake"
    );

    // Gone from its bus, as a killed program is: the bus says its name has
    // no owner any more, and the portal ends what that name asked for.
    drop(program);
    session.wait_for(
        "the portal to end the vanished program's request",
        |session| portal_requests(session).is_empty(),
    );
    let released = now(&session);
    locks_exactly_at(
        &mut session,
        released + LOCK_AFTER,
        "the grace after the program left its bus",
    );
    drop(bus);
}

#[test]
fn an_idle_inhibitor_tracks_its_own_committed_surface_and_ancestors() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("player", 2));
    let window = probe.create_window(&mut session, "Player", (400, 300), None);
    let root = probe.window_surface(window);
    let parent = probe.create_surface();
    let parent_role = probe.subsurface(&parent, &root);
    parent_role.set_desync();
    let child = probe.create_surface();
    let child_role = probe.subsurface(&child, &parent);
    child_role.set_desync();
    probe.inhibit_surface(&mut session, &child);
    let inhibited =
        |session: &HeadlessSession| !session.runtime.wayland.idle_inhibitors().is_empty();
    assert!(!inhibited(&session), "a bufferless target inhibits nothing");
    probe.paint_whole_surface(&child, (20, 20), &vec![255; 20 * 20 * 4]);
    session.roundtrip(&mut probe);
    assert!(
        !inhibited(&session),
        "a bufferless ancestor hides its child"
    );
    probe.paint_whole_surface(&parent, (40, 40), &vec![255; 40 * 40 * 4]);
    root.commit();
    session.roundtrip(&mut probe);
    assert!(inhibited(&session));
    child.attach(None, 0, 0);
    child.commit();
    session.roundtrip(&mut probe);
    assert!(!inhibited(&session));
    probe.paint_whole_surface(&child, (20, 20), &vec![255; 20 * 20 * 4]);
    session.roundtrip(&mut probe);
    assert!(
        inhibited(&session),
        "the inhibitor object survives a hidden surface"
    );
    child_role.set_position(2000, 0);
    child.commit();
    parent.commit();
    session.roundtrip(&mut probe);
    assert!(
        !inhibited(&session),
        "the target's own rectangle is off output"
    );
}

fn requests_and_commits() -> (u64, u64) {
    let report = crate::performance::recorder().take().report();
    let count = |name: &str| report.counters.get(name).copied().unwrap_or(0);
    (count("generation_requests"), count("surface_commits"))
}

/// Video frame commits on an inhibited surface must send zero requests to the generation while
/// inhibitor state is unchanged; hiding or re-showing the surface notifies immediately and starts a
/// fresh interval.
#[test]
fn a_playing_video_asks_the_generation_nothing_until_its_inhibitor_stops_counting() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut player = session.connect_as(ProbeIdentity::new("player", 1));
    let window = player.create_window(&mut session, "Player", (400, 300), None);
    let root = player.window_surface(window);
    let picture = player.create_surface();
    let picture_role = player.subsurface(&picture, &root);
    picture_role.set_desync();
    let frame = vec![255; 20 * 20 * 4];
    player.paint_whole_surface(&picture, (20, 20), &frame);
    root.commit();
    session.roundtrip(&mut player);
    player.inhibit_surface(&mut session, &picture);
    session.settle();

    let _ = requests_and_commits();
    for _ in 0..30 {
        player.paint_whole_surface(&picture, (20, 20), &frame);
        session.roundtrip(&mut player);
    }
    session.settle();
    let (requests, commits) = requests_and_commits();
    assert!(
        commits >= 30,
        "the player's frames did not arrive: {commits}"
    );
    assert_eq!(
        requests, 0,
        "{commits} frames of a playing video asked the generation again"
    );
    session.advance_through_wakes(LOCK_AFTER * 2);
    assert!(
        !session.locked(),
        "a playing video did not hold the lock off"
    );

    let _ = requests_and_commits();
    picture.attach(None, 0, 0);
    picture.commit();
    session.roundtrip(&mut player);
    session.settle();
    assert_eq!(
        requests_and_commits().0,
        1,
        "the generation was not told once that nothing keeps the session awake"
    );
    let hidden = now(&session);
    advance_to(&mut session, hidden + LOCK_AFTER - MICROSECOND);
    assert!(
        !session.locked(),
        "hiding the video started no fresh interval"
    );

    player.paint_whole_surface(&picture, (20, 20), &frame);
    session.roundtrip(&mut player);
    session.advance_through_wakes(LOCK_AFTER * 2);
    assert!(!session.locked(), "the video shown again held nothing off");

    picture.attach(None, 0, 0);
    picture.commit();
    session.roundtrip(&mut player);
    let hidden = now(&session);
    locks_exactly_at(
        &mut session,
        hidden + LOCK_AFTER,
        "the interval after the video was hidden again",
    );
}

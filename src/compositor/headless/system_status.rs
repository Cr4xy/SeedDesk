//! The bar's system-status buttons: what they read, from a sound server of
//! the headless session's own ([`SoundServer`]), and where a press on one
//! leads.
//!
//! The sound button names the output the server says is the default one and
//! its volume; the microphone button says whether a program is recording, and
//! neither moves when what it reads changes. The display button opens this
//! desktop's own display settings and puts them away again. The sound and
//! microphone buttons reach Settings — one launch however often they are
//! pressed while it is on its way, the window it already has once it has one —
//! and tell it over the application-service relay which of its sections to
//! show. These are what the desktop VM layer's retired `system-status` case
//! proved against a guest's real server and a real Audio Control, whose sound
//! page Settings now carries. That the generation speaks the protocol to a
//! real server is its own unit test's
//! (`a_real_sound_server_is_joined_read_set_and_followed`); what Settings does
//! with a section it is told to show is its own tests' (the shell's
//! `an_ask_from_the_desktop_shows_its_page_and_hands_it_the_keyboard_and_the_ask`,
//! the sound page's
//! `an_asked_for_section_selects_its_tab_and_reveals_the_device_named` and
//! `the_tab_a_section_was_asked_for_is_the_one_the_inventory_calls_selected`).

use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::probe::*;
use super::sound_server::SoundServer;
use super::*;
use serde_json::{json, Value};

const SETTINGS: &str = "settings";

pub(super) fn status_button(session: &mut HeadlessSession, name: &str) -> Option<(String, Rect)> {
    let inventory = session.inventory();
    let prefix = format!("{name}: ");
    let found = inventory.all(|node| node.role == "button" && node.label.starts_with(&prefix));
    let (_, node) = found.first()?;
    let span = node.region.spans.iter().find(|span| span.coverage > 0)?;
    let unit = crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
    Some((
        node.label.clone(),
        Rect {
            x: span.rectangle.x / unit,
            y: span.rectangle.y / unit,
            width: span.rectangle.width / unit,
            height: span.rectangle.height / unit,
        },
    ))
}

/// Polls in real time until status button `name` reads `label` and returns its `Rect`. Because the
/// sound host queries the server on its own thread, this waits without advancing the session clock.
fn reads(session: &mut HeadlessSession, name: &str, label: &str) -> Rect {
    let mut place = None;
    session.wait_for(&format!("the bar to say {label:?}"), |session| {
        place = status_button(session, name)
            .filter(|(read, _)| read == label)
            .map(|(_, rectangle)| rectangle);
        place.is_some()
    });
    place.expect("the wait found the reading")
}

/// Verifies the sound button shows the default output and volume while the microphone button
/// toggles between idle and recording states as a client records and stops, keeping button rects
/// stable under the pointer.
#[test]
fn the_bar_reads_the_output_and_whether_a_program_is_recording_without_moving() {
    seeddesk_test_seal::seal_test!();
    let server = SoundServer::start("SeedDeskStatusOutput", 40);
    let mut session = HeadlessSession::start_default();
    let output = reads(
        &mut session,
        "Sound output",
        "Sound output: SeedDeskStatusOutput · 40%",
    );
    let idle = reads(
        &mut session,
        "Microphone",
        "Microphone: Headless microphone · nothing is recording",
    );

    let recording = server.start_recording();
    let busy = reads(
        &mut session,
        "Microphone",
        "Microphone: Headless microphone · 1 application recording",
    );
    assert_eq!(
        busy, idle,
        "the microphone button moved when a program began recording"
    );
    server.stop_recording(recording);
    let quiet = reads(
        &mut session,
        "Microphone",
        "Microphone: Headless microphone · nothing is recording",
    );
    assert_eq!(
        quiet, idle,
        "the microphone button moved when the recording stopped"
    );
    assert_eq!(
        status_button(&mut session, "Sound output").map(|(_, place)| place),
        Some(output),
        "the sound button moved while the microphone's reading changed"
    );
    assert_eq!(session.clock().elapsed(), Duration::ZERO);
}

#[test]
fn a_recording_lights_the_microphone_dot_from_the_doorbell_without_input_or_clock_advance() {
    seeddesk_test_seal::seal_test!();
    let server = SoundServer::start("SeedDeskStatusOutput", 40);
    let mut session = HeadlessSession::start_default();
    session.enable_software_rendering();
    let button = reads(
        &mut session,
        "Microphone",
        "Microphone: Headless microphone · nothing is recording",
    );
    let recording_rgba = seeddesk_ui::appearance::theme::shell::ShellStatus::ORIGINAL
        .recording
        .premultiplied();
    let corner_has_recording = |session: &mut HeadlessSession| {
        let frame = session.render_output("Virtual-1");
        let x0 = button.x.max(0) as u32;
        let y0 = button.y.max(0) as u32;
        let x1 = (button.x + button.width)
            .min(frame.identity.width as i32)
            .max(0) as u32;
        let y1 = (button.y + button.height)
            .min(frame.identity.height as i32)
            .max(0) as u32;
        (y0..y1).any(|y| {
            (x0..x1).any(|x| {
                frame
                    .pixel(x, y)
                    .iter()
                    .zip(recording_rgba)
                    .all(|(actual, expected)| actual.abs_diff(expected) <= 6)
            })
        })
    };
    assert!(
        !corner_has_recording(&mut session),
        "the idle microphone button already showed a recording dot"
    );
    let _recording = server.start_recording();
    session.wait_for(
        "the microphone recording dot to draw via the doorbell",
        |session| corner_has_recording(session),
    );
    assert_eq!(
        session.clock().elapsed(),
        Duration::ZERO,
        "the doorbell drew the recording dot without moving the session clock"
    );
}

/// A recording the server has announced and not yet listed lights the amber
/// "unsure" notice, which the list then turns red with no input and no step of
/// the clock. [`HeadlessSession::recording_notice`] is the red one alone, so
/// what it waits for is a notice whose pixels stay.
#[test]
fn the_recording_notice_is_not_taken_for_shown_before_the_server_has_listed_it() {
    seeddesk_test_seal::seal_test!();
    let server = SoundServer::start("SeedDeskStatusOutput", 40);
    let mut session = HeadlessSession::start_default();
    session.enable_software_rendering();
    reads(
        &mut session,
        "Microphone",
        "Microphone: Headless microphone · nothing is recording",
    );
    let notice_pixels = |session: &mut HeadlessSession, button: Rect| {
        let frame = session.render_output("Virtual-1");
        (button.y..button.bottom())
            .flat_map(|y| (button.x..button.right()).map(move |x| (x, y)))
            .map(|(x, y)| frame.pixel(x as u32, y as u32))
            .collect::<Vec<_>>()
    };

    server.hold_recording_lists();
    let _recording = server.start_recording();
    session.wait_for("the unsure microphone notice", |session| {
        !session
            .runtime
            .wayland
            .desktop_appearance
            .foreground
            .is_empty()
    });
    let (_, button) = status_button(&mut session, "Microphone").expect("a microphone button");
    let unsure = notice_pixels(&mut session, button);
    assert_eq!(
        session.recording_notice(),
        None,
        "a recording the server has not listed yet was taken for shown"
    );

    server.release_recording_lists();
    assert_eq!(session.wait_for_recording_notice(), button);
    assert_ne!(
        notice_pixels(&mut session, button),
        unsure,
        "the listed recording left the unsure notice standing"
    );
    assert_eq!(session.clock().elapsed(), Duration::ZERO);
}

/// Simulates a server past its client limit (accepting and closing every connection) and verifies
/// the microphone status stays unknown across retries, never falsely reporting 'nothing is
/// recording'.
#[test]
fn a_sound_server_that_turns_the_desktop_away_leaves_recording_unknown() {
    seeddesk_test_seal::seal_test!();
    let server = SoundServer::start("SeedDeskStatusOutput", 40);
    let mut session = HeadlessSession::start_default();
    reads(
        &mut session,
        "Microphone",
        "Microphone: Headless microphone · nothing is recording",
    );
    server.turn_away();
    reads(
        &mut session,
        "Microphone",
        "Microphone: The sound server has not said whether a program is recording",
    );
}

/// A session with nothing listening at the sound server's address says there
/// is no sound server, rather than that it is still waiting for an answer.
#[test]
fn a_session_with_no_sound_server_says_so_at_the_microphone() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    reads(
        &mut session,
        "Microphone",
        "Microphone: No sound server is answering",
    );
}

/// The display button, once the bar has settled enough for it to take a
/// press: a bar whose buttons have just moved stays inactive for half a
/// second, so a bar still settling is given it on the session's clock.
fn display_button(session: &mut HeadlessSession) -> WidgetInventoryNode {
    for _ in 0..=10 {
        let inventory = session.inventory();
        let (_, button) = inventory.one("the display button", |node| {
            node.role == "button"
                && (node.label == "Display settings"
                    || node.label.starts_with("Display settings: "))
        });
        if button.interaction.enabled {
            return button.clone();
        }
        session.advance(Duration::from_millis(100));
    }
    panic!("the display button never took a press");
}

/// Whether the display settings stand open: the Displays & Power panel with its
/// Apply button, which is this desktop's own and carries a label of its own.
fn settings_open(session: &mut HeadlessSession) -> bool {
    let inventory = session.inventory();
    let panels = inventory.all(|node| node.role == "panel" && node.label == "Displays & Power");
    let applies = inventory.all(|node| node.role == "button" && node.label == "Apply");
    match (panels.as_slice(), applies.as_slice()) {
        ([], []) => false,
        ([(panel, _)], [(_, apply)]) => {
            assert!(
                inventory.descends_from(apply, *panel) && apply.interaction.enabled,
                "the Displays & Power panel's Apply is not the panel's own, or takes no press"
            );
            true
        }
        _ => panic!(
            "the display settings stand half open: {} panels, {} Apply buttons",
            panels.len(),
            applies.len()
        ),
    }
}

/// The display button opens this desktop's own display settings, and a
/// second press on it puts them away again, as the tray item it replaced
/// did.
#[test]
fn the_display_button_opens_the_display_settings_and_puts_them_away_again() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    assert!(
        !settings_open(&mut session),
        "a session began with its settings open"
    );

    let button = display_button(&mut session);
    session.click(centre(&button));
    assert!(
        settings_open(&mut session),
        "the display button did not open the display settings"
    );

    let button = display_button(&mut session);
    session.click(centre(&button));
    assert!(
        !settings_open(&mut session),
        "the display button did not put the display settings away again"
    );
}

/// Settings stages an arrangement and colors with the running desktop, whose own question over
/// every display decides about them, and no other program can.
#[test]
fn settings_changes_the_displays_through_the_desktops_own_question() {
    use super::display_confirmation::{button, close, inventory, keep, trial, trial_dialogs};
    seeddesk_test_seal::seal_test!();
    let displays = [
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1280, 800),
    ];
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&displays)
            .application(StandIn::seedterm())
            .application(StandIn::settings())
            .home_file("not-a-profile.icc", "words"),
    );
    let picture = session.directory().join("home/not-a-profile.icc");
    let [terminal, settings] = ["SeedTerm", "Settings"].map(|name| {
        session.tap(keys::LEFT_META);
        session.type_text(name);
        match session.launch_start_menu_entry(name) {
            HeadlessLaunch::Started(launch) => launch,
            other => panic!("the Start menu did not open {name}: {other:?}"),
        }
    });
    let request = |operation: &str, mut rest: Value| {
        rest["service"] = json!("display_settings");
        rest["version"] = json!(1);
        rest["operation"] = json!(operation);
        rest
    };
    let query = request("query", json!({}));
    let before: Value = session.ask_desktop_service(&settings, &query);
    assert_eq!(before["displays"][1]["place"]["side"], "right", "{before}");
    let stage = request(
        "stage_displays",
        json!({"display": "B", "edit": {"edit": "place", "side": "below", "beside": "A"}}),
    );
    let refused: Value = session.ask_desktop_service(&terminal, &stage);
    assert_eq!(refused["result"], "refused", "{refused}");

    let staged: Value = session.ask_desktop_service(&settings, &stage);
    assert_eq!(staged["displays"][1]["y"], 800, "{staged}");
    let layout = session.layout();
    let stored = session.stored();
    let apply = request("apply_displays", json!({"draft": staged["draft"]}));
    let settled = |session: &mut HeadlessSession| {
        let mut answer = Value::Null;
        session.wait_for("the desktop to settle", |session| {
            answer = session.ask_desktop_service(&settings, &query);
            answer["settling"] == false
        });
        answer
    };
    for kept in [false, true] {
        let answer: Value = session.ask_desktop_service(&settings, &apply);
        assert_eq!(answer["settling"], true, "{answer}");
        let question = trial(&mut session);
        assert_eq!(session.layout()[1].y, 800, "it is tried at once");
        assert_eq!(session.stored(), stored, "and kept only when answered");
        if kept {
            keep(&mut session, &question, false);
        } else {
            let shown = inventory(&mut session);
            let dialog = trial_dialogs(&shown, &question)[0];
            session.click(centre(&button(&shown, dialog, "Revert")));
        }
        let answer = settled(&mut session);
        assert_eq!(answer["outcome"], if kept { "kept" } else { "reverted" });
        assert_eq!(session.layout() == layout, !kept);
        if !kept {
            close(&mut session, &question, false);
        }
    }
    assert_ne!(session.stored(), stored);

    // Colors are prepared by a renderer before they are tried.
    session.enable_software_rendering();
    let warmer = request(
        "set_color",
        json!({"mode": "manual", "kelvin": 3000, "start_minute": 1200, "end_minute": 420,
               "temporary": "follow"}),
    );
    let answer: Value = session.ask_desktop_service(&settings, &warmer);
    assert_eq!(answer["settling"], true, "{answer}");
    let question = trial(&mut session);
    keep(&mut session, &question, false);
    let answer = settled(&mut session);
    assert_eq!(answer["color"]["mode"], "manual");
    assert_eq!(answer["color"]["warm"], true);

    // The running desktop reads the file itself, and says what was wrong with it.
    let import = request(
        "import_icc",
        json!({"display": "A", "path": picture.as_os_str().as_encoded_bytes()}),
    );
    let answer: Value = session.ask_desktop_service(&settings, &import);
    assert_eq!(answer["color"]["importing"], "A", "{answer}");
    let answer = settled(&mut session);
    assert!(
        answer["problems"][0]
            .as_str()
            .is_some_and(|problem| problem.starts_with("This profile cannot be used.")),
        "{answer}"
    );
}

struct Subscription {
    call: ServiceCall,
}

impl Subscription {
    fn open(session: &mut HeadlessSession, launch: &StartedLaunch) -> Self {
        let call = session.call_desktop_service_json(
            launch,
            &json!({"operation": "subscribe", "service": "app_activation", "version": 1}),
        );
        let subscription = Self { call };
        assert_eq!(
            subscription.next(session),
            json!({"event": "ready", "version": 1}),
            "the desktop did not stand the subscription"
        );
        subscription
    }

    fn next(&self, session: &mut HeadlessSession) -> Value {
        session.answer_json(&self.call)
    }

    fn told(&self, session: &mut HeadlessSession, section: &str, device: &str, what: &str) {
        assert_eq!(
            self.next(session),
            json!({"event": "show", "version": 1, "section": section, "device": device}),
            "{what}"
        );
    }
}

fn settings_launches(session: &HeadlessSession) -> Vec<StartedLaunch> {
    session
        .launches()
        .iter()
        .map(|launch| match launch {
            HeadlessLaunch::Started(launch) => launch.clone(),
            HeadlessLaunch::Refused {
                application_id,
                reason,
            } => panic!("the desktop refused to launch {application_id}: {reason}"),
        })
        .filter(|launch| launch.application_id == SETTINGS)
        .collect()
}

/// Repeated sound-button clicks during an in-flight launch coalesce into one Settings launch,
/// showing `outputs` for the default device. Once open, clicking microphone or sound raises/focuses
/// the existing window and switches sections without relaunching, and `Alt+F4` requests close.
#[test]
fn the_sound_and_microphone_buttons_reach_one_settings_and_name_its_section() {
    seeddesk_test_seal::seal_test!();
    let _server = SoundServer::start("SeedDeskStatusOutput", 40);
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display().application(StandIn::settings()),
    );
    // Each button reveals the device it read, so both have to have read one.
    let sound = reads(
        &mut session,
        "Sound output",
        "Sound output: SeedDeskStatusOutput · 40%",
    );
    let microphone = reads(
        &mut session,
        "Microphone",
        "Microphone: Headless microphone · nothing is recording",
    );

    // A second press while the launch is on its way is the same press.
    session.click(middle(sound));
    session.click(middle(sound));
    let launches = settings_launches(&session);
    let [launch] = launches.as_slice() else {
        panic!("two presses did not make exactly one launch of Settings: {launches:?}");
    };
    assert!(
        launch.desktop_initiated,
        "the sound button's launch was not the desktop's own"
    );

    // The section was parked for the window that is on its way, and handed
    // to it the moment it listens.
    let subscription = Subscription::open(&mut session, launch);
    subscription.told(
        &mut session,
        "outputs",
        "headless_output",
        "a launch was not told to show the output the sound button read",
    );

    let mut audio = session.connect_launch(launch);
    let window = audio.create_window(&mut session, "Settings", (1280, 800), None);
    let id = session.window_id("Settings");
    audio.minimize(&mut session, window);
    session.roundtrip(&mut audio);
    assert!(
        !session.in_front(id) && !audio.has_keyboard(window),
        "putting Settings away left it in front with the keyboard"
    );

    session.click(middle(microphone));
    session.roundtrip(&mut audio);
    subscription.told(
        &mut session,
        "inputs",
        "headless_microphone",
        "the open window was not told to show the microphone the button read, \
         or was told something else first",
    );
    assert!(
        session.in_front(id) && audio.has_keyboard(window),
        "the microphone button did not bring Settings back with the keyboard"
    );

    session.click(middle(sound));
    session.roundtrip(&mut audio);
    subscription.told(
        &mut session,
        "outputs",
        "headless_output",
        "the open window was not told to show its outputs again",
    );
    assert_eq!(
        settings_launches(&session).len(),
        1,
        "a press on a button whose window stands started Settings again"
    );

    session.chord(&[keys::ALT], keys::F4);
    session.roundtrip(&mut audio);
    assert!(
        audio.state.windows[window].close_requested,
        "Alt+F4 did not ask Settings to close"
    );
}

#[test]
fn a_section_relay_reaches_the_same_settings_instance_as_the_raised_catalog_window() {
    seeddesk_test_seal::seal_test!();
    let _server = SoundServer::start("SeedDeskStatusOutput", 40);
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display().application(StandIn::settings()),
    );
    let sound = reads(
        &mut session,
        "Sound output",
        "Sound output: SeedDeskStatusOutput · 40%",
    );
    session.tap(keys::LEFT_META);
    session.type_text("Settings");
    let HeadlessLaunch::Started(first) = session.launch_start_menu_entry("Settings") else {
        panic!("first Settings launch");
    };
    let _first_subscription = Subscription::open(&mut session, &first);
    let mut first_window = session.connect_launch(&first);
    let first_id = first_window.create_window(&mut session, "Settings A", (640, 480), None);
    session.tap(keys::LEFT_META);
    session.type_text("Settings");
    let HeadlessLaunch::Started(second) = session.launch_start_menu_entry("Settings") else {
        panic!("second Settings launch");
    };
    let second_subscription = Subscription::open(&mut session, &second);
    let mut second_window = session.connect_launch(&second);
    let second_id = second_window.create_window(&mut session, "Settings B", (640, 480), None);
    session.click(middle(sound));
    session.roundtrip(&mut first_window);
    session.roundtrip(&mut second_window);
    second_subscription.told(
        &mut session,
        "outputs",
        "headless_output",
        "the raised instance must receive Show",
    );
    assert!(second_window.has_keyboard(second_id));
    assert!(!first_window.has_keyboard(first_id));
    assert_eq!(settings_launches(&session).len(), 2);
}

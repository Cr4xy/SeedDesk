//! Time & Region on a headless session: the bar clock's own settings, the
//! language and region Settings asks the desktop for, and what each later
//! launch and the next session are given of them.
//!
//! These are what the desktop VM layer's retired `time-region` case proved on
//! a guest by pressing through the shell's panels and two real control
//! applications, whose pages Settings now carries, and reading the broker's
//! store over SSH. Here the panels are pressed where the semantic UI inventory
//! says they stand, Settings is a stand-in whose half of the conversation —
//! the `locale` service over the broker's application-service relay — the
//! test speaks for it, and every choice is read back from the broker's durable
//! store, from the launches the desktop makes and from the session a restart
//! brings up.
//!
//! What Settings does with the answer it is given is its own tests': the
//! language page's
//! `observation_never_writes_and_region_language_and_previews_remain_independent`
//! (its choices, the German page and its previews), the time page's
//! `a_zone_found_by_search_is_applied_through_timedated_and_shown_after_a_restart`
//! (the machine's time zone, which the guest set through timedated). The
//! clock in the machine's zone is the harness's own zone here
//! (`HarnessClock::set_utc_offset`), which the broker converts local time in
//! exactly as it would the machine's.

use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::*;
use serde_json::{json, Value};

const SETTINGS: &str = "settings";
/// A program with no standing in the person's choices, which may read them
/// and change none, and whose launches show what every later launch is given.
const CALCULATOR: &str = "calculator";

/// A session whose bar shows its clock: the clock is on the bar once the
/// desktop has been told the time, which a live session's tick source does
/// on the first wall second.
fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::settings())
            .application(StandIn::repository(CALCULATOR, "Calculator", (400, 560))),
    );
    session.run_the_bar_clock();
    session.advance(Duration::from_secs(1));
    session
}

fn inventory(session: &mut HeadlessSession) -> Inventory {
    session.inventory()
}

fn shown(inventory: &Inventory) -> Vec<(String, String)> {
    inventory
        .desktop()
        .iter()
        .map(|node| (node.role.clone(), node.label.clone()))
        .collect()
}

/// Waits for the bar clock to become clickable: a bar whose buttons shifted (e.g., clock grew wider
/// on language change) stays inactive for 0.5 s, advanced via the session clock.
fn clock_button(session: &mut HeadlessSession) -> WidgetInventoryNode {
    for _ in 0..=10 {
        let inventory = inventory(session);
        let (_, button) = inventory.one("the bar's clock", |node| {
            node.role == "button" && (node.label == "Clock" || node.label.starts_with("Clock: "))
        });
        if button.interaction.enabled {
            return button.clone();
        }
        session.advance(Duration::from_millis(100));
    }
    panic!("the bar's clock never took a press");
}

struct Panel {
    title: String,
    rows: Vec<WidgetInventoryNode>,
    /// What the panel shows above its rows: the clock's time and date, or
    /// the calendar's week numbering.
    preview: Option<String>,
}

impl Panel {
    fn labels(&self) -> Vec<&str> {
        self.rows.iter().map(|row| row.label.as_str()).collect()
    }

    fn row(&self, label: &str) -> &WidgetInventoryNode {
        let found = self
            .rows
            .iter()
            .filter(|row| row.label == label)
            .collect::<Vec<_>>();
        assert_eq!(
            found.len(),
            1,
            "the {} panel does not offer {label:?} exactly once: {:?}",
            self.title,
            self.labels()
        );
        found[0]
    }
}

fn panel(session: &mut HeadlessSession) -> Panel {
    let inventory = inventory(session);
    let outputs = inventory.outputs();
    let [output] = outputs.as_slice() else {
        panic!(
            "a session on one display has {} output scopes",
            outputs.len()
        );
    };
    let (_, modal, _) = Inventory::scope(output);
    let modal = modal
        .unwrap_or_else(|| panic!("no panel stands over the display: {:?}", shown(&inventory)));
    let (panel, _) = inventory.one("the open panel", |node| {
        node.role == "panel" && node.control_id.as_deref() == Some(modal.identity.as_str())
    });
    let prefix = format!("{}:row:", modal.identity);
    let mut rows = inventory
        .all(|node| {
            node.role == "button"
                && node
                    .control_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with(&prefix))
        })
        .into_iter()
        .map(|(_, node)| node.clone())
        .collect::<Vec<_>>();
    rows.sort_by_key(|node| {
        node.control_id.as_deref().expect("a row names its place")[prefix.len()..]
            .parse::<usize>()
            .expect("a row's place is a number")
    });
    let preview = inventory
        .all(|node| node.role == "text" && inventory.descends_from(node, panel))
        .first()
        .map(|(_, node)| node.label.clone());
    Panel {
        title: modal.title,
        rows,
        preview,
    }
}

fn open_clock_settings(session: &mut HeadlessSession) -> Panel {
    let clock = clock_button(session);
    session.secondary_click(centre(&clock));
    panel(session)
}

fn open_calendar_settings(session: &mut HeadlessSession) -> Panel {
    let clock = clock_button(session);
    session.click(centre(&clock));
    let inventory = inventory(session);
    let (calendar, _) = inventory.one("the calendar", |node| {
        node.role == "panel" && node.label == "Calendar"
    });
    let (_, settings) = inventory.one("the calendar's settings button", |node| {
        node.role == "button"
            && node.label == "Calendar settings"
            && inventory.descends_from(node, calendar)
    });
    let at = centre(settings);
    session.click(at);
    panel(session)
}

fn press(session: &mut HeadlessSession, label: &str) {
    let open = panel(session);
    let at = centre(open.row(label));
    session.click(at);
}

fn close(session: &mut HeadlessSession, close: &str) {
    press(session, close);
    let inventory = inventory(session);
    let outputs = inventory.outputs();
    assert!(
        outputs
            .iter()
            .all(|output| Inventory::scope(output).1.is_none()),
        "Close left a panel standing: {:?}",
        shown(&inventory)
    );
}

fn stored_locale(session: &HeadlessSession) -> Value {
    session
        .stored()
        .and_then(|stored| stored.pointer("/generation/locale").cloned())
        .unwrap_or(Value::Null)
}

/// Adoption and the locale reply precede the asynchronous disk write. Keep
/// its exact expected value fixed while the real writer finishes.
fn await_stored_locale(session: &mut HeadlessSession, expected: &Value) {
    await_stored_locale_observing(session, expected, |_| {});
}

/// The held-writer control releases its write only after a real pending sample.
fn await_stored_locale_observing(
    session: &mut HeadlessSession,
    expected: &Value,
    mut observed: impl FnMut(&Value),
) {
    session.wait_for(
        "the exact locale choices to reach the durable store",
        |session| {
            let stored = stored_locale(session);
            let saved = stored == *expected;
            observed(&stored);
            saved
        },
    );
}

fn stored_besides_locale(session: &HeadlessSession) -> Value {
    let mut generation = session
        .stored()
        .and_then(|stored| stored.get("generation").cloned())
        .unwrap_or(Value::Null);
    if let Some(generation) = generation.as_object_mut() {
        generation.remove("locale");
    }
    generation
}

fn locale(session: &mut HeadlessSession, launch: &StartedLaunch, change: Option<Value>) -> Value {
    session.ask_desktop_service(
        launch,
        &json!({"service": "locale", "version": 1, "change": change}),
    )
}

fn preferences(answer: Value) -> Value {
    assert_eq!(
        answer.get("result").and_then(Value::as_str),
        Some("preferences"),
        "the desktop did not answer with the person's preferences: {answer}"
    );
    answer["preferences"].clone()
}

fn launched_since(
    session: &mut HeadlessSession,
    before: usize,
    application: &str,
) -> StartedLaunch {
    match &session.launches()[before..] {
        [HeadlessLaunch::Started(launch)] if launch.application_id == application => launch.clone(),
        other => panic!("expected one launch of {application}, and the desktop made {other:?}"),
    }
}

/// Opens a menu entry via search and expects one launch; the shared activation helper waits through
/// asynchronous catalog changes before recording the launch.
fn open_from_the_menu(
    session: &mut HeadlessSession,
    query: &str,
    label: &str,
    application: &str,
) -> StartedLaunch {
    let before = session.launches().len();
    session.tap(keys::LEFT_META);
    session.type_text(query);
    session.launch_start_menu_entry(label);
    launched_since(session, before, application)
}

fn locale_environment(launch: &StartedLaunch) -> BTreeMap<String, String> {
    [
        "SEEDDESK_LANGUAGE",
        "SEEDDESK_REGION",
        "LANGUAGE",
        "LC_MESSAGES",
        "LC_TIME",
        "LC_NUMERIC",
        "LC_MONETARY",
        "LC_MEASUREMENT",
    ]
    .into_iter()
    .filter_map(|name| {
        launch.environment.get(name).map(|value| {
            (
                name.to_owned(),
                value.to_str().expect("a locale value is text").to_owned(),
            )
        })
    })
    .collect()
}

fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn the_first_clock_and_launches_share_the_region_saved_from_the_login() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .config_file(
                "login-environment",
                "LANG=de_DE.UTF-8\nLC_TIME=es_US.UTF-8\n",
            )
            .application(StandIn::settings())
            .application(StandIn::generation("mutator")),
    );
    session.run_the_bar_clock();
    session.advance(Duration::from_secs(1));
    let clock = open_clock_settings(&mut session).preview.unwrap();
    assert!(
        clock.contains("PM") && clock.ends_with("01/01/2026"),
        "{clock}"
    );
    close(&mut session, "Close");

    let settings = open_from_the_menu(&mut session, "settings", "Settings", SETTINGS);
    let first = preferences(locale(&mut session, &settings, None));
    assert_eq!(first["region"], "united-states");
    assert_eq!(first["language"], "english");
    assert_eq!(first["language_selected"], false);
    await_stored_locale(&mut session, &first);
    let before = session.launches().len();
    session.chord(&[keys::LEFT_META], keys::A);
    let mutator = launched_since(&mut session, before, "mutator");
    for launch in [&settings, &mutator] {
        let environment = &launch.environment;
        let published =
            serde_json::from_slice(environment["SEEDDESK_LOCALE_PREFERENCES"].as_encoded_bytes())
                .unwrap();
        assert_eq!(preferences(published), first);
        assert_eq!(environment["LC_TIME"], "en_US.UTF-8");
        assert_eq!(environment["LC_NUMERIC"], "en_US.UTF-8");
    }
    let path = session
        .directory()
        .join("home/.config/seeddesk/locale.json");
    session.wait_for(
        "the initial region to reach applications following the file",
        |_| {
            fs::read(&path)
                .ok()
                .is_some_and(|bytes| preferences(serde_json::from_slice(&bytes).unwrap()) == first)
        },
    );

    // The session changes but the saved region, then an explicit return to
    // fixed formats, survive the next login.
    seeddesk_atomic_file::write(
        session.directory().join("config/login-environment"),
        "LANG=de_DE",
    )
    .unwrap();
    let mut session = session.restart();
    let settings = open_from_the_menu(&mut session, "settings", "Settings", SETTINGS);
    assert_eq!(preferences(locale(&mut session, &settings, None)), first);
    let fixed = preferences(locale(
        &mut session,
        &settings,
        Some(json!({"preference": "region", "value": null})),
    ));
    assert_eq!(fixed["region"], Value::Null);
    await_stored_locale(&mut session, &fixed);
    let mut session = session.restart();
    let settings = open_from_the_menu(&mut session, "settings", "Settings", SETTINGS);
    assert_eq!(preferences(locale(&mut session, &settings, None)), fixed);
    assert!(locale_environment(&settings).is_empty());
}

#[test]
fn an_earlier_profile_keeps_fixed_formats_even_if_settings_were_never_saved() {
    seeddesk_test_seal::seal_test!();
    let old = HeadlessStart::default_display()
        .config_file("login-environment", "LC_ALL=en_US.UTF-8")
        .application(StandIn::settings());
    let stored = |generation: Value| {
        old.clone().store(
            serde_json::to_vec(&json!({
                "schema": DESKTOP_STORE_SCHEMA, "displays": [], "generation": generation
            }))
            .unwrap(),
        )
    };
    for start in [
        old.clone().home_file(
            ".config/seeddesk/locale.json",
            br#"{"result":"preferences","version":1,"preferences":{}}"#.to_vec(),
        ),
        stored(json!({"hidden_bars": []})),
        stored(json!({"hidden_bars": [], "locale": {}})),
        stored(Value::Null),
        old.clone().store(b"damaged".to_vec()),
    ] {
        let mut session = HeadlessSession::start_with(start);
        let settings = open_from_the_menu(&mut session, "settings", "Settings", SETTINGS);
        assert!(locale_environment(&settings).is_empty());
        assert_eq!(
            preferences(locale(&mut session, &settings, None))["region"],
            Value::Null
        );
    }
}

/// Clock hour format and calendar first-weekday choices persist across restarts; opening a panel or
/// restoring the next session must not perform extra store writes.
#[test]
fn the_clock_and_calendar_choices_are_stored_and_shown_again_by_the_next_session() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let before = session.stored();

    let clock = open_clock_settings(&mut session);
    assert_eq!(clock.title, "Clock settings");
    assert_eq!(
        clock.labels(),
        [
            "● Use regional default",
            "○ 12-hour clock",
            "○ 24-hour clock",
            "● Show seconds",
            "● Show date",
            "○ Show weekday",
            "Reset date and time details to regional defaults",
            "Date and time...",
            "Close",
        ],
        "the clock settings did not open on the regional defaults"
    );
    assert_eq!(
        session.stored(),
        before,
        "opening the clock settings stored something"
    );

    press(&mut session, "○ 12-hour clock");
    let clock = panel(&mut session);
    assert_eq!(clock.row("● 12-hour clock").label, "● 12-hour clock");
    assert_eq!(
        clock.row("○ Use regional default").label,
        "○ Use regional default"
    );
    let expected = session.runtime.wayland.desktop_persistent_state["locale"].clone();
    await_stored_locale(&mut session, &expected);
    assert_eq!(stored_locale(&session)["hour_cycle"], json!("twelve"));
    close(&mut session, "Close");

    let calendar = open_calendar_settings(&mut session);
    assert_eq!(calendar.title, "Calendar settings");
    let chosen = stored_locale(&session);
    press(&mut session, "○ Wednesday");
    assert_eq!(panel(&mut session).row("● Wednesday").label, "● Wednesday");
    let mut expected = chosen;
    expected["first_weekday"] = json!("wednesday");
    await_stored_locale(&mut session, &expected);
    assert_eq!(
        stored_locale(&session),
        expected,
        "choosing Wednesday stored something besides the first weekday"
    );
    close(&mut session, "Close");

    let stored = session.stored();
    let mut session = session.restart();
    session.run_the_bar_clock();
    session.advance(Duration::from_secs(1));
    assert_eq!(session.stored(), stored, "the restart changed the store");
    let clock = open_clock_settings(&mut session);
    clock.row("● 12-hour clock");
    close(&mut session, "Close");
    let calendar = open_calendar_settings(&mut session);
    calendar.row("● Wednesday");
    close(&mut session, "Close");
    assert_eq!(
        session.stored(),
        stored,
        "opening the panels of the next session stored something"
    );
}

/// Clock's "Date and time..." launches Settings focused on its time page over the service relay;
/// unprivileged apps can read locale choices without storing anything, while their change requests
/// are refused (only Settings may mutate them).
#[test]
fn date_and_time_opens_settings_on_its_time_page_and_another_program_changes_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    open_clock_settings(&mut session);
    press(&mut session, "○ 12-hour clock");
    let expected = session.runtime.wayland.desktop_persistent_state["locale"].clone();
    await_stored_locale(&mut session, &expected);

    let before = session.launches().len();
    press(&mut session, "Date and time...");
    let launch = launched_since(&mut session, before, SETTINGS);
    assert!(
        launch.desktop_initiated,
        "Date and time... was not the desktop's own launch"
    );
    let inventory = inventory(&mut session);
    assert!(
        inventory
            .outputs()
            .iter()
            .all(|output| Inventory::scope(output).1.is_none()),
        "the clock settings stayed open over the launch: {:?}",
        shown(&inventory)
    );
    let subscription = session.call_desktop_service_json(
        &launch,
        &json!({"operation": "subscribe", "service": "app_activation", "version": 1}),
    );
    let told = |session: &mut HeadlessSession| -> Value { session.answer_json(&subscription) };
    assert_eq!(told(&mut session), json!({"event": "ready", "version": 1}));
    assert_eq!(
        told(&mut session),
        json!({"event": "show", "version": 1, "section": "time", "device": null}),
        "Settings was not asked for its time page"
    );
    let mut time = session.connect_launch(&launch);
    let window = time.create_window(&mut session, "Settings", (1280, 800), None);
    session.roundtrip(&mut time);
    let id = session.window_id("Settings");
    assert!(
        session.in_front(id) && time.has_keyboard(window),
        "Settings did not open in front with the keyboard"
    );

    let other = open_from_the_menu(&mut session, "calc", "Calculator", CALCULATOR);
    let stored = session.stored();
    let read = preferences(locale(&mut session, &other, None));
    assert_eq!(read["hour_cycle"], json!("twelve"));
    assert_eq!(read, stored_locale(&session));
    let refused = locale(
        &mut session,
        &other,
        Some(json!({"preference": "hour_cycle", "value": "twenty_four"})),
    );
    assert_eq!(
        refused.get("result").and_then(Value::as_str),
        Some("unavailable"),
        "a program that is not Settings was allowed to change the person's choices: {refused}"
    );
    assert_eq!(
        session.stored(),
        stored,
        "another program's reading and refused change stored something"
    );
}

/// Locale changes via Settings preserve clock overrides and keyboard layout, localize shell panels
/// and new launches (with "Datum und Uhrzeit…" reusing the existing Settings window), support mixed
/// language/region formats, and restore on restart without writing on read.
#[test]
fn language_and_region_keep_the_clocks_choices_and_reach_the_shell_and_every_later_launch() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    open_clock_settings(&mut session);
    press(&mut session, "○ 12-hour clock");
    close(&mut session, "Close");
    open_calendar_settings(&mut session);
    press(&mut session, "○ Wednesday");
    close(&mut session, "Close");

    let settings = open_from_the_menu(&mut session, "settings", "Settings", SETTINGS);
    assert!(
        locale_environment(&settings).is_empty(),
        "a first login's launch was given a language nobody chose: {:?}",
        locale_environment(&settings)
    );
    let mut window = session.connect_launch(&settings);
    let surface = window.create_window(&mut session, "Settings", (1280, 800), None);
    session.roundtrip(&mut window);
    assert!(
        window.has_keyboard(surface),
        "Settings did not open with the keyboard"
    );
    let keymaps = window.state.keymaps.clone();
    assert!(
        !keymaps.is_empty(),
        "the window's keyboard was sent no keymap"
    );
    let expected = session.runtime.wayland.desktop_persistent_state["locale"].clone();
    await_stored_locale(&mut session, &expected);
    let others = stored_besides_locale(&session);

    let region = preferences(locale(
        &mut session,
        &settings,
        Some(json!({"preference": "region", "value": "germany"})),
    ));
    assert_eq!(region["region"], json!("germany"));
    assert_eq!(region["language"], json!("english"));
    assert_eq!(
        (&region["hour_cycle"], &region["first_weekday"]),
        (&json!("twelve"), &json!("wednesday")),
        "choosing a region dropped the clock's own choices: {region}"
    );
    await_stored_locale(&mut session, &region);
    assert_eq!(region, stored_locale(&session));

    let german = preferences(locale(
        &mut session,
        &settings,
        Some(json!({"preference": "language", "value": "german"})),
    ));
    assert_eq!(german["language"], json!("german"));
    assert_eq!(german["hour_cycle"], json!("twelve"));
    await_stored_locale(&mut session, &german);
    assert_eq!(german, stored_locale(&session));
    session.roundtrip(&mut window);
    assert_eq!(
        window.state.keymaps, keymaps,
        "choosing a language sent the keyboard another keymap"
    );
    assert_eq!(
        stored_besides_locale(&session),
        others,
        "a language or region choice stored something besides the locale"
    );

    let clock = open_clock_settings(&mut session);
    assert_eq!(clock.title, "Uhreinstellungen");
    clock.row("● 12-Stunden-Anzeige");
    let before = session.launches().len();
    press(&mut session, "Datum und Uhrzeit…");
    session.roundtrip(&mut window);
    assert_eq!(
        session.launches().len(),
        before,
        "Datum und Uhrzeit… started a second Settings beside the one that stands"
    );
    assert!(
        session.in_front(session.window_id("Settings")),
        "Datum und Uhrzeit… did not bring the Settings window that stands to the front"
    );
    let later = open_from_the_menu(&mut session, "calc", "Calculator", CALCULATOR);
    assert_eq!(
        locale_environment(&later),
        environment(&[
            ("SEEDDESK_LANGUAGE", "de"),
            ("LANGUAGE", "de"),
            ("LC_MESSAGES", "de_DE.UTF-8"),
            ("SEEDDESK_REGION", "de-DE"),
            ("LC_TIME", "de_DE.UTF-8"),
            ("LC_NUMERIC", "de_DE.UTF-8"),
            ("LC_MONETARY", "de_DE.UTF-8"),
            ("LC_MEASUREMENT", "de_DE.UTF-8"),
        ]),
        "a later launch was not started in German with German formats"
    );
    let calendar = open_calendar_settings(&mut session);
    assert_eq!(calendar.title, "Kalendereinstellungen");
    close(&mut session, "Schließen");

    let english = preferences(locale(
        &mut session,
        &settings,
        Some(json!({"preference": "language", "value": "english"})),
    ));
    assert_eq!(
        (&english["language"], &english["region"]),
        (&json!("english"), &json!("germany"))
    );
    await_stored_locale(&mut session, &english);
    let again = open_from_the_menu(&mut session, "calc", "Calculator", CALCULATOR);
    assert_eq!(
        locale_environment(&again),
        environment(&[
            ("SEEDDESK_LANGUAGE", "en"),
            ("LANGUAGE", "en"),
            ("LC_MESSAGES", "en_GB.UTF-8"),
            ("SEEDDESK_REGION", "de-DE"),
            ("LC_TIME", "de_DE.UTF-8"),
            ("LC_NUMERIC", "de_DE.UTF-8"),
            ("LC_MONETARY", "de_DE.UTF-8"),
            ("LC_MEASUREMENT", "de_DE.UTF-8"),
        ]),
        "the next launch was not given English messages with German formats"
    );

    let clock = open_clock_settings(&mut session);
    assert_eq!(clock.title, "Clock settings");
    press(&mut session, "○ 24-hour clock");
    close(&mut session, "Close");
    let mut expected = english;
    expected["hour_cycle"] = json!("twenty_four");
    await_stored_locale(&mut session, &expected);
    let chosen = stored_locale(&session);
    assert_eq!(
        (
            &chosen["language"],
            &chosen["region"],
            &chosen["hour_cycle"],
            &chosen["first_weekday"]
        ),
        (
            &json!("english"),
            &json!("germany"),
            &json!("twenty_four"),
            &json!("wednesday")
        )
    );

    let stored = session.stored();
    let mut session = session.restart();
    session.run_the_bar_clock();
    session.advance(Duration::from_secs(1));
    let settings = open_from_the_menu(&mut session, "settings", "Settings", SETTINGS);
    assert_eq!(
        preferences(locale(&mut session, &settings, None)),
        chosen,
        "the next session read the person's choices back differently"
    );
    open_clock_settings(&mut session).row("● 24-hour clock");
    close(&mut session, "Close");
    open_calendar_settings(&mut session).row("● Wednesday");
    close(&mut session, "Close");
    assert_eq!(
        session.stored(),
        stored,
        "reading the choices in the next session stored something"
    );
}

/// The service can answer while its actual write is held. A persistence
/// assertion must observe that pending state and then the exact saved value.
#[test]
fn a_locale_persistence_assertion_waits_for_the_real_held_write() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let before = session.stored();
    let before_locale = stored_locale(&session);
    let (release, held) = std::sync::mpsc::channel();
    let writes = session.hold_store_writes(held);
    let settings = open_from_the_menu(&mut session, "settings", "Settings", SETTINGS);
    let chosen = preferences(locale(
        &mut session,
        &settings,
        Some(json!({"preference": "region", "value": "germany"})),
    ));
    assert_eq!(chosen["region"], json!("germany"));
    assert_ne!(before_locale, chosen);
    assert_eq!(session.stored(), before, "the held write reached the disk");
    assert!(
        !writes.outlasted.load(std::sync::atomic::Ordering::Acquire),
        "the locale reply waited for the disk"
    );

    let mut release = Some(release);
    let mut saw_saved = false;
    await_stored_locale_observing(&mut session, &chosen, |stored| {
        if let Some(release) = release.take() {
            assert_eq!(stored, &before_locale);
            assert_ne!(stored, &chosen);
            release.send(()).expect("the held write is still waiting");
        } else if stored == &chosen {
            saw_saved = true;
        }
    });
    assert!(release.is_none(), "the wait never observed the held write");
    assert!(
        saw_saved,
        "the wait returned without observing the saved choices"
    );
    assert!(!writes.outlasted.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(stored_locale(&session), chosen);

    let stored = session.stored();
    let mut session = session.restart();
    let settings = open_from_the_menu(&mut session, "settings", "Settings", SETTINGS);
    assert_eq!(preferences(locale(&mut session, &settings, None)), chosen);
    assert_eq!(session.stored(), stored, "the restart changed the store");
}

/// The clock shows the time of day in the machine's time zone, and follows
/// the zone when it changes while the session runs, as the guest's did when
/// Time Control changed it through timedated.
#[test]
fn the_clock_settings_show_the_time_of_day_in_the_machines_zone_and_follow_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.clock().set_utc_offset(3600);
    session.advance(Duration::from_secs(1));
    let clock = open_clock_settings(&mut session);
    assert_eq!(
        clock
            .preview
            .as_deref()
            .map(|preview| preview.split("  ").next()),
        Some(Some("13:00:02")),
        "the clock does not show noon UTC in a zone an hour east: {:?}",
        clock.preview
    );
    close(&mut session, "Close");

    session.clock().set_utc_offset(-5 * 3600 - 1800);
    session.advance(Duration::from_secs(1));
    let clock = open_clock_settings(&mut session);
    assert_eq!(
        clock
            .preview
            .as_deref()
            .map(|preview| preview.split("  ").next()),
        Some(Some("06:30:03")),
        "the clock did not follow the zone changed while it ran: {:?}",
        clock.preview
    );
}

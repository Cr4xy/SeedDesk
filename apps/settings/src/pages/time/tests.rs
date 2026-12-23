use crate::pages::time::service::{call_timeout, describe, TimeService};
use seeddesk_app_services::dbus::{daemon_listening, Error};
use seeddesk_app_storage::test_support::Directory;
use seeddesk_control_ui::Model;
use seeddesk_settings_ui::test_support::form_helpers::{edit, press, press_with, require_row};
use std::{
    io::Read,
    os::fd::AsFd,
    process::{Child, ChildStdout, Command, ExitStatus, Stdio},
    time::Duration,
};
struct Fixture {
    directory: Directory,
    bus: Option<Child>,
    bus_stdout: Option<ChildStdout>,
    service: Option<Child>,
    service_stdout: Option<ChildStdout>,
}
impl Fixture {
    fn new(mode: &str) -> Self {
        let directory = Directory::new(&format!("seeddesk-timedated-{mode}"));
        let socket = directory.join("bus");
        let mut fixture = Self {
            directory,
            bus: None,
            bus_stdout: None,
            service: None,
            service_stdout: None,
        };
        let mut bus = Command::new("/usr/bin/dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address"])
            .arg(format!("--address=unix:path={}", socket.display()))
            .env_remove("XDG_RUNTIME_DIR")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut bus_stdout = bus.stdout.take().expect("piped dbus-daemon stdout");
        fixture.bus = Some(bus);
        let listening = daemon_listening(&mut bus_stdout, &seeddesk_wait::Forever);
        fixture.bus_stdout = Some(bus_stdout);
        assert!(listening, "fixture bus exited before listening");

        let mut service = Command::new("/usr/bin/python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/timedated_fixture.py"
            ))
            .arg(format!("unix:path={}", socket.display()))
            .arg(mode)
            .arg(fixture.directory.join("calls"))
            .env_remove("XDG_RUNTIME_DIR")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut service_stdout = service.stdout.take().expect("piped timedated stdout");
        fixture.service = Some(service);
        let ready = Self::read_ready_line(&mut service_stdout, fixture.service.as_ref().unwrap());
        fixture.service_stdout = Some(service_stdout);
        assert_eq!(
            ready.as_deref().map(str::trim),
            Some("ready"),
            "fixture service exited before announcing readiness"
        );
        fixture
    }

    fn read_ready_line(stdout: &mut ChildStdout, child: &Child) -> Option<String> {
        let ended = seeddesk_wait::Process::of_child(child).unwrap();
        let mut bytes = Vec::new();
        while !bytes.contains(&b'\n') {
            let ready = seeddesk_wait::first_ready(
                &[
                    (stdout.as_fd(), seeddesk_wait::Interest::Readable),
                    (ended.as_fd(), seeddesk_wait::Interest::Readable),
                ],
                &seeddesk_wait::Forever,
            )
            .unwrap();
            match ready {
                Some(0) => {
                    let mut chunk = [0_u8; 256];
                    match stdout.read(&mut chunk) {
                        Ok(0) => return None,
                        Ok(read) => bytes.extend_from_slice(&chunk[..read]),
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => return None,
                    }
                }
                _ => return None,
            }
        }
        String::from_utf8(bytes).ok()
    }

    fn wait_service_exit(&mut self) -> ExitStatus {
        self.service
            .take()
            .expect("fixture service was already waited")
            .wait()
            .unwrap()
    }

    fn stop_bus(&mut self) {
        if let Some(mut bus) = self.bus.take() {
            let _ = bus.kill();
            let _ = bus.wait();
        }
        self.bus_stdout.take();
    }

    fn client(&self) -> TimeService {
        TimeService::connect(&self.directory.join("bus")).unwrap()
    }
    fn model(&self) -> crate::pages::time::model::Settings {
        let mut model = crate::pages::time::model::Settings::new();
        model.service_path = Some(self.directory.join("bus"));
        model
    }
    fn calls(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.directory.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for child in [&mut self.service, &mut self.bus].into_iter().flatten() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.service_stdout.take();
        self.bus_stdout.take();
    }
}
#[test]
fn timedated_observation_is_read_only_and_changes_cross_the_real_bus() {
    let fixture = Fixture::new("normal");
    let mut client = fixture.client();
    assert_eq!(client.status().unwrap().timezone, "Europe/Berlin");
    assert_eq!(client.zones().unwrap().len(), 3);
    assert!(fixture.calls().is_empty());
    client.timezone("UTC").unwrap();
    assert_eq!(client.status().unwrap().timezone, "UTC");
    client.ntp(true).unwrap();
    assert!(client.status().unwrap().ntp);
    assert!(!client.status().unwrap().synchronized);
    client.ntp(false).unwrap();
    client.time(1788770000123456).unwrap();
    assert_eq!(client.status().unwrap().microseconds, 1788770000123456);
    assert_eq!(
        fixture.calls(),
        vec![
            serde_json::json!(["SetTimezone", ["UTC", true]]),
            serde_json::json!(["SetNTP", [true, true]]),
            serde_json::json!(["SetNTP", [false, true]]),
            serde_json::json!(["SetTime", [1788770000123456_i64, false, true]])
        ]
    );
    drop(client);
    assert_eq!(fixture.client().status().unwrap().timezone, "UTC");
}
#[test]
fn policykit_refusal_is_not_success_and_keeps_authoritative_state() {
    let fixture = Fixture::new("deny");
    let mut client = fixture.client();
    assert!(client.timezone("UTC").unwrap_err().contains("denied"));
    assert_eq!(client.status().unwrap().timezone, "Europe/Berlin");
    assert!(client.ntp(true).unwrap_err().contains("denied"));
    assert!(!client.status().unwrap().ntp);
}
#[test]
fn service_loss_is_bounded_and_reported_as_uncertain() {
    assert_eq!(call_timeout("GetAll"), Duration::from_secs(5));
    assert_eq!(call_timeout("ListTimezones"), Duration::from_secs(5));
    assert_eq!(call_timeout("SetTimezone"), Duration::from_secs(90));
    assert_eq!(call_timeout("SetTime"), Duration::from_secs(90));

    let mut fixture = Fixture::new("disconnect");
    let mut client = fixture.client();
    let error = client.timezone("UTC").unwrap_err();
    assert!(error.contains("connection was lost"));
    assert!(error.contains("Refresh"));
    assert_eq!(
        fixture.calls(),
        vec![serde_json::json!(["SetTimezone", ["UTC", true]])]
    );
    assert!(
        fixture.wait_service_exit().success(),
        "disconnect fixture should exit cleanly when simulating service loss"
    );
    match client.last_error() {
        Some(Error::Remote { name, text }) => {
            assert_eq!(name, "org.freedesktop.DBus.Error.NoReply");
            assert!(
                text.to_ascii_lowercase().contains("disconnected"),
                "expected immediate disconnect NoReply from bus, got: {text}"
            );
        }
        other => panic!("expected bus disconnect NoReply error, got: {other:?}"),
    }

    // Timeout and transport failures also report uncertain state deterministically.
    for error in [
        Error::Remote {
            name: "org.freedesktop.DBus.Error.Timeout".into(),
            text: "timed out".into(),
        },
        Error::Remote {
            name: "org.freedesktop.DBus.Error.Disconnected".into(),
            text: "disconnected".into(),
        },
        Error::Transport("the message bus stopped answering".into()),
    ] {
        let message = describe(error);
        assert!(message.contains("connection was lost"));
        assert!(message.contains("Refresh"));
    }

    // Losing the bus socket itself ends the next call at transport EOF rather than hanging.
    fixture.stop_bus();
    let bus_error = client.status().unwrap_err();
    assert!(bus_error.contains("connection was lost"));
    assert!(matches!(client.last_error(), Some(Error::Transport(_))));
}

#[test]
fn the_actual_model_observes_without_writes_and_requires_both_dst_and_ntp_choices() {
    let fixture = Fixture::new("model");
    let mut model = fixture.model();
    model.refresh();
    model.refresh();
    assert!(fixture.calls().is_empty());
    press_with(
        &mut model,
        "set-time:Europe/Berlin",
        &[("manual", "2026-03-29 02:30:00")],
    );
    assert!(model.view().notice.unwrap().contains("does not exist"));
    assert!(fixture.calls().is_empty());
    press_with(
        &mut model,
        "set-time:Europe/Berlin",
        &[("manual", "2026-10-25 02:30:00")],
    );
    assert!(model.view().rows.iter().any(|r| r.id == "earlier"));
    assert!(fixture.calls().is_empty());
    press_with(&mut model, "later", &[("manual", "2026-10-25 02:30:00")]);
    assert_eq!(fixture.calls().len(), 1);
    press_with(&mut model, "enable-ntp", &[("manual", "")]);
    press_with(
        &mut model,
        "set-time:Europe/Berlin",
        &[("manual", "2026-12-01 00:00:00")],
    );
    assert!(model.view().notice.unwrap().contains("Turn off"));
    assert_eq!(fixture.calls().len(), 2);
    drop(model);
    assert!(fixture.client().status().unwrap().ntp);
}

#[test]
fn a_changed_timezone_invalidates_an_outstanding_fold_confirmation() {
    let fixture = Fixture::new("stale");
    let mut model = fixture.model();
    model.refresh();
    let manual = [("manual", "2026-10-25 02:30:00")];
    press_with(&mut model, "set-time:Europe/Berlin", &manual);
    fixture.client().timezone("UTC").unwrap();
    press_with(&mut model, "earlier", &manual);
    assert!(model.view().notice.unwrap().contains("changed"));
    assert_eq!(
        fixture.calls().len(),
        1,
        "no SetTime after stale confirmation"
    );
}

#[test]
fn displayed_time_actions_keep_their_intent_when_external_state_changes() {
    let fixture = Fixture::new("intent");
    let mut model = fixture.model();
    model.refresh();
    let shown = model.view();
    let enable = require_row(&shown, "ntp").action_id.clone().unwrap();
    let manual = require_row(&shown, "set-time").action_id.clone().unwrap();
    // Capture an old button, then change the real fixture service and refresh
    // the model before its new view reaches the event/render loop.
    fixture.client().ntp(true).unwrap();
    press(&mut model, "refresh");
    press(&mut model, &enable);
    assert!(fixture.client().status().unwrap().ntp);
    assert_eq!(
        fixture.calls().len(),
        1,
        "a stale Enable cannot disable synchronization or request redundant authorization"
    );
    fixture.client().ntp(false).unwrap();
    fixture.client().timezone("UTC").unwrap();
    press(&mut model, "refresh");
    let before = fixture.client().status().unwrap().microseconds;
    press_with(&mut model, &manual, &[("manual", "2026-12-01 00:00:00")]);
    assert!(model.view().notice.unwrap().contains("changed"));
    assert_eq!(fixture.client().status().unwrap().microseconds, before);
    assert_eq!(
        fixture.calls().len(),
        3,
        "a stale manual-time action cannot reinterpret its date in a different zone"
    );
}

#[test]
fn cancelled_authorization_and_missing_synchronization_are_explicit() {
    let fixture = Fixture::new("cancel");
    let mut client = fixture.client();
    assert!(client
        .time(1788770000123456)
        .unwrap_err()
        .contains("cancelled"));
    assert_eq!(client.status().unwrap().microseconds, 1788770000000000);
    let fixture = Fixture::new("no-ntp");
    let mut model = fixture.model();
    model.refresh();
    let view = model.view();
    assert!(!require_row(&view, "ntp").enabled);
    assert!(require_row(&view, "synchronized")
        .label
        .contains("Unavailable"));
    assert!(fixture.calls().is_empty());
}

#[test]
fn an_unsupported_timestamp_is_a_refusal_with_the_previous_time_retained() {
    let fixture = Fixture::new("invalid");
    let mut client = fixture.client();
    let before = client.status().unwrap();
    assert!(client.time(1).unwrap_err().contains("rejected this value"));
    assert_eq!(client.status().unwrap(), before);
}

/// Mirrors the Time & Region VM case over a local timedated: tests search, SetTimezone
/// authorization, persistence across restart, no timedated calls before apply, and German
/// localization.
#[test]
fn a_zone_found_by_search_is_applied_through_timedated_and_shown_after_a_restart() {
    let labels = |model: &crate::pages::time::model::Settings| -> Vec<String> {
        model.view().rows.into_iter().map(|row| row.label).collect()
    };
    // A fixture of its own: every mode names its own directory, and the
    // tests of this binary run side by side.
    let fixture = Fixture::new("search");
    let mut model = fixture.model();
    model.refresh();
    assert!(labels(&model).contains(&"System time zone: Europe/Berlin".to_owned()));

    edit(&mut model, "search", "york");
    let choices = |model: &crate::pages::time::model::Settings| -> Vec<(String, bool)> {
        model
            .view()
            .rows
            .into_iter()
            .filter_map(|row| match row.kind {
                seeddesk_control_ui::RowKind::Choice(chosen) => Some((row.label, chosen)),
                _ => None,
            })
            .collect()
    };
    let found = choices(&model);
    assert!(
        found == vec![("America/New_York".to_owned(), false)],
        "the search did not find exactly the zone asked for: {found:?}"
    );
    press(&mut model, "zone:America/New_York");
    assert_eq!(choices(&model), vec![("America/New_York".to_owned(), true)]);
    let chosen = labels(&model);
    assert!(chosen.contains(&"Apply time zone: America/New_York".to_owned()));
    assert!(chosen.contains(&"System time zone: Europe/Berlin".to_owned()));
    assert!(
        fixture.calls().is_empty(),
        "choosing a zone asked timedated for something before Apply"
    );

    press(&mut model, "apply-zone");
    assert_eq!(model.view().notice, None);
    assert_eq!(
        fixture.calls(),
        vec![serde_json::json!([
            "SetTimezone",
            ["America/New_York", true]
        ])]
    );
    assert!(labels(&model).contains(&"System time zone: America/New_York".to_owned()));
    drop(model);

    let mut reopened = fixture.model();
    reopened.preferences.language = seeddesk_locale::Language::German;
    reopened.refresh();
    let view = reopened.view();
    assert_eq!(view.title, "Datum und Uhrzeit");
    let shown = labels(&reopened);
    assert!(
        shown.contains(&"Systemzeitzone: America/New_York".to_owned())
            && shown.contains(&"Zeitzonen suchen".to_owned())
            && shown.contains(&"Zeitzone übernehmen: America/New_York".to_owned()),
        "the next window did not show the applied zone in German: {shown:?}"
    );
    assert_eq!(
        fixture.calls().len(),
        1,
        "reopening asked timedated to change something"
    );
}

/// Verifies manual clock entry preserves seconds from the shared date/time picker, honors the
/// regional first weekday, and splits UI language from regional formats.
#[test]
fn the_manual_time_is_picked_with_the_persons_week_and_words() {
    use seeddesk_app_widgets::date_picker::{Kind, Weekday};
    use seeddesk_control_ui::{Model, RowKind};
    let picker_row = |model: &crate::pages::time::model::Settings| {
        model
            .view()
            .rows
            .into_iter()
            .find_map(|row| match row.kind {
                RowKind::Picker(picker) if row.id == "manual" => Some(*picker),
                _ => None,
            })
            .expect("the manual date and time has a picker")
    };
    let mut model = crate::pages::time::model::Settings::new();
    let english = picker_row(&model);
    assert_eq!(english.kind, Kind::DateTime { seconds: true });
    assert_eq!(english.first_weekday, Some(Weekday::Monday));
    let words = english.words.expect("the page says its own words");
    assert_eq!(words.today, "Today");
    assert_eq!(words.months[9], "October");

    model.preferences.region = Some(seeddesk_locale::Region::UnitedStates);
    let american = picker_row(&model);
    assert_eq!(
        american.first_weekday,
        Some(Weekday::Sunday),
        "the region's week begins on Sunday"
    );
    let words = american.words.unwrap();
    assert_eq!(words.weekdays[Weekday::Sunday.index()], "Sun");
    assert_eq!(words.weekdays[Weekday::Monday.index()], "Mon");

    model.preferences.first_weekday = Some(seeddesk_locale::FirstWeekday::Wednesday);
    model.preferences.language = seeddesk_locale::Language::German;
    model.preferences.region = Some(seeddesk_locale::Region::Germany);
    let german = picker_row(&model);
    assert_eq!(german.first_weekday, Some(Weekday::Wednesday));
    let words = german.words.unwrap();
    assert_eq!(words.today, "Heute");
    assert_eq!(words.hours, "Stunden");
    assert_eq!(words.months[9], "Oktober");
}

/// A page left open keeps one connection, reads the service once in a while, and takes back its
/// own complaint when the service answers again.
#[test]
fn an_open_page_reads_rarely_over_one_connection_and_recovers_its_notice() {
    let mut fixture = Fixture::new("paced");
    let mut model = fixture.model();
    model.refresh();
    fixture.client().timezone("UTC").unwrap();
    let zone = |model: &crate::pages::time::model::Settings| {
        require_row(&model.view(), "current-zone").label.clone()
    };
    let mut moves = 0;
    while zone(&model).contains("Berlin") {
        model.refresh();
        moves += 1;
    }
    assert_eq!(moves, 16, "the clock moved between two readings");
    press(&mut model, "refresh");
    assert_eq!(model.connected.get(), 1);
    assert_eq!(model.refresh_within(), Some(Duration::from_secs(2)));

    // The kept connection is gone, and so is the service.
    fixture.stop_bus();
    press(&mut model, "refresh");
    assert!(model.view().notice.is_some());
    assert_eq!(model.refresh_within(), Some(Duration::from_secs(10)));
    let again = Fixture::new("paced-again");
    model.service_path = Some(again.directory.join("bus"));
    model.refresh();
    assert_eq!(model.view().notice, None);
    assert!(zone(&model).contains("Berlin"));
}

/// The clock, the zone and the time set by hand stand under headings of their own, whether or not
/// the service answers.
#[test]
fn the_clock_the_zone_and_the_manual_time_are_sections() {
    use crate::test_support::{keep_form_at_every_size, outline};
    let fixture = Fixture::new("sections");
    let mut model = fixture.model();
    let sections = |model: &crate::pages::time::model::Settings| {
        outline(&model.view())
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };
    let english = [
        "Clock and synchronization",
        "Time zone",
        "Manual date and time",
        "Look up a time zone",
    ];
    assert_eq!(sections(&model), english, "before the service answers");
    model.refresh();
    assert_eq!(sections(&model), english);
    let view = model.view();
    let at = |id: &str| view.rows.iter().position(|row| row.id == id).unwrap();
    assert!(at("clock-heading") < at("current-time") && at("ntp") < at("zone-heading"));
    assert!(at("zone-heading") < at("current-zone") && at("apply-zone") < at("manual-heading"));
    assert!(at("manual-heading") < at("manual") && at("manual") < at("set-time"));
    keep_form_at_every_size(&view);
    model.preferences.language = seeddesk_locale::Language::German;
    assert_eq!(
        sections(&model),
        [
            "Uhr und Synchronisierung",
            "Zeitzone",
            "Datum und Uhrzeit manuell einstellen",
            "Zeitzone nachschlagen"
        ]
    );
}

use super::{wire, Power, REFRESH, SETTLING};
use crate::form::FormPage;
use crate::page::{entry, PageId};
use crate::test_support::{keep_form_at_every_size, open_page_window, outline, page_mut};
use crate::Settings;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_app_services::regional;
use seeddesk_app_window::shell::test::TestWindow;
use seeddesk_control_ui::{Model, Row, RowKind, View};
use seeddesk_settings_ui::test_support::form_helpers::{self, dropdown, dropdown_labels, press};
use seeddesk_settings_ui::test_support::{german_us, relay};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc, Mutex};

const PANEL: &str = "/sys/class/backlight/intel_backlight";

/// What the desktop says on a laptop with everything the page can show.
fn laptop() -> Value {
    let screen = json!({"connector": "card0-eDP-1", "monitor_fingerprint": "a".repeat(64)});
    json!({
        "result": "power_settings", "version": 1, "settling": false, "problems": [],
        "battery": {"status": "discharging", "percent": 76, "plugged_in": false,
                    "critical_action": "hibernate"},
        "charge": {"changing": null, "batteries": [
            {"id": "charge:1", "name": "Battery", "supported": true, "enabled": true,
             "start": 75, "end": 80},
            {"id": "charge:2", "name": "Mouse", "supported": false, "enabled": null,
             "start": null, "end": null}]},
        "lock": {"after_seconds": 600, "choices": [0, 60, 300, 600, 1800],
                 "keep_awake": {"active": true, "sources": ["Video Player", "screen recording"]}},
        "profiles": {"available": ["power_saver", "balanced", "performance"],
            "active": "balanced", "performance_degraded": "high-operating-temperature",
            "holds": [{"profile": "performance", "application": "Render",
                       "reason": "Finish the export"}]},
        "idle": {"choices": [0, 60, 300, 600, 1800], "can_suspend": true,
            "battery": {"blank": 300, "off": 600, "suspend": 1800},
            "ac": {"blank": 600, "off": 900, "suspend": 0}},
        "lid": {"present": true, "manage": true, "owner": "seed_desk",
            "choices": ["suspend", "lock", "nothing"],
            "battery": "suspend", "ac": "suspend", "docked": "nothing"},
        "backlights": {"devices": [{"id": PANEL, "name": "intel_backlight", "percent": 52}],
            "chosen": null, "selected": PANEL, "writable": true},
        "lights": [
            {"id": "keyboard:1", "name": "tpacpi::kbd_backlight", "kind": "keyboard",
             "level": 1, "maximum": 2, "writable": true},
            {"id": "monitor:DP-1:7", "name": "Desk monitor", "kind": "monitor",
             "level": 40, "maximum": 100, "writable": true}],
        "sensors": {"displays": [screen], "chosen": null,
            "brightness": false, "brightness_status": "off", "brightness_paused": false,
            "rotation": false, "rotation_status": "off", "rotation_locked": false},
    })
}

/// A computer on a desk: no battery, no lid, no light of its own.
fn desktop_computer() -> Value {
    let mut report = laptop();
    report["battery"] = json!({"status": "absent", "percent": null, "plugged_in": true,
                               "critical_action": "power_off"});
    report["charge"]["batteries"] = json!([]);
    report["lock"]["keep_awake"] = json!({"active": false, "sources": []});
    report["profiles"] = Value::Null;
    report["lid"]["present"] = json!(false);
    report["lid"]["owner"] = json!("no_lid");
    report["backlights"] = json!({"devices": [], "chosen": null, "selected": null,
                                  "writable": true});
    report["lights"] = json!([]);
    report["sensors"]["displays"] = json!([]);
    report
}

/// A desktop whose report the test changes, and the requests it heard.
#[derive(Clone)]
struct Desktop {
    report: Arc<Mutex<Value>>,
    asked: Arc<Mutex<Vec<Value>>>,
}

impl Desktop {
    fn saying(report: Value) -> (Power, Self) {
        let desktop = Self {
            report: Arc::new(Mutex::new(report)),
            asked: Arc::default(),
        };
        let said = desktop.clone();
        let page = Power::with_relay(Box::new(move |body| {
            let request = serde_json::from_slice(body).unwrap();
            said.asked.lock().unwrap().push(request);
            Ok(serde_json::to_vec(&*said.report.lock().unwrap()).unwrap())
        }));
        (page, desktop)
    }

    fn change(&self, place: &str, value: Value) {
        *self
            .report
            .lock()
            .unwrap()
            .pointer_mut(place)
            .unwrap_or_else(|| panic!("no {place} in the report")) = value;
    }

    fn say(&self, report: Value) {
        *self.report.lock().unwrap() = report;
    }

    fn take(&self) -> Vec<Value> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

fn opened(report: Value) -> (Power, Desktop) {
    let (mut page, desktop) = Desktop::saying(report);
    page.refresh();
    desktop.take();
    (page, desktop)
}

#[track_caller]
fn row(page: &Power, id: &str) -> Row {
    form_helpers::require_row(&page.view(), id).clone()
}

#[track_caller]
fn chosen(page: &Power, id: &str) -> String {
    dropdown(&page.view(), id).shown().0.to_owned()
}

fn set(change: &Value) -> Value {
    json!({"operation": "set", "service": "power_settings", "version": 1, "change": change})
}

fn query(measure: bool) -> Value {
    json!({"operation": "query", "service": "power_settings", "version": 1, "measure": measure})
}

#[test]
fn a_laptop_shows_every_part_in_its_place() {
    let (page, _) = opened(laptop());
    let view = page.view();
    assert_eq!(view.notice, None);
    let headings: Vec<_> = outline(&view)
        .into_iter()
        .map(|(label, role)| format!("{role} {label}"))
        .collect();
    assert_eq!(
        headings,
        [
            "heading-2 Battery & power",
            "heading-3 Battery",
            "heading-3 Charge limit",
            "heading-3 Power profile",
            "heading-2 Automatic screen lock",
            "heading-3 Keep awake",
            "heading-2 Idle & sleep",
            "heading-3 On battery",
            "heading-3 Plugged in",
            "heading-2 When the lid closes",
            "heading-2 Brightness & rotation",
            "heading-3 Built-in screen",
            "heading-3 External monitors",
            "heading-3 Keyboard backlight",
        ]
    );
    for (id, words) in [
        ("battery-status", "76% – On battery"),
        (
            "battery-critical",
            "When the battery is nearly empty, the computer hibernates.",
        ),
        ("charge-limit:charge:1", "Stop charging at 80%"),
        (
            "profile-hold-0",
            "Render asks for Performance: Finish the export",
        ),
        (
            "awake-status",
            "Keeping the screen on, so it does not lock by itself: Video Player, screen recording",
        ),
    ] {
        assert_eq!(row(&page, id).label, words);
    }
    assert_eq!(
        row(&page, "charge-limit:charge:1").kind,
        RowKind::Check(true)
    );
    assert!(form_helpers::row(&view, "charge-limit:charge:2").is_none());
    assert_eq!(row(&page, "profile-balanced").kind, RowKind::Choice(true));
    for (id, shown) in [
        ("lock-after", "10 minutes"),
        ("idle-battery-blank", "After 5 minutes"),
        ("idle-battery-suspend", "After 30 minutes"),
        ("idle-ac-suspend", "Never"),
        ("lid-docked", "Keep running"),
        ("panel-brightness", "52%"),
        ("keyboard-brightness:keyboard:1", "1 of 2"),
        ("monitor-brightness:monitor:DP-1:7", "40%"),
    ] {
        assert_eq!(chosen(&page, id), shown, "{id}");
    }
    // The desktop's own default of fifteen minutes is not among the times it steps through.
    assert_eq!(
        dropdown_labels(&view, "idle-ac-off"),
        [
            "After 1 minute",
            "After 5 minutes",
            "After 10 minutes",
            "After 15 minutes",
            "After 30 minutes",
            "Never"
        ]
    );
    assert_eq!(
        dropdown_labels(&view, "keyboard-brightness:keyboard:1"),
        ["Off", "1 of 2", "2 of 2"]
    );
    // One light and one screen leave nothing to choose between.
    for id in [
        "panel-device",
        "sensor-display",
        "lid-owner",
        "idle-no-sleep",
    ] {
        assert!(form_helpers::row(&view, id).is_none(), "{id}");
    }
    assert!(!row(&page, "rotation-lock").enabled);
    assert_eq!(view.rows.last().unwrap().id, REFRESH);
}

#[test]
fn a_computer_without_a_battery_says_so_and_shows_only_what_it_has() {
    let (page, _) = opened(desktop_computer());
    let view = page.view();
    let labels: Vec<_> = outline(&view).into_iter().map(|(label, _)| label).collect();
    assert_eq!(
        labels,
        [
            "Battery & power",
            "Battery",
            "Automatic screen lock",
            "Keep awake",
            "Idle & sleep",
            "Brightness & rotation",
        ]
    );
    assert_eq!(row(&page, "battery-status").label, "No battery detected.");
    assert_eq!(
        row(&page, "awake-status").label,
        "No app is keeping the screen on."
    );
    assert!(row(&page, "brightness-none").label.contains("found no"));
    assert_eq!(chosen(&page, "idle-ac-off"), "After 15 minutes");
    for id in ["battery-critical", "idle-battery-blank", "lid-manage"] {
        assert!(form_helpers::row(&view, id).is_none(), "{id}");
    }
}

#[test]
fn every_control_asks_for_the_change_it_names() {
    let (mut page, desktop) = opened(laptop());
    let screen = json!({"connector": "card0-eDP-1", "monitor_fingerprint": "a".repeat(64)});
    for (id, changes) in [
        (
            "charge-limit:charge:1",
            vec![json!({"setting": "charge_limit", "battery": "charge:1", "on": false})],
        ),
        (
            "profile-saver",
            vec![json!({"setting": "power_profile", "profile": "power_saver"})],
        ),
        (
            "lock-after:0",
            vec![json!({"setting": "lock_after", "seconds": 0})],
        ),
        (
            "idle-battery-blank:60",
            vec![json!({"setting": "idle", "supply": "battery", "step": "blank", "seconds": 60})],
        ),
        (
            "idle-ac-off:1800",
            vec![json!({"setting": "idle", "supply": "ac", "step": "off", "seconds": 1800})],
        ),
        (
            "idle-ac-suspend:600",
            vec![json!({"setting": "idle", "supply": "ac", "step": "suspend", "seconds": 600})],
        ),
        (
            "lid-manage",
            vec![json!({"setting": "manage_lid", "on": false})],
        ),
        (
            "lid-battery:lock",
            vec![json!({"setting": "lid", "place": "battery", "action": "lock"})],
        ),
        (
            "lid-docked:suspend",
            vec![json!({"setting": "lid", "place": "docked", "action": "suspend"})],
        ),
        (
            "panel-brightness:5",
            vec![json!({"setting": "panel_brightness", "device": PANEL, "percent": 5})],
        ),
        (
            "monitor-brightness:monitor:DP-1:7:85",
            vec![json!({"setting": "device_brightness", "device": "monitor:DP-1:7", "level": 85})],
        ),
        (
            "keyboard-brightness:keyboard:1:0",
            vec![json!({"setting": "device_brightness", "device": "keyboard:1", "level": 0})],
        ),
        // The only built-in screen is chosen with the first switch that needs one.
        (
            "automatic-brightness",
            vec![
                json!({"setting": "sensor_display", "display": screen}),
                json!({"setting": "automatic_brightness", "on": true}),
            ],
        ),
        (
            "automatic-rotation",
            vec![
                json!({"setting": "sensor_display", "display": screen}),
                json!({"setting": "automatic_rotation", "on": true}),
            ],
        ),
    ] {
        press(&mut page, id);
        let expected: Vec<_> = changes.iter().map(set).collect();
        assert_eq!(desktop.take(), expected, "{id}");
    }
    press(&mut page, "battery-status");
    assert!(desktop.take().is_empty(), "words ask for nothing");
}

#[test]
fn sensors_switched_on_say_what_they_wait_for() {
    let mut report = laptop();
    let screen = report["sensors"]["displays"][0].clone();
    let other = json!({"connector": "card0-eDP-2", "monitor_fingerprint": "b".repeat(64)});
    report["sensors"] = json!({"displays": [screen, other], "chosen": screen,
        "brightness": true, "brightness_status": "manual_override", "brightness_paused": true,
        "rotation": true, "rotation_status": "sensor_missing", "rotation_locked": true});
    let (mut page, desktop) = opened(report);
    assert_eq!(chosen(&page, "sensor-display"), "eDP-1");
    assert!(row(&page, "automatic-brightness-status")
        .label
        .contains("set the brightness yourself"));
    assert!(row(&page, "automatic-rotation-status")
        .label
        .contains("no sensor"));
    press(&mut page, "automatic-brightness-resume");
    press(&mut page, "rotation-lock");
    press(&mut page, "automatic-brightness");
    press(
        &mut page,
        &format!("sensor-display:card0-eDP-2:{}", "b".repeat(64)),
    );
    assert_eq!(
        desktop.take(),
        [
            set(&json!({"setting": "resume_automatic_brightness"})),
            set(&json!({"setting": "rotation_lock", "on": false})),
            set(&json!({"setting": "automatic_brightness", "on": false})),
            set(&json!({"setting": "sensor_display", "display": other})),
        ]
    );
}

#[test]
fn a_chosen_screen_light_that_is_gone_is_said_and_can_be_replaced() {
    let mut report = laptop();
    report["backlights"]["chosen"] = json!("/sys/class/backlight/acpi_video0");
    report["backlights"]["selected"] = Value::Null;
    let (mut page, desktop) = opened(report);
    assert!(form_helpers::row(&page.view(), "panel-brightness").is_none());
    assert_eq!(
        chosen(&page, "panel-device"),
        "The chosen light is not connected"
    );
    press(&mut page, "panel-device:automatic");
    press(&mut page, &format!("panel-device:device:{PANEL}"));
    assert_eq!(
        desktop.take(),
        [
            set(&json!({"setting": "backlight", "device": null})),
            set(&json!({"setting": "backlight", "device": PANEL})),
        ]
    );
}

#[test]
fn the_page_reads_on_its_own_only_until_a_change_has_ended() {
    let (mut page, desktop) = Desktop::saying(laptop());
    page.refresh();
    assert_eq!(desktop.take(), [query(true)], "opening measures the lights");
    assert_eq!(page.refresh_within(), None, "nothing is asked while idle");

    desktop.change("/settling", json!(true));
    press(&mut page, "lock-after:60");
    assert_eq!(page.refresh_within(), Some(SETTLING));
    page.refresh();
    assert_eq!(page.refresh_within(), Some(SETTLING));
    desktop.change("/settling", json!(false));
    page.refresh();
    assert_eq!(
        page.refresh_within(),
        Some(SETTLING),
        "the hardware reports what it did after it did it"
    );
    desktop.change("/lock/after_seconds", json!(60));
    page.refresh();
    assert_eq!(page.refresh_within(), None);
    assert_eq!(chosen(&page, "lock-after"), "1 minute");
    assert_eq!(
        desktop.take()[1..],
        [query(false), query(false), query(false)]
    );
    press(&mut page, REFRESH);
    assert_eq!(desktop.take(), [query(true)]);
}

#[test]
fn a_refusal_stays_until_the_person_acts_and_a_problem_until_it_is_over() {
    let (mut page, desktop) = opened(laptop());
    let refusal = "The desktop is locked or waiting for an answer.";
    desktop.say(json!({"result": "refused", "version": 1, "reason": refusal}));
    press(&mut page, "automatic-brightness");
    assert_eq!(desktop.take().len(), 1, "a refused choice ends the press");
    assert_eq!(page.view().notice.as_deref(), Some(refusal));
    assert_eq!(chosen(&page, "lock-after"), "10 minutes");

    let unsaved = "These settings are in use, but could not be saved.";
    let mut report = laptop();
    report["problems"] = json!([unsaved]);
    desktop.say(report);
    page.refresh();
    assert_eq!(page.view().notice, Some(format!("{refusal}\n{unsaved}")));
    press(&mut page, REFRESH);
    assert_eq!(page.view().notice.as_deref(), Some(unsaved));
    desktop.say(laptop());
    page.refresh();
    assert_eq!(page.view().notice, None);
}

#[test]
fn a_desktop_without_the_service_is_named_and_offers_only_refresh() {
    let restart = "Restart SeedDesk to change power settings here.";
    let mut newer = laptop();
    newer["version"] = json!(2);
    for answer in [
        json!({"status": "refused", "reason": "invalid_argument"}),
        newer,
    ] {
        let mut page = Power::with_relay(relay::static_reply(serde_json::to_vec(&answer).unwrap()));
        page.refresh();
        let view = page.view();
        assert_eq!(view.notice.as_deref(), Some(restart));
        let ids: Vec<_> = view.rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["power-about", REFRESH]);
        assert_eq!(page.refresh_within(), None);
    }
    let mut page = Power::new();
    page.refresh();
    assert!(page.view().notice.unwrap().contains("could not be reached"));

    let mut page = Power::with_relay(relay::first_then_still_working(
        serde_json::to_vec(&laptop()).unwrap(),
        "slow",
    ));
    page.refresh();
    press(&mut page, "lock-after:60");
    assert!(page.view().notice.unwrap().contains("did not confirm"));
    assert_eq!(
        chosen(&page, "lock-after"),
        "10 minutes",
        "what is known to be in use stays"
    );
}

/// The states a person meets, for the frames as well as for the sizes.
fn states() -> Vec<View> {
    let mut busy = laptop();
    busy["problems"] = json!(["These settings are in use, but could not be saved."]);
    busy["idle"]["can_suspend"] = json!(false);
    busy["lid"]["owner"] = json!("other_desktop");
    busy["backlights"]["devices"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "other", "name": "acpi_video0", "percent": 100}));
    busy["sensors"]["chosen"] = busy["sensors"]["displays"][0].clone();
    busy["sensors"]["brightness"] = json!(true);
    busy["sensors"]["brightness_status"] = json!("manual_override");
    busy["sensors"]["brightness_paused"] = json!(true);
    busy["sensors"]["rotation"] = json!(true);
    busy["sensors"]["rotation_status"] = json!("sensor_missing");
    let mut views: Vec<_> = [laptop(), desktop_computer(), busy]
        .into_iter()
        .map(|report| opened(report).0.view())
        .collect();
    let mut older = Power::with_relay(Box::new(|_| Ok(b"{}".to_vec())));
    older.refresh();
    views.push(older.view());
    views
}

#[test]
fn the_page_fits_at_every_size_in_english() {
    for view in states() {
        keep_form_at_every_size(&view);
    }
}

#[test]
fn the_page_fits_at_every_size_in_german() {
    regional::with_preferences(&german_us(), || {
        let views = states();
        for view in &views {
            keep_form_at_every_size(view);
        }
        let label = |id| form_helpers::row_label(&views[0], id).to_owned();
        assert_eq!(label("battery-status"), "76 % – Im Akkubetrieb");
        assert_eq!(label("lock-group"), "Automatische Sperre des Bildschirms");
        assert_eq!(dropdown(&views[0], "lock-after").shown().0, "10 Minuten");
        assert_eq!(
            form_helpers::row_label(&views[1], "battery-status"),
            "Kein Akku erkannt."
        );
    });
}

struct Open {
    window: TestWindow<Settings>,
    answered: mpsc::Receiver<()>,
    desktop: Desktop,
}

impl Open {
    fn page(report: Value) -> Self {
        let (page, desktop) = Desktop::saying(report);
        let (woken, answered) = mpsc::channel();
        let window = open_page_window(
            1280,
            800,
            PageId::Power,
            Box::new(FormPage::new(
                Text::new().unwrap(),
                entry(PageId::Power).title,
                Box::new(page),
                Box::new(move || {
                    let _ = woken.send(());
                }),
            )),
            true,
        );
        let mut open = Self {
            window,
            answered,
            desktop,
        };
        while !open.form().loaded() {
            open.answered.recv().expect("the form answers");
            open.window.turn();
        }
        open
    }

    fn form(&mut self) -> &mut seeddesk_control_ui::form::App {
        page_mut::<FormPage>(&mut self.window, PageId::Power).controls()
    }

    fn reveal(&mut self, setting: &str) -> Option<String> {
        self.form().focus = None;
        let page = self.window.app_mut().shell.current().expect("the page");
        assert!(page.reveal(setting), "{setting}");
        self.form().focus.clone()
    }
}

#[test]
fn every_setting_search_finds_is_brought_to_the_person() {
    for preferences in [regional::Preferences::default(), german_us()] {
        regional::with_preferences(&preferences, || {
            let mut open = Open::page(laptop());
            let settings = entry(PageId::Power).settings;
            // What comes into view, and whether it is a control that takes the keyboard.
            for (setting, found, control) in [
                ("Battery", "battery-heading", false),
                ("Charge limit", "charge-limit:charge:1", true),
                ("Power profile", "profile-balanced", true),
                ("Sleep", "idle-battery-suspend", true),
                ("Screen blank", "idle-battery-blank", true),
                ("Lid close", "lid-manage", true),
                ("Brightness", "panel-brightness", true),
                ("Auto-brightness", "automatic-brightness", true),
                ("Keyboard backlight", "keyboard-brightness:keyboard:1", true),
                ("Auto-lock", "lock-after", true),
                ("Lock after", "lock-after", true),
                ("Keep awake", "awake-heading", false),
            ] {
                assert!(settings.contains(&setting), "{setting}");
                assert_eq!(
                    open.reveal(setting).as_deref(),
                    control.then_some(found),
                    "{setting}"
                );
                let form = open.form();
                let shown: Vec<_> = form
                    .layout()
                    .into_iter()
                    .map(|(index, _)| form.view.rows[index].id.clone())
                    .collect();
                assert!(shown.iter().any(|id| id == found), "{setting}: {shown:?}");
            }
            assert_eq!(settings.len(), 12, "every setting is looked for above");
        });
    }
}

#[test]
fn a_press_in_the_window_reaches_the_desktop_and_shows_its_answer() {
    let mut open = Open::page(laptop());
    open.desktop.take();
    assert_eq!(open.reveal("Lid close").as_deref(), Some("lid-manage"));
    open.window
        .key(smithay_client_toolkit::seat::keyboard::Keysym::Tab);
    open.form().focus = Some("lid-manage".into());
    open.desktop.change("/lid/manage", json!(false));
    open.desktop.change("/lid/owner", json!("host"));
    open.window
        .key(smithay_client_toolkit::seat::keyboard::Keysym::Return);
    while open.form().save_in_progress() {
        open.answered.recv().expect("the form answers");
        open.window.turn();
    }
    assert_eq!(
        open.desktop.take(),
        [set(&json!({"setting": "manage_lid", "on": false}))]
    );
    let view = open.form().view.clone();
    assert_eq!(
        form_helpers::require_row(&view, "lid-manage").kind,
        RowKind::Check(false)
    );
    assert!(!form_helpers::require_row(&view, "lid-battery").enabled);
    assert!(form_helpers::row_label(&view, "lid-owner").contains("own settings decide"));
}

#[test]
fn the_wire_names_are_the_ones_the_desktop_speaks() {
    assert_eq!((wire::SERVICE, wire::VERSION), ("power_settings", 1));
    // An error the relay itself met is not the desktop's answer.
    let mut page = Power::with_relay(Box::new(|_| Err(NoAnswer::StillWorking("slow".into()))));
    page.refresh();
    assert!(page
        .view()
        .notice
        .unwrap()
        .contains("did not answer in time"));
}

use super::arrangement::Arrangement;
use super::color::Colors;
use super::{wire, APPLY, DISCARD, REFRESH, SETTLING};
use crate::form::FormPage;
use crate::page::{entry, Page, PageId, Preclose};
use crate::tabbed::Tabbed;
use crate::test_support::{keep_form_at_every_size, open_page_window, outline, page_mut};
use crate::Settings;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_app_services::file_question::{stand_in, Answer};
use seeddesk_app_services::regional;
use seeddesk_app_window::shell::test::TestWindow;
use seeddesk_control_ui::{Model, Row, RowKind, View};
use seeddesk_settings_ui::test_support::form_helpers::{
    self, dropdown, dropdown_labels, edit, press,
};
use seeddesk_settings_ui::test_support::{german_us, relay};
use serde_json::{json, Value};
use smithay_client_toolkit::seat::keyboard::Keysym;
use std::os::unix::ffi::OsStringExt;
use std::sync::{mpsc, Arc, Mutex};

const PANEL: &str = "card0-eDP-1";
const DESK: &str = "card0-DP-1";

fn size(width: i32, height: i32) -> Value {
    json!({"width": width, "height": height})
}

/// A laptop's own screen, and a monitor standing to the right of it.
fn displays() -> Value {
    json!([
        {
            "connector": PANEL, "monitor": {"manufacturer": "AUO", "product_code": 4660},
            "enabled": true, "primary": true, "mirrored": false,
            "x": 0, "y": 0, "width": 1920, "height": 1200,
            "place": {"side": "left", "beside": DESK},
            "resolution": size(1920, 1200), "resolutions": [size(1280, 800), size(1920, 1200)],
            "refresh_mhz": 59_950, "refresh_rates": [59_950],
            "orientation": "landscape",
            "orientations": ["landscape", "portrait", "inverted", "portrait_left"],
            "scale_percent": 100, "scales": [100, 125, 150],
            "menu_bar": true, "menu_bar_edge": "bottom",
            "menu_bar_edges": ["bottom", "left", "top", "right"],
            "adaptive_sync": false, "adaptive_sync_available": false,
            "adaptive_sync_refused": false
        },
        {
            "connector": DESK, "monitor": {"manufacturer": "DEL", "product_code": 16867},
            "enabled": true, "primary": false, "mirrored": false,
            "x": 1920, "y": 0, "width": 2560, "height": 1440,
            "place": {"side": "right", "beside": PANEL},
            "resolution": size(2560, 1440),
            "resolutions": [size(1280, 720), size(1920, 1080), size(2560, 1440)],
            "refresh_mhz": 60_000, "refresh_rates": [60_000, 143_912],
            "orientation": "landscape",
            "orientations": ["landscape", "portrait", "inverted", "portrait_left"],
            "scale_percent": 100, "scales": [100, 125, 150, 175, 200],
            "menu_bar": true, "menu_bar_edge": "bottom",
            "menu_bar_edges": ["bottom", "left", "top", "right"],
            "adaptive_sync": false, "adaptive_sync_available": true,
            "adaptive_sync_refused": false
        }
    ])
}

fn report() -> Value {
    json!({
        "result": "display_settings", "version": 1, "settling": false, "outcome": null,
        "problems": [], "displays": displays(),
        "color": {"mode": "off", "kelvin": 4000, "lowest_kelvin": 2000, "highest_kelvin": 6500,
            "start_minute": 1200, "end_minute": 420, "temporary": "follow", "warm": false,
            "importing": null,
            "profiles": [
                {"display": PANEL, "name": null, "session_only": true,
                 "status": "Colors were presented unadjusted."},
                {"display": DESK, "name": "Desk monitor D65", "session_only": false,
                 "status": "The profile is in use."}]}
    })
}

/// Only the laptop's own screen.
fn alone() -> Value {
    let mut report = report();
    report["displays"].as_array_mut().unwrap().pop();
    report["displays"][0]["place"] = Value::Null;
    report["color"]["profiles"].as_array_mut().unwrap().pop();
    report
}

/// What the desktop answers to one edit that leaves `displays`.
fn staged(displays: &Value) -> Value {
    json!({"result": "staged", "version": 1, "draft": {"of": displays[1]}, "displays": displays,
           "changed": true, "obstacle": null})
}

/// A desktop whose answers the test changes, and the requests it heard.
#[derive(Clone)]
struct Desktop {
    report: Arc<Mutex<Value>>,
    /// The answer to the next edits.
    staged: Arc<Mutex<Value>>,
    asked: Arc<Mutex<Vec<Value>>>,
}

impl Desktop {
    fn saying(report: Value) -> Self {
        Self {
            report: Arc::new(Mutex::new(report)),
            staged: Arc::default(),
            asked: Arc::default(),
        }
    }

    fn relay(&self) -> super::Relay {
        let said = self.clone();
        Box::new(move |body| {
            let request: Value = serde_json::from_slice(body).unwrap();
            let answer = if request["operation"] == "stage_displays" {
                &said.staged
            } else {
                &said.report
            };
            said.asked.lock().unwrap().push(request);
            Ok(serde_json::to_vec(&*answer.lock().unwrap()).unwrap())
        })
    }

    fn change(&self, place: &str, value: Value) {
        *self.report.lock().unwrap().pointer_mut(place).unwrap() = value;
    }

    fn say(&self, report: Value) {
        *self.report.lock().unwrap() = report;
    }

    fn stage(&self, answer: Value) {
        *self.staged.lock().unwrap() = answer;
    }

    fn take(&self) -> Vec<Value> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    /// Without the readings, which a tab makes on its own thread as it comes into view.
    fn take_changes(&self) -> Vec<Value> {
        let mut asked = self.take();
        asked.retain(|request| request["operation"] != "query");
        asked
    }
}

fn arrangement(report: Value) -> (Arrangement, Desktop) {
    let desktop = Desktop::saying(report);
    let mut page = Arrangement::with_relay(desktop.relay());
    page.refresh();
    desktop.take();
    (page, desktop)
}

fn colors(report: Value) -> (Colors, Desktop) {
    let desktop = Desktop::saying(report);
    let mut page = Colors::with_relay(desktop.relay());
    page.refresh();
    desktop.take();
    (page, desktop)
}

fn request(operation: &str, rest: Value) -> Value {
    let mut request = rest;
    request["service"] = "display_settings".into();
    request["version"] = 1.into();
    request["operation"] = operation.into();
    request
}

fn edited(display: &str, change: &Value) -> Value {
    request(
        "stage_displays",
        json!({"draft": null, "display": display, "edit": change}),
    )
}

#[track_caller]
fn row(page: &impl Model, id: &str) -> Row {
    form_helpers::require_row(&page.view(), id).clone()
}

#[track_caller]
fn chosen(page: &impl Model, id: &str) -> String {
    dropdown(&page.view(), id).shown().0.to_owned()
}

fn headings(view: &View) -> Vec<String> {
    outline(view).into_iter().map(|(label, _)| label).collect()
}

#[test]
fn two_displays_show_how_they_stand_and_one_ones_settings() {
    let (mut page, desktop) = arrangement(report());
    let view = page.view();
    assert_eq!(view.notice, None);
    assert_eq!(
        headings(&view),
        [
            "Display arrangement",
            "Settings of one display",
            "Use your changes"
        ]
    );
    for (id, words) in [
        (
            "position:card0-eDP-1",
            "1 – Built-in screen (eDP-1): 1920 × 1200, from 0, 0. Primary display",
        ),
        (
            "position:card0-DP-1",
            "2 – DP-1 (DEL 41E3): 2560 × 1440, from 1920, 0",
        ),
    ] {
        assert_eq!(row(&page, id).label, words);
    }
    assert_eq!(row(&page, "extend").kind, RowKind::Choice(true));
    assert_eq!(chosen(&page, "display"), "1 – Built-in screen (eDP-1)");
    assert_eq!(chosen(&page, "refresh-rate"), "59.95 Hz");
    assert!(!row(&page, "primary").enabled, "another takes it over");
    assert!(!row(&page, "menu-bar").enabled);
    assert!(!row(&page, "adaptive-sync").enabled);

    press(&mut page, "display:card0-DP-1");
    assert!(desktop.take().is_empty(), "looking changes nothing");
    for (id, shown) in [
        ("place", "Right of 1 – Built-in screen (eDP-1)"),
        ("resolution", "2560 × 1440"),
        ("refresh-rate", "60 Hz"),
        ("scale", "100%"),
        ("orientation", "Not turned"),
        ("menu-bar-edge", "At the bottom"),
    ] {
        assert_eq!(chosen(&page, id), shown, "{id}");
    }
    assert_eq!(
        dropdown_labels(&page.view(), "refresh-rate"),
        ["143.91 Hz", "60 Hz"],
        "the rates of the chosen resolution, the highest first"
    );
    assert_eq!(dropdown_labels(&page.view(), "place").len(), 4);
    for id in [APPLY, DISCARD] {
        assert!(!row(&page, id).enabled, "{id}: nothing is chosen yet");
    }
    assert!(page.unsaved().is_none());
}

#[test]
fn one_display_cannot_be_turned_off_or_moved() {
    let (page, _) = arrangement(alone());
    let view = page.view();
    assert_eq!(
        headings(&view),
        [
            "Display arrangement",
            "Built-in screen (eDP-1)",
            "Use your changes"
        ]
    );
    for id in ["extend", "mirror", "enabled", "primary"] {
        assert!(!row(&page, id).enabled, "{id}");
    }
    for id in ["arrangement-single", "enabled-last"] {
        assert!(form_helpers::row(&view, id).is_some(), "{id}");
    }
    for id in ["display", "place"] {
        assert!(form_helpers::row(&view, id).is_none(), "{id}");
    }
    assert!(row(&page, "resolution").enabled);
}

#[test]
fn every_control_stages_the_choice_it_names() {
    for (id, display, change) in [
        ("mirror", PANEL, json!({"edit": "mirror", "on": true})),
        ("enabled", DESK, json!({"edit": "enabled", "on": false})),
        ("primary", DESK, json!({"edit": "primary"})),
        (
            "place:above:card0-eDP-1",
            DESK,
            json!({"edit": "place", "side": "above", "beside": PANEL}),
        ),
        (
            "resolution:1920x1080",
            DESK,
            json!({"edit": "resolution", "width": 1920, "height": 1080}),
        ),
        (
            "refresh-rate:143912",
            DESK,
            json!({"edit": "refresh_rate", "refresh_mhz": 143_912}),
        ),
        ("scale:150", DESK, json!({"edit": "scale", "percent": 150})),
        (
            "orientation:portrait-left",
            DESK,
            json!({"edit": "orientation", "orientation": "portrait_left"}),
        ),
        (
            "adaptive-sync",
            DESK,
            json!({"edit": "adaptive_sync", "on": true}),
        ),
        ("menu-bar", DESK, json!({"edit": "menu_bar", "on": false})),
        (
            "menu-bar-edge:top",
            DESK,
            json!({"edit": "menu_bar_edge", "edge": "top"}),
        ),
    ] {
        let (mut page, desktop) = arrangement(report());
        press(&mut page, "display:card0-DP-1");
        desktop.stage(staged(&displays()));
        press(&mut page, id);
        assert_eq!(desktop.take(), [edited(display, &change)], "{id}");
        assert!(page.unsaved().is_some(), "{id} is not applied yet");
    }
}

#[test]
fn choices_wait_for_apply_and_the_desktop_hears_its_own_draft_again() {
    let (mut page, desktop) = arrangement(report());
    let mut after = displays();
    after[0]["scale_percent"] = json!(150);
    desktop.stage(staged(&after));
    press(&mut page, "scale:150");
    assert_eq!(chosen(&page, "scale"), "150%");
    let draft = json!({"of": after[1]});
    press(&mut page, "orientation:inverted");
    assert_eq!(desktop.take()[1]["draft"], draft);

    // Reading anew leaves what was chosen alone.
    page.refresh();
    assert_eq!(chosen(&page, "scale"), "150%");
    assert_eq!(page.refresh_within(), None);
    desktop.take();

    desktop.change("/settling", json!(true));
    press(&mut page, APPLY);
    assert_eq!(
        desktop.take(),
        [request("apply_displays", json!({"draft": draft}))]
    );
    assert!(page.unsaved().is_none());
    assert_eq!(page.refresh_within(), Some(SETTLING), "the desktop asks");
    assert!(row(&page, "apply-about").label.contains("Press Keep"));
    assert!(!row(&page, "scale").enabled);
    desktop.change("/settling", json!(false));
    desktop.change("/outcome", json!("reverted"));
    page.refresh();
    assert_eq!(page.refresh_within(), Some(SETTLING), "one more reading");
    page.refresh();
    assert_eq!(page.refresh_within(), None);
    assert_eq!(page.view().notice, None, "going back is no failure");
    assert_eq!(chosen(&page, "scale"), "100%");
}

#[test]
fn discarding_and_choosing_what_is_in_use_leave_nothing_to_apply() {
    let (mut page, desktop) = arrangement(report());
    desktop.stage(staged(&displays()));
    press(&mut page, "scale:150");
    press(&mut page, DISCARD);
    assert!(page.unsaved().is_none());

    press(&mut page, "scale:150");
    let mut back = staged(&displays());
    back["changed"] = json!(false);
    desktop.stage(back);
    press(&mut page, "scale:100");
    assert!(page.unsaved().is_none());
    assert!(!row(&page, APPLY).enabled);
}

#[test]
fn what_cannot_be_applied_says_why_and_keeps_the_choices() {
    let (mut page, desktop) = arrangement(report());
    let mut blocked = staged(&displays());
    blocked["obstacle"] = json!("The primary display would be too small.");
    desktop.stage(blocked);
    press(&mut page, "scale:150");
    assert!(!row(&page, APPLY).enabled);
    assert_eq!(
        row(&page, "displays-obstacle").label,
        "The primary display would be too small."
    );

    desktop.stage(json!({"result": "refused", "version": 1, "reason": "No gap."}));
    press(&mut page, "resolution:1280x800");
    assert_eq!(page.view().notice.as_deref(), Some("No gap."));
    assert!(page.unsaved().is_some(), "the earlier choice stands");

    desktop.stage(staged(&displays()));
    press(&mut page, "scale:150");
    assert_eq!(page.view().notice, None);
    let refusal = "The desktop is locked or waiting for an answer.";
    desktop.say(json!({"result": "refused", "version": 1, "reason": refusal}));
    press(&mut page, APPLY);
    assert_eq!(page.view().notice.as_deref(), Some(refusal));
    assert!(page.unsaved().is_some());

    // Another place changed the displays: what was chosen here is about others.
    let mut elsewhere = report();
    elsewhere["displays"][1]["scale_percent"] = json!(200);
    desktop.say(elsewhere);
    page.refresh();
    assert!(form_helpers::row(&page.view(), "displays-overtaken").is_some());
    assert!(!row(&page, APPLY).enabled);
    press(&mut page, DISCARD);
    assert!(form_helpers::row(&page.view(), "displays-overtaken").is_none());
}

#[test]
fn a_change_the_display_refused_is_said_once_the_desktop_knows() {
    let (mut page, desktop) = arrangement(report());
    desktop.change("/outcome", json!("apply_failed"));
    page.refresh();
    assert_eq!(page.view().notice, None, "that was not asked here");
    desktop.stage(staged(&displays()));
    press(&mut page, "scale:150");
    desktop.change("/settling", json!(true));
    press(&mut page, APPLY);
    page.refresh();
    desktop.change("/settling", json!(false));
    page.refresh();
    assert!(page.view().notice.unwrap().contains("did not accept"));
    page.refresh();
    assert!(page.view().notice.is_some(), "it waits to be read");
    press(&mut page, REFRESH);
    assert_eq!(page.view().notice, None);

    desktop.change("/problems", json!(["Could not be saved."]));
    page.refresh();
    assert_eq!(page.view().notice.as_deref(), Some("Could not be saved."));
}

#[test]
fn night_light_is_staged_until_apply() {
    let (mut page, desktop) = colors(report());
    assert_eq!(row(&page, "night-off").kind, RowKind::Choice(true));
    assert_eq!(chosen(&page, "temperature"), "4000 K");
    assert!(form_helpers::row(&page.view(), "night-start").is_none());

    press(&mut page, "night-schedule");
    press(&mut page, "temperature:2750");
    press(&mut page, "temporary:on");
    edit(&mut page, "night-start", "21:30");
    edit(&mut page, "night-end", "late");
    assert!(desktop.take().is_empty(), "nothing is asked before Apply");
    assert_eq!(page.unsaved().unwrap().save, APPLY);
    press(&mut page, APPLY);
    assert!(desktop.take().is_empty());
    assert!(page.view().notice.unwrap().contains("hours and minutes"));

    edit(&mut page, "night-end", "6:15");
    desktop.change("/settling", json!(true));
    press(&mut page, APPLY);
    assert_eq!(
        desktop.take(),
        [request(
            "set_color",
            json!({"mode": "scheduled", "kelvin": 2750, "start_minute": 1290,
                   "end_minute": 375, "temporary": "on"})
        )]
    );
    assert_eq!(page.view().notice, None);
    assert!(page.unsaved().is_none());
    assert_eq!(page.refresh_within(), Some(SETTLING));

    let (mut page, _) = colors(report());
    press(&mut page, "night-on");
    press(&mut page, "night-off");
    assert!(page.unsaved().is_none(), "that is what is in use");
    press(&mut page, "night-on");
    press(&mut page, DISCARD);
    assert_eq!(row(&page, "night-off").kind, RowKind::Choice(true));
    for unreadable in ["", "24:00", "7:60", "700", "+7:00", "007:00"] {
        edit(&mut page, "night-start", unreadable);
        press(&mut page, "night-schedule");
        press(&mut page, APPLY);
        assert!(page.view().notice.is_some(), "{unreadable}");
    }
}

#[test]
fn a_profile_is_chosen_in_file_explorer_and_removed_here() {
    let (mut page, desktop) = colors(report());
    assert_eq!(
        row(&page, "profile-name:card0-DP-1").label,
        "Color profile: Desk monitor D65"
    );
    assert_eq!(
        row(&page, "profile-name:card0-eDP-1").label,
        "No color profile"
    );
    assert!(form_helpers::row(&page.view(), "remove-profile:card0-eDP-1").is_none());
    press(&mut page, "remove-profile:card0-DP-1");
    assert_eq!(
        desktop.take(),
        [request("remove_icc", json!({"display": DESK}))]
    );

    let _explorer = stand_in::answering(|question| {
        assert_eq!(question.filters()[0].extensions(), ["icc", "icm"]);
        None
    });
    press(&mut page, "choose-profile:card0-eDP-1");
    assert!(row(&page, "profile-name:card0-eDP-1")
        .label
        .contains("File Explorer"));
    assert!(!row(&page, "choose-profile:card0-DP-1").enabled);
    assert!(page.refresh_within().is_some(), "the answer is awaited");
    page.refresh();
    assert!(
        desktop.take().is_empty(),
        "the desktop is not asked meanwhile"
    );

    // A file's name need not be text.
    let path = std::ffi::OsString::from_vec(b"/home/me/desk\xff.icc".to_vec());
    assert!(stand_in::answer_waiting(Answer::Files {
        files: vec![path.into()],
        replace: Vec::new(),
        filter: 0,
    }));
    desktop.change("/settling", json!(true));
    desktop.change("/color/importing", json!(PANEL));
    page.refresh();
    assert_eq!(
        desktop.take(),
        [request(
            "import_icc",
            json!({"display": PANEL, "path": b"/home/me/desk\xff.icc"})
        )]
    );
    assert!(row(&page, "profile-name:card0-eDP-1")
        .label
        .contains("Reading"));
    desktop.say(report());
    page.refresh();

    press(&mut page, "choose-profile:card0-eDP-1");
    assert!(stand_in::answer_waiting(Answer::Cancelled));
    page.refresh();
    assert_eq!(page.view().notice, None);
    press(&mut page, "choose-profile:card0-eDP-1");
    assert!(stand_in::answer_waiting(Answer::Unavailable(
        "File Explorer is gone.".into()
    )));
    page.refresh();
    assert_eq!(
        page.view().notice.as_deref(),
        Some("File Explorer is gone.")
    );
}

#[test]
fn a_desktop_without_the_service_is_named_and_offers_only_refresh() {
    let restart = "Restart SeedDesk to change display settings here.";
    let mut newer = report();
    newer["version"] = json!(2);
    for answer in [
        json!({"status": "refused", "reason": "invalid_argument"}),
        newer,
    ] {
        let reply = || relay::static_reply(serde_json::to_vec(&answer).unwrap());
        let mut pages: [Box<dyn Model>; 2] = [
            Box::new(Arrangement::with_relay(reply())),
            Box::new(Colors::with_relay(reply())),
        ];
        for page in &mut pages {
            page.refresh();
            let view = page.view();
            assert_eq!(view.notice.as_deref(), Some(restart));
            assert_eq!(view.rows.len(), 2, "what the page is for, and Refresh");
            assert_eq!(view.rows[1].id, REFRESH);
            assert_eq!(page.refresh_within(), None);
        }
    }
    let mut page = Arrangement::new();
    page.refresh();
    assert!(page.view().notice.unwrap().contains("could not be reached"));
    let mut page = Colors::with_relay(Box::new(|_| Err(NoAnswer::StillWorking("slow".into()))));
    page.refresh();
    assert!(page
        .view()
        .notice
        .unwrap()
        .contains("did not answer in time"));
    assert_eq!((wire::SERVICE, wire::VERSION), ("display_settings", 1));
}

/// The states a person meets, for the frames as well as for the sizes.
fn states() -> Vec<View> {
    let mut views = Vec::new();
    let mut off = report();
    off["displays"][1]["enabled"] = json!(false);
    off["displays"][1]["menu_bar_edges"] = json!([]);
    let mut mirrored = report();
    mirrored["displays"][1]["mirrored"] = json!(true);
    mirrored["displays"][1]["adaptive_sync"] = json!(true);
    mirrored["displays"][1]["adaptive_sync_refused"] = json!(true);
    for said in [report(), alone(), off, mirrored] {
        let (mut page, _) = arrangement(said);
        press(&mut page, "display:card0-DP-1");
        views.push(page.view());
    }
    let (mut page, desktop) = arrangement(report());
    let mut blocked = staged(&displays());
    blocked["obstacle"] = json!("The primary display would be too small. Choose a larger resolution, a smaller scale or another primary display.");
    desktop.stage(blocked);
    press(&mut page, "scale:150");
    views.push(page.view());

    let (mut page, _) = colors(report());
    views.push(page.view());
    press(&mut page, "night-schedule");
    views.push(page.view());
    let mut trying = alone();
    trying["settling"] = json!(true);
    trying["problems"] = json!(["The display settings are in use, but could not be saved."]);
    trying["color"]["mode"] = json!("scheduled");
    trying["color"]["warm"] = json!(true);
    views.push(colors(trying).0.view());
    let mut older = Colors::with_relay(Box::new(|_| Ok(b"{}".to_vec())));
    older.refresh();
    views.push(older.view());
    views
}

#[test]
fn both_tabs_fit_at_every_size_in_english() {
    for view in states() {
        keep_form_at_every_size(&view);
    }
}

#[test]
fn both_tabs_fit_at_every_size_in_german() {
    regional::with_preferences(&german_us(), || {
        let views = states();
        for view in &views {
            keep_form_at_every_size(view);
        }
        let label = |view: usize, id| form_helpers::row_label(&views[view], id).to_owned();
        assert_eq!(label(0, "arrangement-group"), "Bildschirmanordnung");
        assert_eq!(
            label(0, "position:card0-DP-1"),
            "2 – DP-1 (DEL 41E3): 2560 × 1440, ab 1920, 0"
        );
        assert_eq!(
            dropdown(&views[0], "orientation").shown().0,
            "Nicht gedreht"
        );
        assert_eq!(label(5, "night-light-group"), "Nachtlicht");
    });
}

struct Open {
    window: TestWindow<Settings>,
    answered: mpsc::Receiver<()>,
    desktop: Desktop,
}

impl Open {
    fn page(report: Value, height: i32) -> Self {
        let desktop = Desktop::saying(report);
        let (woken, answered) = mpsc::channel();
        let page = super::with_models(
            Text::new().unwrap(),
            || {
                let woken = woken.clone();
                Box::new(move || {
                    let _ = woken.send(());
                })
            },
            Arrangement::with_relay(desktop.relay()),
            Colors::with_relay(desktop.relay()),
        );
        let window = open_page_window(1280, height, PageId::Displays, Box::new(page), true);
        let mut open = Self {
            window,
            answered,
            desktop,
        };
        open.settle(0);
        open
    }

    fn tabs(&mut self) -> &mut Tabbed {
        page_mut::<Tabbed>(&mut self.window, PageId::Displays)
    }

    /// Waits until a tab has read what it shows and answered what was pressed.
    fn settle(&mut self, tab: usize) {
        loop {
            let form = self.form(tab);
            if form.loaded() && !form.save_in_progress() {
                return;
            }
            self.answered.recv().expect("the form answers");
            self.window.turn();
        }
    }

    fn form(&mut self, tab: usize) -> &mut seeddesk_control_ui::form::App {
        self.tabs()
            .tab_mut::<FormPage>(tab)
            .expect("a form")
            .controls()
    }

    fn reveal(&mut self, setting: &str, tab: usize) -> Option<String> {
        self.form(tab).focus = None;
        let page = self.window.app_mut().shell.current().expect("the page");
        assert!(page.reveal(setting), "{setting}");
        self.window.turn();
        self.settle(tab);
        self.form(tab).focus.clone()
    }
}

#[test]
fn every_setting_search_finds_is_brought_to_the_person() {
    for preferences in [regional::Preferences::default(), german_us()] {
        regional::with_preferences(&preferences, || {
            for said in [report(), alone()] {
                let several = said["displays"].as_array().unwrap().len() > 1;
                let mut open = Open::page(said, 800);
                // What comes into view, and whether it is a control that takes the keyboard.
                for (tab, setting, found, control) in [
                    (0, "Screen resolution", "resolution", true),
                    (0, "Refresh rate", "refresh-rate", true),
                    (0, "Scaling", "scale", true),
                    (0, "Orientation", "orientation", true),
                    (0, "Display arrangement", "arrangement-group", false),
                    (0, "Primary display", "primary", false),
                    (0, "Mirror", "mirror", several),
                    (0, "Adaptive Sync", "adaptive-sync", false),
                    (0, "Menu bar position", "menu-bar-edge", true),
                    (1, "Night Light", "night-light-group", false),
                    (1, "Color temperature", "temperature", true),
                    (1, "Color profiles", "profiles-group", false),
                ] {
                    let settings = entry(PageId::Displays).tabs[tab].settings;
                    assert!(settings.contains(&setting), "{setting}");
                    let focus = open.reveal(setting, tab);
                    if control {
                        assert_eq!(focus.as_deref(), Some(found), "{setting}");
                    }
                    let form = open.form(tab);
                    let shown: Vec<_> = form
                        .layout()
                        .into_iter()
                        .map(|(index, _)| form.view.rows[index].id.clone())
                        .collect();
                    assert!(shown.iter().any(|id| id == found), "{setting}: {shown:?}");
                }
                assert_eq!(
                    entry(PageId::Displays).every_setting().count(),
                    12,
                    "every setting is looked for above"
                );
            }
        });
    }
}

#[test]
fn each_section_opens_its_tab_and_unsaved_choices_hold_the_window() {
    let mut open = Open::page(report(), 480);
    open.window
        .with(|app, desk| app.show_section(desk, "display-color"));
    open.settle(1);
    assert!(form_helpers::row(&open.form(1).view.clone(), "night-off").is_some());
    open.window
        .with(|app, desk| app.show_section(desk, "displays"));
    open.desktop.stage(staged(&displays()));
    // Below the part of the form that first came into view, whose controls wait a moment.
    assert_eq!(
        open.reveal("Use this display", 0).as_deref(),
        Some("enabled")
    );
    open.window.key(Keysym::Return);
    open.settle(0);
    assert_eq!(
        open.desktop.take_changes(),
        [edited(PANEL, &json!({"edit": "enabled", "on": false}))]
    );
    assert!(matches!(
        open.tabs().preclose(),
        Preclose::Unsaved("the display settings")
    ));
    open.desktop.change("/settling", json!(true));
    open.tabs().save_before_close();
    open.settle(0);
    assert_eq!(
        open.desktop.take_changes()[0]["operation"],
        "apply_displays"
    );
    assert!(matches!(open.tabs().preclose(), Preclose::Clean));
}

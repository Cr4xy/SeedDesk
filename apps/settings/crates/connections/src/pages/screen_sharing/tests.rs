use super::{
    model::{Controller, Problem},
    service::{self, Program, Snapshot},
    view::ScreenSharing,
};
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_control_ui::Model;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

fn snapshot(remember: bool, programs: &[&str]) -> Snapshot {
    Snapshot {
        version: 1,
        remember,
        programs: programs
            .iter()
            .map(|program| Program {
                program: (*program).into(),
                name: program.strip_prefix("flatpak:").map(str::to_owned),
                displays: vec!["card0-DP-1".into(), "card0-HDMI-A-1".into()],
            })
            .collect(),
        error: None,
    }
}

type Replies = VecDeque<Result<Vec<u8>, NoAnswer>>;
type Calls = Arc<Mutex<Vec<Value>>>;

fn fixture(replies: Replies) -> (Controller, Calls) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let mut replies = replies;
    let controller = Controller::with_relay(Box::new(move |body| {
        recorded
            .lock()
            .unwrap()
            .push(serde_json::from_slice(body).unwrap());
        replies
            .pop_front()
            .expect("one response for each expected call")
    }));
    (controller, calls)
}

fn answer(snapshot: &Snapshot) -> Result<Vec<u8>, NoAnswer> {
    Ok(serde_json::to_vec(snapshot).unwrap())
}

fn activate(model: &mut ScreenSharing, id: &str) {
    seeddesk_settings_ui::test_support::form_helpers::press(model, id);
}

fn labels(model: &ScreenSharing) -> Vec<String> {
    model
        .view()
        .rows
        .iter()
        .map(|row| row.label.clone())
        .collect()
}

#[track_caller]
fn action_of(model: &ScreenSharing, label: &str) -> String {
    model
        .view()
        .rows
        .iter()
        .find(|row| row.label == label)
        .and_then(|row| row.action_id.clone())
        .unwrap_or_else(|| panic!("a control labelled {label}"))
}

#[track_caller]
fn forget_action_of(model: &ScreenSharing, program_label: &str) -> String {
    model
        .view()
        .rows
        .iter()
        .skip_while(|row| row.label != program_label)
        .find(|row| row.label == "Forget")
        .and_then(|row| row.action_id.clone())
        .unwrap_or_else(|| panic!("no Forget control after {program_label:?}"))
}

#[test]
fn every_operation_is_one_exact_request() {
    let on = snapshot(true, &[]);
    let listed = snapshot(true, &["/usr/bin/sunshine"]);
    let (mut controller, calls) = fixture(
        [
            answer(&snapshot(false, &[])),
            answer(&on),
            answer(&listed),
            answer(&on),
        ]
        .into(),
    );
    controller.refresh();
    controller.set_remember(true);
    controller.refresh();
    controller.forget("/usr/bin/sunshine");
    assert_eq!(
        *calls.lock().unwrap(),
        vec![
            json!({"service": "screen_sharing_preferences", "version": 1, "operation": "query"}),
            json!({"service": "screen_sharing_preferences", "version": 1, "operation": "set_remember", "remember": true}),
            json!({"service": "screen_sharing_preferences", "version": 1, "operation": "query"}),
            json!({"service": "screen_sharing_preferences", "version": 1, "operation": "forget", "program": "/usr/bin/sunshine"}),
        ]
    );
    assert!(controller.snapshot().unwrap().programs.is_empty());
}

#[test]
fn a_program_that_is_not_listed_is_refused_without_asking() {
    let (mut controller, calls) = fixture([answer(&snapshot(true, &[]))].into());
    controller.forget("/usr/bin/sunshine");
    assert_eq!(controller.problem(), Some(&Problem::InvalidSelection));
    controller.refresh();
    controller.forget("/usr/bin/sunshine");
    assert_eq!(controller.problem(), Some(&Problem::InvalidSelection));
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[test]
fn replies_are_read_strictly() {
    let valid = serde_json::to_vec(&snapshot(true, &["/usr/bin/sunshine"])).unwrap();
    assert!(service::decode(&valid).is_ok());
    let confined = serde_json::to_vec(&snapshot(true, &["flatpak:org.example.Stream"])).unwrap();
    assert_eq!(
        service::decode(&confined).unwrap().programs[0].label(),
        "org.example.Stream"
    );
    let base = serde_json::to_value(snapshot(true, &["/usr/bin/sunshine"])).unwrap();
    let mut invalid = Vec::new();
    for change in [
        json!({"version": 2}),
        json!({"programs": [{"program": "relative/sunshine", "displays": []}]}),
        json!({"programs": [{"program": "/usr/bin/a", "name": "a", "displays": []}]}),
        json!({"programs": [{"program": "flatpak:org.example.A", "name": "a\nb", "displays": []}]}),
        json!({"programs": [{"program": "/usr/bin/a\nb", "displays": []}]}),
        json!({"programs": [{"program": "/usr/bin/a", "displays": ["x".repeat(257)]}]}),
        json!({"programs": [{"program": "/usr/bin/a", "displays": vec!["d"; 9]}]}),
        json!({"programs": [
            {"program": "/usr/bin/a", "displays": []},
            {"program": "/usr/bin/a", "displays": []}
        ]}),
        json!({"error": "x".repeat(1025)}),
        json!({"surprise": true}),
    ] {
        let mut value = base.clone();
        value
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        invalid.push(value);
    }
    let many = (0..17)
        .map(|index| json!({"program": format!("/usr/bin/p{index}"), "displays": []}))
        .collect::<Vec<_>>();
    let mut value = base.clone();
    value["programs"] = Value::Array(many);
    invalid.push(value);
    for value in invalid {
        assert_eq!(
            service::decode(&serde_json::to_vec(&value).unwrap()),
            Err(()),
            "{value}"
        );
    }
}

#[test]
fn the_page_shows_the_choice_and_forgets_the_exact_program() {
    let listed = snapshot(true, &["/usr/bin/sunshine", "/usr/bin/obs"]);
    let forgotten = snapshot(true, &["/usr/bin/obs"]);
    let (controller, calls) = fixture(
        [
            answer(&snapshot(false, &[])),
            answer(&snapshot(true, &[])),
            answer(&listed),
            answer(&forgotten),
        ]
        .into(),
    );
    let mut model = ScreenSharing::with_controller(controller);
    model.refresh();
    let shown = labels(&model);
    assert!(shown.contains(&"Remember screen sharing: Off".to_owned()));
    assert!(!shown.contains(&"No program is remembered yet.".to_owned()));

    let switch = action_of(&model, "Remember screen sharing: Off");
    activate(&mut model, &switch);
    assert!(labels(&model).contains(&"No program is remembered yet.".to_owned()));

    model.refresh();
    let shown = labels(&model);
    assert!(shown.contains(&"/usr/bin/sunshine".to_owned()));
    assert!(shown.contains(&"Displays: card0-DP-1, card0-HDMI-A-1".to_owned()));
    let forget = forget_action_of(&model, "/usr/bin/sunshine");
    activate(&mut model, &forget);
    assert_eq!(
        calls.lock().unwrap().last().unwrap()["program"],
        "/usr/bin/sunshine"
    );
    assert!(!labels(&model).contains(&"/usr/bin/sunshine".to_owned()));
    // The spent control names nothing now, so pressing it again asks nothing.
    activate(&mut model, &forget);
    assert_eq!(calls.lock().unwrap().len(), 4);
}

#[test]
fn a_confined_application_is_shown_by_its_name_and_forgotten_by_its_key() {
    let listed = snapshot(true, &["flatpak:org.example.Stream"]);
    let (controller, calls) = fixture([answer(&listed), answer(&snapshot(true, &[]))].into());
    let mut model = ScreenSharing::with_controller(controller);
    model.refresh();
    let shown = labels(&model);
    assert!(
        shown.contains(&"org.example.Stream".to_owned()),
        "{shown:?}"
    );
    assert!(!shown.contains(&"flatpak:org.example.Stream".to_owned()));
    let forget = forget_action_of(&model, "org.example.Stream");
    activate(&mut model, &forget);
    assert_eq!(
        calls.lock().unwrap().last().unwrap()["program"],
        "flatpak:org.example.Stream"
    );
}

#[test]
fn turning_remembering_off_asks_while_it_would_forget_programs() {
    let listed = snapshot(true, &["/usr/bin/sunshine"]);
    let (controller, calls) = fixture(
        [
            answer(&listed),
            answer(&listed),
            answer(&snapshot(false, &[])),
        ]
        .into(),
    );
    let mut model = ScreenSharing::with_controller(controller);
    model.refresh();
    let enabled = |model: &ScreenSharing, label: &str| {
        let view = model.view();
        let row = view.rows.iter().find(|row| row.label == label);
        row.unwrap_or_else(|| panic!("{label}")).enabled
    };
    const SWITCH: &str = "Remember screen sharing: On";
    const KEEP: &str = "Keep remembering";
    const FORGET_ALL: &str = "Yes, turn off and forget every program";
    let before = labels(&model);
    assert!(!enabled(&model, KEEP) && !enabled(&model, FORGET_ALL));
    let switch = action_of(&model, SWITCH);
    activate(&mut model, &switch);
    assert_eq!(
        calls.lock().unwrap().len(),
        1,
        "nothing is forgotten unasked"
    );
    assert!(enabled(&model, KEEP) && enabled(&model, FORGET_ALL));
    assert!(!enabled(&model, SWITCH));
    assert_eq!(labels(&model), before, "asking moves nothing");

    activate(&mut model, "remember-off:keep");
    assert!(!enabled(&model, FORGET_ALL) && enabled(&model, SWITCH));
    // Only an answer to a question that stands turns it off.
    activate(&mut model, "remember-off:confirm");
    assert_eq!(calls.lock().unwrap().len(), 1);

    activate(&mut model, &switch);
    model.refresh();
    assert!(enabled(&model, FORGET_ALL), "reading again keeps asking");
    activate(&mut model, "remember-off:confirm");
    let asked = calls.lock().unwrap();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[2]["operation"], "set_remember");
    assert_eq!(asked[2]["remember"], false);
    drop(asked);
    assert!(labels(&model).contains(&"Remember screen sharing: Off".to_owned()));
    assert!(!labels(&model).contains(&KEEP.to_owned()));
}

#[test]
fn turning_remembering_off_with_nothing_remembered_is_one_press() {
    let (controller, calls) =
        fixture([answer(&snapshot(true, &[])), answer(&snapshot(false, &[]))].into());
    let mut model = ScreenSharing::with_controller(controller);
    model.refresh();
    let shown = labels(&model);
    assert!(!shown.contains(&"Keep remembering".to_owned()));
    assert!(!shown.contains(&"Remembered programs".to_owned()));
    let switch = action_of(&model, "Remember screen sharing: On");
    activate(&mut model, &switch);
    assert_eq!(calls.lock().unwrap()[1]["remember"], false);
}

#[test]
fn the_remembered_programs_have_a_heading_and_one_without_displays_names_none() {
    let mut listed = snapshot(true, &["/usr/bin/sunshine", "/usr/bin/obs"]);
    listed.programs[0].displays.clear();
    let (controller, _) = fixture([answer(&listed)].into());
    let mut model = ScreenSharing::with_controller(controller);
    model.refresh();
    let shown = labels(&model);
    let at = |label: &str| shown.iter().position(|shown| shown == label).unwrap();
    assert!(at("Remembered programs") < at("/usr/bin/sunshine"));
    let displays: Vec<_> = shown
        .iter()
        .filter(|label| label.starts_with("Displays:"))
        .collect();
    assert_eq!(displays, ["Displays: card0-DP-1, card0-HDMI-A-1"]);
    crate::service_locale::in_language(seeddesk_locale::Language::German, || {
        let shown = labels(&model);
        for label in [
            "Gemerkte Programme",
            "Weiter merken",
            "Ja, ausschalten und alle Programme vergessen",
        ] {
            assert!(shown.contains(&label.to_owned()), "{label}");
        }
    });
}

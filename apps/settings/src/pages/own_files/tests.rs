use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use seeddesk_app_services::{desktop_service::NoAnswer, regional::Language};
use seeddesk_control_ui::Model;
use seeddesk_settings_ui::test_support::{form_helpers::press, with_language};
use serde_json::{json, Value};

use super::{
    model::{Controller, Problem},
    service::{self, Entry, Reply},
    view::OwnFiles,
};

fn key(byte: char) -> String {
    std::iter::repeat_n(byte, 64).collect()
}

fn entry(byte: char, app_label: &str, shown_place: &str, write: bool) -> Entry {
    Entry {
        key: key(byte),
        app_label: app_label.into(),
        shown_place: shown_place.into(),
        write,
    }
}

fn reply_entries(entries: &[Entry]) -> Result<Vec<u8>, NoAnswer> {
    Ok(serde_json::to_vec(&json!({
        "result": "own_files",
        "version": 1,
        "entries": entries,
    }))
    .unwrap())
}

fn reply_unavailable(code: &str) -> Result<Vec<u8>, NoAnswer> {
    Ok(serde_json::to_vec(&json!({
        "result": "unavailable",
        "version": 1,
        "code": code,
    }))
    .unwrap())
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

fn labels(model: &OwnFiles) -> Vec<String> {
    model
        .view()
        .rows
        .iter()
        .map(|row| row.label.clone())
        .collect()
}

#[track_caller]
fn forget_action_of(model: &OwnFiles, app_label: &str) -> String {
    model
        .view()
        .rows
        .iter()
        .skip_while(|row| row.label != app_label)
        .find(|row| row.label == "Forget" || row.label == "Vergessen")
        .and_then(|row| row.action_id.clone())
        .unwrap_or_else(|| panic!("no Forget control after {app_label:?}"))
}

#[test]
fn lists_two_entries_and_forgets_the_chosen_one() {
    let editor = entry('a', "Code Editor", "/home/alice/projects/SeedDesk", true);
    let viewer = entry(
        'b',
        "org.example.Viewer",
        "/home/alice/.config/seeddesk",
        false,
    );
    let (controller, calls) = fixture(
        [
            reply_entries(&[editor.clone(), viewer.clone()]),
            reply_entries(std::slice::from_ref(&viewer)),
        ]
        .into(),
    );
    let mut model = OwnFiles::with_controller(controller);
    model.refresh();

    let shown = labels(&model);
    assert!(shown.contains(&"Code Editor".to_owned()), "{shown:?}");
    assert!(
        shown.contains(&"/home/alice/projects/SeedDesk".to_owned()),
        "{shown:?}"
    );
    assert!(shown.contains(&"can change files".to_owned()), "{shown:?}");
    assert!(
        shown.contains(&"org.example.Viewer".to_owned()),
        "{shown:?}"
    );
    assert!(
        shown.contains(&"/home/alice/.config/seeddesk".to_owned()),
        "{shown:?}"
    );
    assert!(shown.contains(&"can read files".to_owned()), "{shown:?}");
    assert!(model.view().notice.is_none());

    let forget_editor = forget_action_of(&model, "Code Editor");
    press(&mut model, &forget_editor);

    assert_eq!(
        *calls.lock().unwrap(),
        vec![
            json!({"service": "own_files", "version": 1, "operation": "list"}),
            json!({"service": "own_files", "version": 1, "operation": "forget", "key": editor.key}),
        ]
    );
    let after = labels(&model);
    assert!(!after.contains(&"Code Editor".to_owned()), "{after:?}");
    assert!(
        after.contains(&"org.example.Viewer".to_owned()),
        "{after:?}"
    );
    assert!(model.view().notice.is_none());

    // Pressing the already-spent Forget control again asks nothing.
    press(&mut model, &forget_editor);
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[test]
fn refused_or_lost_reply_leaves_the_list_unchanged() {
    let editor = entry('a', "Code Editor", "/home/alice/projects/SeedDesk", true);
    let viewer = entry(
        'b',
        "org.example.Viewer",
        "/home/alice/.config/seeddesk",
        false,
    );
    let both = vec![editor.clone(), viewer.clone()];

    // Refused by desktop (`unavailable` reply) leaves both entries shown and sets a notice.
    let (controller, _calls) = fixture(
        [
            reply_entries(&both),
            reply_unavailable("invalid_entry"),
            reply_entries(&both),
            Err(NoAnswer::Unreachable("desktop gone".into())),
            reply_entries(&both),
            Err(NoAnswer::StillWorking("timed out".into())),
            Err(NoAnswer::Unreachable("still gone".into())),
        ]
        .into(),
    );
    let mut model = OwnFiles::with_controller(controller);
    model.refresh();
    let forget_editor = forget_action_of(&model, "Code Editor");

    // 1. Desktop refusal keeps both entries intact.
    press(&mut model, &forget_editor);
    let after_refused = labels(&model);
    assert!(after_refused.contains(&"Code Editor".to_owned()));
    assert!(after_refused.contains(&"org.example.Viewer".to_owned()));
    assert_eq!(
        model.view().notice.as_deref(),
        Some("The desktop refused that entry. Press Refresh, then try again.")
    );

    // 2. Refresh restores live state, then unreachable failure keeps both entries intact.
    press(&mut model, "refresh");
    assert!(model.view().notice.is_none());
    let forget_editor = forget_action_of(&model, "Code Editor");
    press(&mut model, &forget_editor);
    let after_lost = labels(&model);
    assert!(after_lost.contains(&"Code Editor".to_owned()));
    assert!(after_lost.contains(&"org.example.Viewer".to_owned()));
    assert_eq!(
        model.view().notice.as_deref(),
        Some("Kept answers could not be reached. Press Refresh to try again.")
    );

    // 3. Unconfirmed timeout queries List once; if List also fails, the list stays intact.
    press(&mut model, "refresh");
    let forget_editor = forget_action_of(&model, "Code Editor");
    press(&mut model, &forget_editor);
    let after_timeout = labels(&model);
    assert!(after_timeout.contains(&"Code Editor".to_owned()));
    assert!(after_timeout.contains(&"org.example.Viewer".to_owned()));
    assert_eq!(
        model.view().notice.as_deref(),
        Some("The desktop did not answer in time, so it is not known whether your last change was saved. Press Refresh to see what applies now.")
    );
}

#[test]
fn replies_are_decoded_strictly_and_german_strings_render() {
    let valid =
        reply_entries(&[entry('0', "Editor", "/home/alice/projects/SeedDesk", true)]).unwrap();
    assert!(matches!(
        service::decode(&valid),
        Ok(Reply::OwnFiles { entries }) if entries.len() == 1
    ));
    assert!(matches!(
        service::decode(&reply_unavailable("mismatch").unwrap()),
        Ok(Reply::Unavailable { code }) if code == "mismatch"
    ));

    for bad in [
        json!({"result": "own_files", "version": 2, "entries": []}),
        json!({"result": "own_files", "version": 1, "entries": [
            {"key": "short", "app_label": "Editor", "shown_place": "/a", "write": false}
        ]}),
        json!({"result": "own_files", "version": 1, "entries": [
            {"key": key('a'), "app_label": "Editor", "shown_place": "/a", "write": false},
            {"key": key('a'), "app_label": "Editor", "shown_place": "/a", "write": false}
        ]}),
        json!({"result": "own_files", "version": 1, "entries": [
            {"key": key('a'), "app_label": "Bad\nName", "shown_place": "/a", "write": false}
        ]}),
        json!({"result": "own_files", "version": 1, "entries": [], "extra": true}),
    ] {
        assert_eq!(service::decode(&serde_json::to_vec(&bad).unwrap()), Err(()));
    }

    with_language(Language::German, || {
        let (controller, _) = fixture(
            [reply_entries(&[
                entry('a', "Editor", "/home/alice/projects/SeedDesk", true),
                entry('b', "Viewer", "/home/alice/.config/seeddesk", false),
            ])]
            .into(),
        );
        let mut model = OwnFiles::with_controller(controller);
        model.refresh();
        let view = model.view();
        assert_eq!(view.title, "Zugriff auf SeedDesks Dateien");
        let shown: Vec<_> = view.rows.iter().map(|row| row.label.as_str()).collect();
        assert!(shown.contains(&"kann Dateien ändern"), "{shown:?}");
        assert!(shown.contains(&"kann Dateien lesen"), "{shown:?}");
        assert!(shown.contains(&"Vergessen"), "{shown:?}");
    });

    assert_eq!(
        crate::activation::page_of("own-files"),
        Some(crate::page::PageId::OwnFiles)
    );
    assert!(crate::page::PageId::OwnFiles.protected());

    let (mut controller, _) = fixture([reply_entries(&[])].into());
    controller.forget(&key('a'));
    assert_eq!(controller.problem(), Some(&Problem::InvalidSelection));
}

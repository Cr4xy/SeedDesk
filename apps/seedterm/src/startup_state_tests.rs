//! Window save/restore tests using `SealedShell` so tabs know their cwd without spawning real
//! shells.

use super::*;
use crate::test_support::test_window;
use std::os::unix::ffi::OsStrExt;
use std::sync::Arc;

fn sealed_in(home: &Path, directory: &Path) -> crate::pty::Pty {
    let specification = crate::sealed_shell::Specification {
        account: "seeddesk".into(),
        host: "seeddesk".into(),
        home: home.to_path_buf(),
        ..crate::sealed_shell::Specification::default()
    };
    crate::pty::Pty::sealed(Arc::new(specification), None, Some(directory), None)
        .expect("a sealed terminal")
}

#[test]
fn a_saved_window_keeps_each_tabs_directory_and_the_tab_in_front() {
    let home = PathBuf::from("/home/seeddesk");
    let mut window = test_window();
    window.with(|terminal, _| {
        let app = &mut terminal.panes[0].app;
        app.tabs[0].run_for_test(sealed_in(&home, &home.join("project")));
        app.open_detached_tab();
        app.tabs[1].run_for_test(sealed_in(&home, &home.join("notes and plans")));
        // A tab with no shell behind it has no directory to keep, and still
        // counts, so the tab in front is the same one when it comes back.
        app.open_detached_tab();
        app.select_tab(1);
    });
    let id = window.window();
    assert_eq!(
        window.startup_state(id),
        json!({
            "v": 1,
            "tabs": [
                {"directory": "/home/seeddesk/project"},
                {"directory": "/home/seeddesk/notes and plans"},
                {}
            ],
            "front": 1
        })
    );
}

#[test]
fn malformed_data_for_a_saved_window_changes_nothing() {
    let mut window = test_window();
    let before = window.app().panes[0].app.tabs[0].id;
    for state in [
        Value::Null,
        json!(5),
        json!("tabs"),
        json!([{"directory": "/"}]),
        json!({}),
        json!({"v": 1}),
        json!({"v": "1", "tabs": [{"directory": "/"}]}),
        json!({"v": 2, "tabs": [{"directory": "/"}]}),
        json!({"v": 1, "tabs": "/"}),
        json!({"v": 1, "tabs": []}),
        json!({"v": 1, "tabs": [3, "/", null, [{"directory": "/"}]]}),
    ] {
        window.restore_startup_state(state.clone());
        let terminal = window.app();
        let app = &terminal.panes[0].app;
        assert_eq!(app.tabs.len(), 1, "{state} opened a tab");
        assert_eq!(app.tabs[0].id, before, "{state} replaced the first tab");
        assert_eq!(app.active, 0);
        assert!(terminal.restoring.is_none(), "{state} left tabs to open");
        assert!(app.status.is_empty(), "{state} raised a notice");
    }
}

#[test]
fn saved_tabs_are_read_back_with_what_is_not_understood_ignored() {
    let saved = decode(&json!({
        "v": 1,
        "tabs": [
            {"directory": "/srv/site", "title": "from a later SeedTerm"},
            {"directory": "relative/path"},
            {"directory": 7},
            {}
        ],
        "front": 3,
        "split": true
    }));
    assert_eq!(
        saved,
        Some(Saved {
            tabs: vec![Some(PathBuf::from("/srv/site")), None, None, None],
            front: 3,
        })
    );
    assert_eq!(
        decode(&json!({"v": 1, "tabs": [{}, {}], "front": 9})).map(|saved| saved.front),
        Some(0),
        "a front that names no tab is the first"
    );
    assert_eq!(
        decode(&json!({"v": 1, "tabs": [{}], "front": -1})).map(|saved| saved.front),
        Some(0)
    );

    let unreadable = PathBuf::from(std::ffi::OsStr::from_bytes(b"/home/\xff"));
    let kept = encode(
        &[
            Some(PathBuf::from("/srv/site")),
            None,
            Some(unreadable),
            Some(PathBuf::from("relative")),
        ],
        1,
    );
    assert_eq!(
        kept,
        json!({"v": 1, "tabs": [{"directory": "/srv/site"}, {}, {}, {}], "front": 1}),
        "a directory that cannot be written as an absolute path is kept as not known"
    );
    assert_eq!(
        decode(&kept),
        Some(Saved {
            tabs: vec![Some(PathBuf::from("/srv/site")), None, None, None],
            front: 1,
        })
    );
}

#[test]
fn a_window_started_again_opens_the_tabs_its_first_tab_does_not_stand_for() {
    let saved = Saved {
        tabs: vec![Some(PathBuf::from("/a")), Some(PathBuf::from("/b")), None],
        front: 1,
    };
    let opening = |directory: Option<&str>, front| Opening {
        directory: directory.map(PathBuf::from),
        front,
    };

    let (waiting, first_is_front) = saved.clone().openings(true);
    assert_eq!(
        Vec::from(waiting),
        vec![opening(Some("/b"), true), opening(None, false)],
        "the first tab is already where the first saved one was"
    );
    assert!(!first_is_front);

    let (waiting, first_is_front) = saved.clone().openings(false);
    assert_eq!(
        Vec::from(waiting),
        vec![
            opening(Some("/a"), false),
            opening(Some("/b"), true),
            opening(None, false),
        ],
        "a first tab whose shell runs elsewhere stays, and the first saved tab opens beside it"
    );
    assert!(!first_is_front);

    let (waiting, first_is_front) = Saved { front: 0, ..saved }.openings(true);
    assert_eq!(waiting.len(), 2);
    assert!(first_is_front, "the first tab stays in front");
}

#[test]
fn the_data_kept_stays_within_what_a_window_may_keep() {
    let long = "d".repeat(180);
    let directories: Vec<Option<PathBuf>> = (0..40)
        .map(|tab| Some(PathBuf::from(format!("/home/seeddesk/{tab:02}/{long}"))))
        .collect();
    let kept = encode(&directories, 37);
    assert!(serde_json::to_vec(&kept).unwrap().len() <= MAX_STATE_BYTES);
    let saved = decode(&kept).expect("the tabs are kept");
    assert_eq!(saved.tabs.len(), 40, "every tab is kept");
    assert_eq!(saved.front, 37, "and the one in front");
    assert_eq!(
        saved.tabs[0], directories[0],
        "the first tabs keep their directories"
    );
    assert_eq!(saved.tabs[39], None, "the last ones give theirs up");
}

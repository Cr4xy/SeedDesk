use super::*;
use crate::test_support::open_window;
use seeddesk_app_window::shell::test::TestWindow;
use serde_json::json;

fn open_files(window: &mut TestWindow<crate::Notepad>, paths: &[PathBuf]) {
    window.app_mut().app.open_paths(paths.to_vec());
    for _ in paths {
        window.app_mut().app.finish_open_for_test();
    }
    window.turn();
}

fn file_tabs(window: &TestWindow<crate::Notepad>) -> Vec<PathBuf> {
    window
        .app
        .tabs
        .iter()
        .filter_map(|tab| match &tab.record.backing {
            Backing::File { path } => Some(path.clone()),
            Backing::Local { .. } => None,
        })
        .collect()
}

#[test]
fn a_saved_window_opens_its_files_again_with_the_front_one_in_front() {
    let (app, scratch) = App::scratch("startup-state-kept");
    let first = scratch.path("first.txt");
    let second = scratch.path("second.txt");
    seeddesk_atomic_file::write(&first, "first file\nsecond line\n").unwrap();
    seeddesk_atomic_file::write(&second, "another file\n").unwrap();
    let mut window = open_window(app);
    assert_eq!(
        window.startup_state(window.window()),
        Value::Null,
        "a window of notes alone keeps nothing"
    );
    open_files(&mut window, &[first.clone(), second.clone()]);
    // The window's own note stays first; the files follow it.
    assert_eq!(file_tabs(&window), [first.clone(), second.clone()]);
    window.app_mut().app.tabs[1].document.place_caret(6, false);
    window.app_mut().app.select_tab(1);

    let state = window.startup_state(window.window());
    assert_eq!(
        state,
        json!({
            "v": 1,
            "files": [{"path": first, "caret": 6}, {"path": second, "caret": 0}],
            "front": 0
        })
    );
    assert!(
        !state.to_string().contains("first file"),
        "no text is kept: {state}"
    );

    let (fresh, _fresh_scratch) = App::scratch("startup-state-restored");
    let mut restored = open_window(fresh);
    restored.restore_startup_state(state);
    for _ in 0..2 {
        restored.app_mut().app.finish_open_for_test();
    }
    restored.turn();
    assert_eq!(file_tabs(&restored), [first.clone(), second]);
    let front = restored.app.active_tab().unwrap();
    assert!(
        matches!(&front.record.backing, Backing::File { path } if *path == first),
        "the file that was in front is in front again"
    );
    assert_eq!(front.document.caret(), 6);
    assert!(restored.app.startup_carets.0.is_empty());
}

#[test]
fn malformed_or_missing_startup_state_is_passed_over_quietly() {
    let (app, scratch) = App::scratch("startup-state-malformed");
    let present = scratch.path("present.txt");
    seeddesk_atomic_file::write(&present, "here").unwrap();
    let mut window = open_window(app);
    let tabs = window.app.tabs.len();
    for state in [
        Value::Null,
        json!("files"),
        json!([1, 2]),
        json!({"v": 1}),
        json!({"v": 1, "files": "present.txt"}),
        json!({
            "v": 1,
            "files": [
                12,
                null,
                {"caret": 3},
                {"path": 7},
                {"path": [47, 300]},
                {"path": "present.txt", "caret": 2},
                {"path": scratch.path("missing.txt"), "caret": 2},
                {"path": scratch.root}
            ],
            "front": "first"
        }),
    ] {
        window.restore_startup_state(state.clone());
        window.app_mut().app.finish_open_for_test();
        window.turn();
        assert_eq!(window.app.tabs.len(), tabs, "{state}");
        assert!(window.app.startup_carets.0.is_empty(), "{state}");
        assert!(
            !window.app.status_words().text.contains("missing.txt"),
            "a file that is gone is passed over without a word"
        );
    }

    // What is understood is used, from any version, beside what is not: the
    // file that was in front is gone, so the one that is left opens behind
    // the tab in front, and its caret stops at the end of its text.
    let active = window.app.active;
    window.restore_startup_state(json!({
        "v": 7,
        "files": [
            {"path": scratch.path("missing.txt"), "caret": 1},
            {"path": present, "caret": 99_999, "selection": [1, 2]}
        ],
        "front": 0,
        "folded": {"lines": [3]}
    }));
    window.app_mut().app.finish_open_for_test();
    window.turn();
    assert_eq!(file_tabs(&window), [present]);
    assert_eq!(window.app.active, active);
    assert_eq!(window.app.tabs.last().unwrap().document.caret(), 4);
}

#[test]
fn a_window_of_many_files_keeps_those_that_fit_and_always_the_front_one() {
    let (app, scratch) = App::scratch("startup-state-budget");
    let paths: Vec<PathBuf> = (0..40)
        .map(|index| scratch.path(&format!("{index:02}-{}.txt", "a long file name ".repeat(5))))
        .collect();
    for path in &paths {
        seeddesk_atomic_file::write(path, "text").unwrap();
    }
    let mut window = open_window(app);
    open_files(&mut window, &paths);
    assert_eq!(file_tabs(&window), paths);
    let last = window.app.tabs.len() - 1;
    window.app_mut().app.select_tab(last);

    let state = window.startup_state(window.window());
    assert!(
        serde_json::to_vec(&state).unwrap().len() <= BUDGET,
        "{state}"
    );
    let kept: Vec<PathBuf> = state["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| PathBuf::from(file["path"].as_str().unwrap()))
        .collect();
    assert!(kept.len() > 1 && kept.len() < paths.len(), "{kept:?}");
    let (front, rest) = kept.split_last().unwrap();
    assert_eq!(front, paths.last().unwrap(), "the tab in front is kept");
    assert_eq!(rest, &paths[..rest.len()], "trailing files are left out");
    assert_eq!(state["front"], json!(kept.len() - 1));
}

#[test]
fn a_file_name_that_is_not_utf8_is_kept_as_its_bytes_and_read_back_exactly() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let (app, scratch) = App::scratch("startup-state-bytes");
    let mut name = scratch.root.clone().into_os_string().into_vec();
    name.extend_from_slice(b"/caf\xe9.txt");
    let path = PathBuf::from(std::ffi::OsString::from_vec(name.clone()));
    seeddesk_atomic_file::write(&path, "bytes").unwrap();
    let mut window = open_window(app);
    open_files(&mut window, std::slice::from_ref(&path));
    let state = window.startup_state(window.window());
    assert_eq!(state["files"][0]["path"], json!(name));

    let (fresh, _fresh_scratch) = App::scratch("startup-state-bytes-restored");
    let mut restored = open_window(fresh);
    restored.restore_startup_state(state);
    restored.app_mut().app.finish_open_for_test();
    restored.turn();
    let opened = file_tabs(&restored);
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].as_os_str().as_bytes(), name.as_slice());
}

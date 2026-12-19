use super::*;
use seeddesk_app_file_browser::shell::{self, test::TestWindow, Application as _};
use seeddesk_app_file_browser::test_support::Directory;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

fn home(category: &str) -> Directory {
    let scratch = Directory::new(category);
    for folder in ["music", "photos"] {
        std::fs::create_dir(scratch.join(folder)).expect("a folder");
    }
    scratch
}

fn open(scratch: &Directory) -> TestWindow<crate::Explorer> {
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new(crate::TITLE, 720, 480),
        |desk, window| {
            crate::Explorer::fixture_open(desk, window, scratch.path.clone(), scratch.path.clone())
                .expect("File Explorer's window opens on a scratch directory")
        },
    )
}

fn text(path: &Path) -> &str {
    path.to_str().expect("a scratch path is UTF-8")
}

#[test]
fn a_saved_window_keeps_each_tabs_folder_the_front_tab_and_the_view() {
    let scratch = home("startup-state-kept");
    let mut window = open(&scratch);
    assert!(window.app().keeps_startup_state());
    window.with(|explorer, _| {
        explorer.app.open_tab(scratch.join("photos"), false);
        explorer.app.open_tab(scratch.join("music"), false);
        explorer.app.show_tab(2);
        explorer.app.set_view(View::Grid);
    });
    assert_eq!(
        window.startup_state(window.window()),
        json!({
            "v": 1,
            "tabs": [
                {"folder": text(&scratch.path)},
                {"folder": text(&scratch.join("music"))},
                {"folder": text(&scratch.join("photos"))},
            ],
            "front": 2,
            "view": "grid",
        })
    );
}

#[test]
fn restoring_a_saved_window_opens_its_tabs_and_shows_the_one_in_front() {
    let scratch = home("startup-state-restored");
    let mut window = open(&scratch);
    let (music, photos) = (scratch.join("music"), scratch.join("photos"));
    let saved = json!({
        "v": 1,
        "tabs": [{"folder": text(&music)}, {"folder": text(&photos)}],
        "front": 1,
        "view": "preview",
    });
    window.restore_startup_state(saved.clone());
    let browser = &window.app().app;
    assert_eq!(
        browser.tab_directories(),
        [music.as_path(), photos.as_path()]
    );
    assert_eq!(browser.shown_tab(), 1);
    assert_eq!(browser.directory, photos);
    assert_eq!(browser.view, View::Preview);
    assert_eq!(
        window.startup_state(window.window()),
        saved,
        "the window keeps again exactly what it stood up from"
    );
}

#[test]
fn restoring_passes_over_malformed_data_and_folders_that_are_gone() {
    let scratch = home("startup-state-malformed");
    let mut window = open(&scratch);
    let (music, photos) = (scratch.join("music"), scratch.join("photos"));
    for nonsense in [
        Value::Null,
        json!("music"),
        json!([{"folder": text(&music)}]),
        json!({"tabs": [{"folder": text(&music)}]}),
        json!({"v": 2, "tabs": [{"folder": text(&music)}]}),
        json!({"v": 1, "tabs": "music"}),
        json!({
            "v": 1,
            "tabs": [{"folder": "relative/music"}, {"folder": text(&scratch.join("gone"))}],
        }),
    ] {
        window.restore_startup_state(nonsense.clone());
        let browser = &window.app().app;
        assert_eq!(browser.tab_count(), 1, "{nonsense}");
        assert_eq!(browser.directory, scratch.path, "{nonsense}");
    }
    window.restore_startup_state(json!({
        "v": 1,
        "tabs": [
            {"folder": text(&scratch.join("gone"))},
            {"folder": 7},
            "photos",
            {"folder": [47, 300]},
            {"place": "/"},
            {"folder": text(&music)},
            {"folder": text(&photos)},
        ],
        "front": 4,
        "view": "sideways",
        "later": {"something": "newer"},
    }));
    let browser = &window.app().app;
    assert_eq!(
        browser.tab_directories(),
        [music.as_path(), photos.as_path()]
    );
    assert_eq!(
        browser.shown_tab(),
        0,
        "the front tab was unreadable or gone, so the next folder is in front"
    );
    assert_eq!(browser.directory, music);
    assert_eq!(browser.view, View::List, "an unknown view changes nothing");
}

#[test]
fn a_folder_whose_name_is_not_utf8_is_kept_by_its_bytes() {
    let scratch = home("startup-state-bytes");
    let odd = scratch.join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
    std::fs::create_dir(&odd).expect("a folder with a Latin-1 name");
    let mut window = open(&scratch);
    window.with(|explorer, _| explorer.app.open_tab(odd.clone(), false));
    let state = window.startup_state(window.window());
    assert_eq!(
        state["tabs"][1],
        json!({"folder": odd.as_os_str().as_bytes()}),
        "kept as the array of its bytes"
    );

    let mut restored = open(&scratch);
    restored.restore_startup_state(state);
    assert_eq!(
        restored.app().app.tab_directories(),
        [scratch.path.as_path(), odd.as_path()]
    );
}

#[test]
fn a_window_with_more_tabs_than_fit_keeps_the_ones_nearest_the_front() {
    let scratch = home("startup-state-bounded");
    let long = scratch.join("a".repeat(200));
    std::fs::create_dir(&long).expect("a folder with a long name");
    let mut window = open(&scratch);
    window.with(|explorer, _| {
        for _ in 0..30 {
            explorer.app.open_tab(long.clone(), false);
        }
    });
    let state = window.startup_state(window.window());
    let encoded = serde_json::to_vec(&state).expect("plain data");
    assert!(encoded.len() <= MAX_STATE_BYTES, "{} bytes", encoded.len());
    let tabs = state["tabs"].as_array().expect("some tabs are kept");
    assert!(tabs.len() > 1 && tabs.len() < 31, "{} tabs", tabs.len());
    assert_eq!(tabs[0], json!({"folder": text(&scratch.path)}));
    assert_eq!(state["front"], 0);
}

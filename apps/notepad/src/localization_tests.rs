//! Real application behavior with a deterministic presentation context.
use crate::{
    app::{App, Command},
    dialog::Modal,
    test_support::{open_window_with, run_window_command, with_language},
    view, Notepad, INITIAL_HEIGHT, INITIAL_WIDTH,
};
use seeddesk_app_services::regional::Language;
use seeddesk_app_window::shell::{test::TestWindow, Application};

#[track_caller]
fn window(app: App) -> TestWindow<Notepad> {
    open_window_with(
        app,
        crate::messages::text(crate::TITLE),
        INITIAL_WIDTH,
        INITIAL_HEIGHT,
        None,
    )
}
#[test]
fn catalogs_validate_and_preserve_opaque_named_arguments() {
    crate::messages::CATALOG.validate().unwrap();
    with_language(Language::German, || {
        let value = "Find {count} ä/世界.txt";
        assert_eq!(
            crate::messages::format("Saved {title}", &[("title", value)]),
            format!("{value} wurde gespeichert")
        );
        assert_eq!(
            crate::messages::plural("comparison.removed", 1, &[("count", "1")]),
            "1 Zeile wurde entfernt."
        );
        assert_eq!(
            crate::messages::plural("comparison.removed", 2, &[("count", "2")]),
            "2 Zeilen wurden entfernt."
        );
    });
}
#[test]
fn german_commands_and_save_discard_dialog_use_real_window_routes() {
    with_language(Language::German, || {
        let (app, _scratch) = App::scratch("german-commands");
        let mut window = window(app);
        window.type_text("# Find Save\n\nÄpfel 世界 {count}");
        let bytes = window
            .app
            .active_tab()
            .unwrap()
            .document
            .text()
            .as_bytes()
            .to_vec();
        assert_eq!(
            window.app.command_table().get(Command::Save).unwrap().name,
            "Speichern"
        );
        assert_eq!(window.app.active_tab().unwrap().record.title(), "Unbenannt");
        assert!(run_window_command(&mut window, Command::CloseTab as u32));
        let Some(Modal::Confirm(confirm)) = &window.app.modal else {
            panic!("shared unsaved question")
        };
        assert_eq!(
            confirm.question.title(),
            "Änderungen an „Unbenannt“ speichern?"
        );
        assert!(confirm
            .question
            .choices()
            .iter()
            .any(|choice| choice.label == "Nicht speichern"));
        assert_eq!(
            window.app.active_tab().unwrap().document.text().as_bytes(),
            bytes
        );
        // Cancel through the shared question's actual key route.
        window.press_key(seeddesk_app_widgets::keys::Key::Escape);
        assert!(window.app.modal.is_none());
        assert_eq!(
            window.app.active_tab().unwrap().document.text().as_bytes(),
            bytes
        );
        assert!(run_window_command(&mut window, Command::Save as u32));
        assert!(!window.app.status_words().text.is_empty());
        assert_eq!(
            window.app.active_tab().unwrap().document.text().as_bytes(),
            bytes
        );
        // A saved local note remains in the library and closes without asking.
        let saved = window.app.active_tab().unwrap().record.id.clone();
        assert!(run_window_command(&mut window, Command::CloseTab as u32));
        assert!(window.app.modal.is_none());
        assert_eq!(
            window
                .app
                .store
                .read_content(&saved)
                .unwrap()
                .as_deref()
                .unwrap()
                .as_bytes(),
            bytes
        );
        assert!(window.app.active_tab().unwrap().document.text().is_empty());
        // The fresh unsaved note still requires a real discard decision.
        let kept = window.app.active_tab().unwrap().record.id.clone();
        window.type_text(" changed");
        assert!(run_window_command(&mut window, Command::CloseTab as u32));
        let discard = seeddesk_app_documents::commands::DOCUMENT_COMMAND_START;
        assert_eq!(
            window.app.window_commands().get(discard).unwrap().name,
            "Nicht speichern"
        );
        assert!(run_window_command(&mut window, discard));
        assert!(window.app.tabs.iter().all(|tab| tab.record.id != kept));
        assert!(window.app.active_tab().unwrap().document.text().is_empty());
    });
}
#[test]
fn live_language_change_rebuilds_rename_geometry_without_changing_drafts() {
    let (mut window, _scratch) = with_language(Language::English, || {
        let (app, scratch) = App::scratch("live-german");
        let mut window = window(app);
        window.type_text("# Save and Find\n\nText ä 世界 {title}");
        assert!(run_window_command(&mut window, Command::Rename as u32));
        let Some(Modal::Name(prompt)) = &mut window.app_mut().app.modal else {
            panic!("name prompt")
        };
        prompt.field.select_all();
        prompt.field.insert("My Save Find ä {count}");
        prompt.close_after = true;
        (window, scratch)
    });
    let content = window.app.active_tab().unwrap().document.text().to_owned();
    with_language(Language::German, || {
        window.with(|notepad, desk| notepad.appearance_changed(desk, true));
        window.resize(420, 400);
        let Some(Modal::Name(prompt)) = &window.app.modal else {
            panic!("name prompt retained")
        };
        assert_eq!(prompt.title, "Texteditor-Datei benennen");
        assert_eq!(prompt.field.text(), "My Save Find ä {count}");
        let layout = &window.layout;
        let modal = layout.modal.as_ref().unwrap();
        let answers = view::modal_answers(window.app.modal.as_ref().unwrap());
        assert_eq!(answers.len(), modal.frame.buttons.len());
        for (answer, area) in answers.iter().zip(&modal.frame.buttons) {
            assert!(
                area.width
                    >= window
                        .fonts
                        .toolbar
                        .measure(answer.label, seeddesk_app_widgets::theme::text_size())
            );
            assert!(area.x >= 0 && area.right() <= 420);
        }
        assert_eq!(window.app.active_tab().unwrap().document.text(), content);
        let inventory = crate::inspect::inventory(&window.app, &window.layout, 1024);
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label.contains("Texteditor-Datei benennen")));
    });
    with_language(Language::English, || {
        window.with(|notepad, desk| notepad.appearance_changed(desk, true));
        assert_eq!(window.app.active_tab().unwrap().document.text(), content);
        let Some(Modal::Name(prompt)) = &window.app.modal else {
            panic!("name prompt retained")
        };
        assert_eq!(prompt.field.text(), "My Save Find ä {count}");
    });
}

#[test]
fn nested_owned_errors_refresh_and_long_external_details_stay_exact() {
    let source = crate::messages::notice("The file is not text Notepad can edit", &[]);
    let owned = crate::messages::context(
        "Loading this tab's text: {error}. Notepad will retry; you can also choose Retry.",
        &[],
        "error",
        source,
        "This tab's text could not be loaded. Notepad will retry; you can also choose Retry.",
    );
    let english = with_language(Language::English, || owned.render());
    let german = with_language(Language::German, || owned.render());
    assert_ne!(english, german);
    assert!(german.contains("bearbeiten"));
    let detail = "External Save {count} ä 世界\n".repeat(500);
    let notice = crate::messages::context(
        "Loading this tab's text: {error}. Notepad will retry; you can also choose Retry.",
        &[],
        "error",
        detail.clone().into(),
        "This tab's text could not be loaded. Notepad will retry; you can also choose Retry.",
    );
    with_language(Language::German, || {
        let rendered = notice.render();
        assert!(rendered.ends_with(&detail));
        assert!(rendered.starts_with("Der Text dieses Tabs konnte nicht geladen werden."));
    });
}

#[test]
fn persisted_user_names_are_never_localized() {
    let (mut app, _scratch) = App::scratch("user-name-preservation");
    let name = "Untitled Save Find ä {count}";
    app.active_tab_mut().unwrap().record.backing = crate::store::Backing::Local {
        name: Some(name.to_owned()),
        saved: true,
    };
    for language in [Language::German, Language::English] {
        with_language(language, || {
            app.refresh_language();
            assert_eq!(
                app.active_tab().unwrap().record.title().as_bytes(),
                name.as_bytes()
            );
            assert!(app.window_title().contains(name));
        });
    }
}

#[track_caller]
fn german_file_save_fixture(
    category: &str,
    prepare: impl FnOnce(&std::path::Path),
    check_german: impl FnOnce(&TestWindow<Notepad>, &std::path::Path, &[u8]),
) -> (TestWindow<Notepad>, crate::app::ScratchStore) {
    with_language(Language::German, || {
        let (app, scratch) = App::scratch(category);
        let path = scratch.path("Untitled Save ä {count}.txt");
        prepare(&path);
        let mut window = window(app);
        window
            .app_mut()
            .app
            .active_tab_mut()
            .unwrap()
            .record
            .backing = crate::store::Backing::File { path: path.clone() };
        window.type_text("# Save Find\n\nÄpfel 世界 {title}");
        let before = window
            .app
            .active_tab()
            .unwrap()
            .document
            .text()
            .as_bytes()
            .to_vec();
        window.with(|notepad, desk| {
            assert!(notepad.command(desk, notepad.window, Command::Save as u32));
            notepad.app.finish_saves_for_test();
        });
        check_german(&window, &path, &before);
        (window, scratch)
    })
}

#[test]
fn german_save_preserves_file_bytes_and_rewords_the_retained_status() {
    let (mut window, _scratch) = german_file_save_fixture(
        "german-file-save",
        |p| {
            seeddesk_atomic_file::write(p, b"original").unwrap();
        },
        |window, path, before| {
            assert_eq!(std::fs::read(path).unwrap(), before);
            assert!(window.app.status_words().text.contains("wurde gespeichert"));
            assert!(window
                .app
                .status_words()
                .text
                .contains("Untitled Save ä {count}.txt"));
        },
    );
    with_language(Language::English, || {
        window.with(|notepad, desk| notepad.appearance_changed(desk, true));
        assert!(window.app.status_words().text.starts_with("Saved "));
        assert!(window
            .app
            .status_words()
            .text
            .contains("Untitled Save ä {count}.txt"));
    });
}

#[test]
fn german_save_failure_keeps_document_bytes_and_owned_error_identity() {
    let (mut window, _scratch) = german_file_save_fixture(
        "german-file-save-failure",
        |p| {
            std::fs::create_dir(p).unwrap();
        },
        |window, _path, before| {
            assert_eq!(
                window.app.active_tab().unwrap().document.text().as_bytes(),
                before
            );
            assert!(window
                .app
                .status_words()
                .text
                .contains("gespeichert werden"));
            assert!(window
                .app
                .status_words()
                .text
                .contains("Untitled Save ä {count}.txt"));
        },
    );
    let before = window.app.active_tab().unwrap().document.text().to_owned();
    with_language(Language::English, || {
        window.with(|notepad, desk| notepad.appearance_changed(desk, true));
        assert!(window.app.status_words().text.starts_with("cannot save "));
        assert!(window
            .app
            .status_words()
            .text
            .contains("Untitled Save ä {count}.txt"));
        assert_eq!(window.app.active_tab().unwrap().document.text(), before);
    });
}

#[test]
fn bounded_catalog_defects_fail_without_exposing_argument_values() {
    let private = "Opaque user text ä 世界 {value}";
    let panic = std::panic::catch_unwind(|| {
        crate::messages::format("missing_catalog_key", &[("value", private)])
    })
    .unwrap_err();
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap();
    assert!(message.contains("catalog message is invalid: missing_catalog_key"));
    assert!(!message.contains(private));
    assert!(
        std::panic::catch_unwind(|| { crate::messages::notice("comparison.removed", &[]) })
            .is_err(),
        "a plural without its required count must fail"
    );
}

fn long_lossy_path(base: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let mut bytes = base.as_os_str().as_bytes().to_vec();
    for _ in 0..14 {
        bytes.push(b'/');
        bytes.extend(std::iter::repeat_n(0xff, 200));
    }
    bytes.extend_from_slice(b"/Save Find {path}.txt");
    std::path::PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

#[test]
fn long_lossy_path_failed_open_keeps_full_standing_details_across_language_change() {
    let (mut window, _scratch, shown) = with_language(Language::English, || {
        let (app, scratch) = App::scratch("long-path-language");
        let path = long_lossy_path(&scratch.path("not-created"));
        let shown = path.display().to_string();
        assert!(shown.len() > 4096);
        let mut window = window(app);
        window.type_text("# Save Find\n\nUntouched ä 世界 {path}");
        window.with(|notepad, _| {
            notepad.app.open_path(&path);
            notepad.app.finish_open_for_test();
        });
        assert!(window.app.status_words().text.contains(&shown));
        assert!(window
            .app
            .status_words()
            .text
            .contains("cannot open this file"));
        (window, scratch, shown)
    });
    let content = window
        .app
        .active_tab()
        .unwrap()
        .document
        .text()
        .as_bytes()
        .to_vec();
    with_language(Language::German, || {
        window.with(|notepad, desk| notepad.appearance_changed(desk, true));
        let words = window.app.status_words();
        assert!(words.text.contains(&shown));
        assert!(words
            .text
            .contains("Die Datei konnte nicht geöffnet werden"));
        assert!(words.is_trouble());
        assert_eq!(
            window.app.active_tab().unwrap().document.text().as_bytes(),
            content
        );
    });
}

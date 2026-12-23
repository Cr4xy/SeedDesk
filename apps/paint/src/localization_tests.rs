//! Real painter and command behavior; fixtures stay independent of host preferences.
use crate::{
    app::{App, Command},
    commands::WindowCommand,
    test_support::open_window as window,
    tool::Tool,
};
use seeddesk_app_services::regional::{self, Language, Preferences, Region};
use seeddesk_app_window::shell::Application;
fn preferences(language: Language) -> Preferences {
    Preferences {
        language,
        region: Some(Region::UnitedStates),
        ..Preferences::default()
    }
}
#[test]
fn catalogs_validate_and_interpolate_user_text_once() {
    crate::messages::CATALOG.validate().unwrap();
    regional::with_preferences(&preferences(Language::German), || {
        let value = "Save ä 世界 {size}";
        assert_eq!(
            crate::messages::format(
                "The unsaved picture could not be read: {trouble}",
                &[("trouble", value)]
            ),
            format!("Das ungespeicherte Bild konnte nicht gelesen werden: {value}")
        );
        assert_eq!(
            crate::messages::plural("brush.width", 1, &[("size", "1")]),
            "Breite 1 Pixel"
        );
        assert_eq!(
            crate::messages::plural("brush.width", 2, &[("size", "2")]),
            "Breite 2 Pixel"
        );
    });
}
#[test]
fn german_commands_resize_and_shared_discard_dialog_preserve_pixels() {
    regional::with_preferences(&preferences(Language::German), || {
        let mut window = window();
        assert_eq!(
            window
                .app
                .command_table()
                .get(Command::FlipAcross)
                .unwrap()
                .name,
            "Horizontal spiegeln"
        );
        assert_eq!(Tool::Eraser.label(), "Radierer");
        let at = window.app.placement().window_point(20.5, 20.5);
        window.click(at.0, at.1);
        let pixels = window.app.image.clone();
        window
            .with(|paint, desk| assert!(paint.command(desk, paint.window, Command::Resize as u32)));
        assert!(window.app.dialog.is_some());
        window.resize(560, 480);
        let dialog = window.app.dialog.as_ref().unwrap();
        let layout = window.app.layout().dialog(dialog, &window.text);
        assert!(layout.panel().x >= 0 && layout.panel().right() <= 560);
        for (index, label, field) in &layout.fields {
            assert!(
                label.width
                    >= window.text.measure(
                        dialog.panel.field(*index),
                        seeddesk_app_widgets::theme::text_size()
                    )
            );
            assert!(label.right() <= field.x && field.right() <= layout.panel().right());
        }
        let inventory = crate::inspect::inventory(&window.app, &window.text, 1024);
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label.contains("Bildgröße ändern")));
        window.press_key(seeddesk_app_widgets::keys::Key::Escape);
        window.app_mut().app.request_close();
        window.with(|paint, _| {
            paint.app.document.lay_out(paint.app.layout().window);
        });
        let inventory = crate::inspect::inventory(&window.app, &window.text, 1024);
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label == "Änderungen an „Unbenannt“ speichern?"));
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label == "Nicht speichern"));
        assert_eq!(window.app.image, pixels);
        window.press_key(seeddesk_app_widgets::keys::Key::Escape);
        assert_eq!(window.app.image, pixels);
        window.app_mut().app.request_close();
        let discard = seeddesk_app_documents::commands::DOCUMENT_COMMAND_START;
        assert_eq!(
            window.app.window_commands().get(discard).unwrap().name,
            "Nicht speichern"
        );
        window.with(|paint, desk| assert!(paint.command(desk, paint.window, discard)));
        assert!(window.app.document.question().is_none());
        assert_eq!(window.app.image, pixels);
    });
}
#[test]
fn live_language_change_keeps_painted_and_draft_text_and_rewords_status() {
    let mut window = regional::with_preferences(&preferences(Language::English), window);
    regional::with_preferences(&preferences(Language::English), || {
        window.app_mut().app.choose_tool(Tool::Text);
        let at = window.app.placement().window_point(30.5, 60.5);
        window.click(at.0, at.1);
        window.type_text("Save Find ä 世界 {words}");
    });
    let pixels = window.app.image.clone();
    let draft = window
        .app
        .lettering
        .as_ref()
        .unwrap()
        .field
        .text()
        .to_owned();
    regional::with_preferences(&preferences(Language::German), || {
        window.with(|paint, desk| paint.appearance_changed(desk, true));
        assert_eq!(window.app.image, pixels);
        assert_eq!(window.app.lettering.as_ref().unwrap().field.text(), draft);
        assert!(window.app.status.text().contains("Geben Sie den Text ein"));
        assert!(window.app.window_title().contains("Zeichnen"));
        assert_eq!(window.app.document.kind().saves[0].label, "PNG-Bilder");
        assert_eq!(window.app.document.kind().opens[0].label, "Bilder");
        assert_eq!(
            window
                .app
                .window_commands()
                .get(WindowCommand::Accept.id())
                .unwrap()
                .name,
            "Text übernehmen"
        );
    });
    regional::with_preferences(&preferences(Language::English), || {
        window.with(|paint, desk| paint.appearance_changed(desk, true));
        assert_eq!(window.app.image, pixels);
        assert_eq!(window.app.lettering.as_ref().unwrap().field.text(), draft);
        assert!(window.app.status.text().contains("Type the words"));
    });
}

#[test]
fn nested_owned_errors_refresh_and_long_external_details_stay_exact() {
    let source = crate::messages::notice("The recovery file ended early", &[]);
    let owned = crate::messages::context(
        "The unsaved picture could not be read: {trouble}",
        &[],
        "trouble",
        source,
        "The unsaved picture could not be read.",
    );
    let english = regional::with_preferences(&preferences(Language::English), || owned.render());
    let german = regional::with_preferences(&preferences(Language::German), || owned.render());
    assert_ne!(english, german);
    assert!(german.contains("endet zu früh"));
    let detail = "External Save {count} ä 世界\n".repeat(500);
    let notice = crate::messages::context(
        "The unsaved picture could not be read: {trouble}",
        &[],
        "trouble",
        detail.clone().into(),
        "The unsaved picture could not be read.",
    );
    regional::with_preferences(&preferences(Language::German), || {
        let rendered = notice.render();
        assert!(rendered.ends_with(&detail));
        assert!(rendered.starts_with("Das ungespeicherte Bild konnte nicht gelesen werden."));
    });
}

#[test]
fn persisted_user_document_names_are_never_localized() {
    let mut app = App::start().unwrap();
    let name = "Untitled Save Find ä {count}";
    app.document.call_it(Some(name.to_owned()));
    for language in [Language::German, Language::English] {
        regional::with_preferences(&preferences(language), || {
            app.refresh_language();
            assert_eq!(app.document.name().as_bytes(), name.as_bytes());
            assert!(app.window_title().contains(name));
        });
    }
}

#[test]
fn german_save_uses_shared_pipeline_and_preserves_png_pixels_and_path() {
    let scratch = seeddesk_app_storage::test_support::Directory::new("paint-german-save");
    let path = scratch.path.join("Untitled Save ä {count}.png");
    let mut window = regional::with_preferences(&preferences(Language::German), window);
    regional::with_preferences(&preferences(Language::German), || {
        window.app_mut().app.drive_saves_for_test();
        window.app_mut().app.document.opened(&path);
        let at = window.app.placement().window_point(25.5, 25.5);
        window.click(at.0, at.1);
        let before = window.app.image.clone();
        window.with(|paint, desk| assert!(paint.command(desk, paint.window, Command::Save as u32)));
        assert_eq!(crate::formats::read(&path).unwrap(), before);
        assert!(window.app.status.text().starts_with("Gespeichert unter "));
        assert!(window
            .app
            .status
            .text()
            .ends_with(&path.display().to_string()));
    });
    regional::with_preferences(&preferences(Language::English), || {
        window.with(|paint, desk| paint.appearance_changed(desk, true));
        assert!(window.app.status.text().starts_with("Saved as "));
        assert!(window
            .app
            .status
            .text()
            .ends_with(&path.display().to_string()));
    });
}

#[test]
fn owned_save_failure_rewords_after_completion_without_touching_the_picture() {
    let scratch = seeddesk_app_storage::test_support::Directory::new("paint-german-save-error");
    let path = scratch.path.join("Untitled Save ä.png");
    std::fs::create_dir(&path).unwrap();
    let mut window = regional::with_preferences(&preferences(Language::German), window);
    let detail = regional::with_preferences(&preferences(Language::German), || {
        window.app_mut().app.drive_saves_for_test();
        window.app_mut().app.document.opened(&path);
        let at = window.app.placement().window_point(25.5, 25.5);
        window.click(at.0, at.1);
        let before = window.app.image.clone();
        window.with(|paint, desk| assert!(paint.command(desk, paint.window, Command::Save as u32)));
        assert!(window.app.status.is_trouble());
        assert!(window
            .app
            .status
            .text()
            .contains("konnte nicht geschrieben werden"));
        assert_eq!(window.app.image, before);
        assert_eq!(window.app.document.path(), Some(path.as_path()));
        assert!(window.app.has_unsaved_work());
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
        // The producer returned a stage; publishing it over this directory
        // failed later in the shared writer, without a producer-owned message.
        let prefix = format!("{} konnte nicht geschrieben werden: ", path.display());
        let detail = window
            .app
            .status
            .text()
            .strip_prefix(&prefix)
            .expect("the complete path has its translated failure context")
            .to_owned();
        assert!(!detail.is_empty());
        detail
    });
    let before = window.app.image.clone();
    regional::with_preferences(&preferences(Language::English), || {
        window.with(|paint, desk| paint.appearance_changed(desk, true));
        assert!(window.app.status.text().contains("could not be written"));
        assert!(window
            .app
            .status
            .text()
            .contains(&path.display().to_string()));
        assert!(window.app.status.is_trouble());
        assert!(window.app.status.text().ends_with(&detail));
        assert_eq!(window.app.image, before);
        assert_eq!(window.app.document.path(), Some(path.as_path()));
        assert!(window.app.has_unsaved_work());
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
    });
}

#[test]
fn german_decoder_refusal_comes_from_the_typed_format_result() {
    regional::with_preferences(&preferences(Language::German), || {
        let error = crate::formats::decode("Save Find ä {count}".as_bytes()).unwrap_err();
        assert_eq!(
            error.render(),
            "Dies ist kein Bild, das Zeichnen öffnen kann."
        );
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
        std::panic::catch_unwind(|| { crate::messages::notice("brush.width", &[]) }).is_err(),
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
    let scratch = seeddesk_app_storage::test_support::Directory::new("paint-long-path-language");
    let path = long_lossy_path(&scratch.path.join("not-created"));
    let shown = path.display().to_string();
    assert!(shown.len() > 4096);
    let mut window = regional::with_preferences(&preferences(Language::English), window);
    regional::with_preferences(&preferences(Language::English), || {
        let at = window.app.placement().window_point(25.5, 25.5);
        window.click(at.0, at.1);
    });
    let pixels = window.app.image.clone();
    regional::with_preferences(&preferences(Language::English), || {
        window.with(|paint, desk| {
            paint.app.open_path(&path);
            assert!(paint.command(
                desk,
                paint.window,
                seeddesk_app_documents::commands::DOCUMENT_COMMAND_START
            ));
        });
        assert!(window.app.status.text().contains(&shown));
        assert_eq!(window.app.image, pixels);
    });
    regional::with_preferences(&preferences(Language::German), || {
        window.with(|paint, desk| paint.appearance_changed(desk, true));
        assert!(window.app.status.text().contains(&shown));
        assert!(window
            .app
            .status
            .text()
            .contains("Die Bilddatei konnte nicht gelesen werden."));
        assert!(window.app.status.is_trouble());
        assert_eq!(window.app.image, pixels);
    });
}

#[test]
fn the_export_panel_fits_its_words_in_every_language() {
    use seeddesk_app_widgets::theme;
    for language in Language::ALL {
        regional::with_preferences(&preferences(language), || {
            let mut window = window();
            window
                .app_mut()
                .app
                .image
                .set(0, 0, crate::image::TRANSPARENT);
            window.resize(560, 420);
            window.app_mut().app.run(Command::ExportJpeg);
            window.turn();
            let dialog = window.app.dialog.as_ref().expect("the export panel");
            let places = window.app.layout().dialog(dialog, &window.text);
            let wide = |words: &str| window.text.measure(words, theme::text_size());
            assert!(places.fields[0].1.width >= wide(dialog.panel.field(0)));
            assert!(places.matte.width >= wide(crate::messages::text("Background")));
            let size = dialog.export.as_ref().unwrap().size_words();
            assert!(places.size.width >= wide(&size), "{size}");
            for (matte, area) in &places.mattes {
                assert!(area.width >= wide(matte.label()) + 24, "{}", matte.label());
            }
        });
    }
}

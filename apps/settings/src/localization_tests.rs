//! Real Settings window behavior, driven by the headless app shell.
use super::*;
use crate::page::{entry, CATALOG};
use seeddesk_app_services::regional::{self, Language, Preferences, Region};
use seeddesk_settings_ui::test_support::{german_us as german, rect_centre};

#[test]
fn inline_message_bounds_keep_opaque_bytes_and_do_not_hide_catalog_defects() {
    let admitted = "ä".repeat(2048);
    let oversized = format!("{admitted}界");
    for (value, separate) in [(&admitted, false), (&oversized, true)] {
        let (message, detail) = crate::localization::owned_with_detail(
            "theme-choice",
            &[("theme", value)],
            "Theme",
            value,
        );
        assert_eq!(detail, if separate { value.as_str() } else { "" });
        for language in [Language::English, Language::German] {
            let shown = message.render(language).unwrap();
            assert_eq!(shown.contains(value), !separate);
            assert_eq!(
                message.key(),
                if separate { "Theme" } else { "theme-choice" }
            );
        }
    }
    for (key, argument) in [("missing-owned-key", "theme"), ("theme-choice", "wrong")] {
        let failure = std::panic::catch_unwind(|| {
            crate::localization::owned_with_detail(
                key,
                &[(argument, &oversized)],
                "Theme",
                &oversized,
            )
        })
        .unwrap_err();
        let diagnostic = failure
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| failure.downcast_ref::<&str>().copied())
            .unwrap();
        assert!(diagnostic.contains(key));
        assert!(!diagnostic.contains(&oversized));
    }
}

fn inventory(window: &mut TestWindow<Settings>) -> serde_json::Value {
    shell::inspect::inventory(&mut window.app_mut().shell, 2048).unwrap()
}

#[test]
fn german_catalog_covers_navigation_and_preserves_canonical_search_results() {
    crate::localization::CATALOG.validate().unwrap();
    for page in &CATALOG {
        for key in std::iter::once(page.title)
            .chain(std::iter::once(page.summary))
            .chain(page.every_setting())
            .chain(page.every_synonym())
            .chain(page.tabs.iter().map(|tab| tab.title))
        {
            for language in [Language::English, Language::German] {
                crate::localization::CATALOG.text(language, key).unwrap();
            }
        }
    }
    regional::with_preferences(&german(), || {
        for (query, page, setting) in [
            ("Hintergrundbild", PageId::Appearance, "Wallpaper"),
            (
                "Tastatur Belegungswechsel",
                PageId::Keyboard,
                "Layout switching shortcut",
            ),
            ("Maus Zeigergeschwindigkeit", PageId::Mouse, "Pointer speed"),
            ("Netzwerk Passwort", PageId::Network, "Wi-Fi passphrase"),
            ("Designs", PageId::AssetRepositories, "Themes"),
            ("Stift Druckkurve", PageId::Tablet, "Pressure curve"),
        ] {
            let hits = shell::search::hits(query);
            assert!(
                hits.contains(&shell::search::Hit::Setting(page, setting)),
                "{query}: {hits:?}"
            );
        }
        assert_eq!(
            entry(PageId::Appearance).display_title(),
            "Erscheinungsbild"
        );
        assert!(
            shell::search::hits("wallpaper").contains(&shell::search::Hit::Setting(
                PageId::Appearance,
                "Wallpaper"
            ))
        );
        assert_eq!(entry(PageId::Appearance).section, "appearance");
        assert_eq!(entry(PageId::Network).tabs[1].section, "network-activity");
        assert_eq!(
            entry(PageId::AssetRepositories).display_title(),
            "Asset-Repositories"
        );
        assert_eq!(entry(PageId::AssetRepositories).section, "app-repositories");
        assert_eq!(
            entry(PageId::Tablet).display_title(),
            "Stift & Grafiktablett"
        );
        assert_eq!(entry(PageId::Tablet).section, "tablet");
        assert!(shell::search::hits("Bildschirmtastatur").is_empty());
    });
    // Region never selects the interface language.
    regional::with_preferences(
        &Preferences {
            region: Some(Region::Germany),
            ..Preferences::default()
        },
        || {
            assert_eq!(entry(PageId::Appearance).display_title(), "Appearance");
        },
    );
}

#[test]
fn a_live_german_switch_relabels_real_sidebar_and_controls_without_changing_drafts_or_ids() {
    regional::with_preferences(&Preferences::default(), || {
        let path = "/tmp/Background {count} — Grüße 日本語.png";
        let preview = "User text: Settings / Keyboard {page} 👩‍💻";
        let (mut model, _requests) = edited(Action::Path, path);
        model.preview_field.set(preview);
        let mut window = open_window(model, false);
        let before = app(&mut window).draft.clone();
        let english_frame = window.frame().pixels;
        let english = inventory(&mut window);
        let ids = |value: &serde_json::Value| {
            value["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|node| node["control_id"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        };
        let english_ids = ids(&english);
        let english_actions = window
            .app()
            .shell
            .command_table()
            .commands
            .into_iter()
            .map(|command| command.action)
            .collect::<Vec<_>>();
        regional::with_preferences(&german(), || {
            window.regional_changed(true);
            assert_eq!(window.title(), "Einstellungen");
            assert_eq!(
                window
                    .app()
                    .shell
                    .command_table()
                    .commands
                    .into_iter()
                    .map(|command| command.action)
                    .collect::<Vec<_>>(),
                english_actions
            );
            let translated = inventory(&mut window);
            let nodes = translated["nodes"].as_array().unwrap();
            assert!(nodes.iter().any(|node| node["label"] == "Erscheinungsbild"));
            assert!(nodes.iter().any(|node| node["label"] == "Persönlich"));
            assert!(nodes.iter().any(|node| node["label"] == "Anwenden"));
            assert_eq!(ids(&translated), english_ids);
            assert_ne!(window.frame().pixels, english_frame);
            assert_eq!(app(&mut window).path.text(), path);
            assert_eq!(app(&mut window).preview_field.text(), preview);
            assert_eq!(app(&mut window).draft, before);
            assert_eq!(window.app().shell.selected, PageId::Appearance);
            let search = layout::search_box(&window.app().shell);
            window.click_in(search).type_text("Hintergrundbild");
            let shell = &window.app().shell;
            assert_eq!(shell.search.text(), "Hintergrundbild");
            assert!(shell.hits.contains(&shell::search::Hit::Setting(
                PageId::Appearance,
                "Wallpaper"
            )));
            assert_eq!(app(&mut window).path.text(), path);
        });
        window.regional_changed(true);
        assert_eq!(window.title(), "Settings");
        assert_eq!(window.app().shell.search.text(), "Hintergrundbild");
        assert_eq!(app(&mut window).path.text(), path);
        assert_eq!(app(&mut window).preview_field.text(), preview);
    });
}

#[test]
fn german_appearance_controls_keep_their_real_hit_targets_at_large_text_sizes() {
    regional::with_preferences(&german(), || {
        let (mut model, _requests) = App::controlled();
        model.page = crate::pages::appearance::app::Page::Colors;
        model.preview_field.set("Einstellungen {font} user draft");
        let mut window = open_window(model, false);
        window.resize(1280, 1000);
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = TextSize::from_percent(160);
        window.change_appearance(snapshot);
        let model = app(&mut window);
        let placed = crate::pages::appearance::layout::compute(model);
        for control in &placed.controls {
            if control.area.is_empty() {
                continue;
            }
            assert_eq!(
                control.area.intersect(placed.window),
                control.area,
                "{}",
                control.label
            );
            let (x, y) = rect_centre(control.area);
            assert_eq!(placed.hit(x, y), Some(control.action), "{}", control.label);
        }
        assert!(placed
            .controls
            .iter()
            .any(|control| control.label == "Auf Standard zurücksetzen"));
        assert_eq!(
            model.preview_field.text(),
            "Einstellungen {font} user draft"
        );
    });
}

#[test]
fn open_notices_and_close_questions_switch_language_and_preserve_external_details() {
    regional::with_preferences(&Preferences::default(), || {
        let (mut model, _requests) = edited(Action::Path, "/tmp/{page} Grüße.png");
        let opaque = "Settings {minimum} /dev/device — Grüße 日本語\n".repeat(200);
        model
            .notice
            .say_owned_with_detail(
                crate::localization::owned(
                    "Close and reopen Settings before applying more changes.",
                    &[],
                ),
                seeddesk_app_widgets::status_line::Tone::Trouble,
                opaque.clone(),
            )
            .unwrap();
        let mut window = open_window(model, false);
        regional::with_preferences(&german(), || {
            window.regional_changed(true);
            let notice = app(&mut window).notice.text();
            assert!(notice.starts_with("Schließen Sie die Einstellungen"));
            assert!(notice.ends_with(&opaque));
            assert_eq!(app(&mut window).path.text(), "/tmp/{page} Grüße.png");
        });
        window.ask_to_close();
        assert_eq!(question(&mut window).title(), "Save changes?");
        regional::with_preferences(&german(), || {
            window.regional_changed(true);
            assert!(question(&mut window).title().contains("speichern"));
            assert!(window.app().shell.leaving.asking());
            assert_eq!(app(&mut window).path.text(), "/tmp/{page} Grüße.png");
        });
    });
}

#[test]
fn a_published_contextual_failure_keeps_all_owned_levels_live_and_external_detail_opaque() {
    use crate::localization::Failure;
    regional::with_preferences(&Preferences::default(), || {
        let opaque = "Settings {detail} /dev/device — Grüße 日本語\n".repeat(200);
        let (mut model, _requests) = edited(Action::Path, "/tmp/draft {context}.png");
        let failure = Failure::context(
            "shortcut-status-failed",
            Failure::context(
                "background-preview-error",
                Failure::owned(
                    "Close and reopen Settings before applying more changes.",
                    &[],
                ),
            ),
        );
        failure.publish(&mut model.notice);
        drop(failure);
        let mut window = open_window(model, false);
        let english = app(&mut window).notice.text().to_owned();
        regional::with_preferences(&german(), || {
            window.regional_changed(true);
            let shown = app(&mut window).notice.text();
            assert!(shown.contains(crate::localization::text("shortcut-status-failed")));
            assert!(shown.contains(crate::localization::text("background-preview-error")));
            assert!(shown.contains(crate::localization::text(
                "Close and reopen Settings before applying more changes."
            )));
            assert_ne!(shown, english);
        });
        window.regional_changed(true);
        assert_eq!(app(&mut window).notice.text(), english);
        let failure = Failure::context(
            "shortcut-status-failed",
            Failure::context(
                "background-preview-error",
                Failure::External(opaque.clone()),
            ),
        );
        failure.publish(&mut app(&mut window).notice);
        drop(failure);
        regional::with_preferences(&german(), || {
            window.regional_changed(true);
            let shown = app(&mut window).notice.text();
            assert!(shown.starts_with(crate::localization::text("shortcut-status-failed")));
            assert!(shown.contains(crate::localization::text("background-preview-error")));
            assert!(shown.ends_with(&opaque));
            assert_eq!(app(&mut window).path.text(), "/tmp/draft {context}.png");
        });
    });
}

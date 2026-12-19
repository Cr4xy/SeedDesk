use super::*;
use crate::regional::{self, Language, Preferences};
use crate::test_helpers::{
    german_preferences as german, run_worker_requests, seeded_app, Directory,
};

#[track_caller]
fn fixture() -> (Directory, App) {
    let text = "Cancel\nRename {name}\nSpeichern: Ä\n".as_bytes();
    seeded_app(
        "explorer-german",
        &[],
        &[
            ("Rename", text),
            ("Open {count} Größe.txt", text),
            ("Trash", text),
        ],
    )
}
#[track_caller]
fn choose(app: &mut App, name: &str) {
    let index = app.rows().position(|entry| entry.name == name).unwrap();
    app.select(index);
}

#[test]
fn explorer_catalogs_validate_and_german_commands_keep_action_ids() {
    ui::CATALOG.validate().unwrap();
    let (_directory, app) = fixture();
    let english = app.command_table();
    regional::with_preferences(&german(), || {
        let german = app.command_table();
        assert_eq!(
            english
                .commands
                .iter()
                .map(|command| command.action)
                .collect::<Vec<_>>(),
            german
                .commands
                .iter()
                .map(|command| command.action)
                .collect::<Vec<_>>()
        );
        assert_eq!(ContextMenuAction::Rename.label(), "Umbenennen");
        assert_eq!(Column::Modified.heading(), "Geändert");
        assert_eq!(german.get(100).unwrap().name, "Dateien kopieren");
        assert!(app.summary().contains("3 Einträge"));
        assert_eq!(
            app.row(0).unwrap().path.file_name().unwrap(),
            app.row(0).unwrap().name.as_str()
        );
    });
}

#[test]
fn german_context_menu_geometry_dispatches_the_same_opaque_file() {
    let (_directory, mut app) = fixture();
    regional::with_preferences(&german(), || {
        choose(&mut app, "Open {count} Größe.txt");
        let index = app.selected.unwrap();
        app.context_menu = Some(ContextMenu {
            about: MenuAbout::Entry(index),
            at: (995, 630),
            selected: None,
        });
        let layout = layout::compute(&app);
        let menu = layout.context_menu.as_ref().unwrap();
        assert_eq!(
            menu.placed.panel.intersect(layout.window),
            menu.placed.panel
        );
        let (area, action, label) = menu
            .choices()
            .into_iter()
            .find(|(_, action, _)| *action == ContextMenuAction::Rename)
            .unwrap();
        assert_eq!(label, "Umbenennen");
        assert_eq!(
            menu.placed.action_at(
                &app.menu(),
                f64::from(area.centre_x()),
                f64::from(area.centre_y())
            ),
            Some(action)
        );
        app.activate(Target::ContextMenu(action), false);
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(dialog.title, "Umbenennen");
        assert_eq!(
            dialog.field.as_ref().unwrap().text(),
            "Open {count} Größe.txt"
        );
        assert_eq!(
            dialog.field.as_ref().unwrap().selected(),
            "Open {count} Größe"
        );
        assert!(crate::layout::compute(&app).rename.is_some());
    });
}

#[test]
fn live_language_changes_preserve_an_inline_draft_and_its_target() {
    let (_directory, mut app) = fixture();
    choose(&mut app, "Rename");
    app.window_command(ContextMenuAction::Rename as u32);
    let dialog = app.dialog.as_mut().unwrap();
    let identity = dialog.identity();
    dialog
        .field
        .as_mut()
        .unwrap()
        .set("Cancel {name} Ä neue.txt");
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(dialog.title, "Umbenennen");
        assert_eq!(dialog.identity(), identity);
        assert_eq!(
            dialog.field.as_ref().unwrap().text(),
            "Cancel {name} Ä neue.txt"
        );
        assert_eq!(
            app.rename_path(),
            Some(app.directory.join("Rename").as_path())
        );
        let layout = layout::compute(&app);
        assert!(layout.dialog.is_none());
        let area = layout.rename.unwrap();
        assert_eq!(area.intersect(layout.list.body), area);
    });
    app.appearance_changed();
    let dialog = app.dialog.as_ref().unwrap();
    assert_eq!(dialog.title, "Rename");
    assert_eq!(
        dialog.field.as_ref().unwrap().text(),
        "Cancel {name} Ä neue.txt"
    );
    assert_eq!(dialog.identity(), identity);
}

#[test]
fn german_operation_dialogs_and_retained_progress_use_complete_plurals() {
    let (_directory, mut app) = fixture();
    regional::with_preferences(&german(), || {
        choose(&mut app, "Trash");
        app.window_command(ContextMenuAction::Trash as u32);
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(dialog.title, "Trash in den Papierkorb verschieben?");
        assert_eq!(dialog.confirm, "In den Papierkorb verschieben");
        app.cancel_dialog();
        app.wait_measured_owned(ui::target_message(
            "Copying {name}…",
            "paste.copy.count",
            &["Rename".into(), "Trash".into()],
            &[],
        ));
        assert_eq!(app.busy.as_deref(), Some("2 Einträge werden kopiert…"));
    });
    app.appearance_changed();
    assert_eq!(app.busy.as_deref(), Some("Copying 2 items…"));
}

#[test]
fn preview_and_external_notices_keep_user_bytes_across_language_changes() {
    let (directory, mut app) = fixture();
    choose(&mut app, "Rename");
    let entry = app.selection().unwrap().clone();
    app.preview(&entry, None);
    let original = app.dialog.as_ref().unwrap().message.clone();
    let notice = "Rename {name}\nCancel\nGröße: not owned";
    app.say(notice);
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(dialog.title, "Rename");
        assert_eq!(dialog.message.as_bytes(), original.as_bytes());
        assert_eq!(app.notice.text().as_bytes(), notice.as_bytes());
        assert_eq!(
            std::fs::read(directory.join("Rename")).unwrap(),
            b"Cancel\nRename {name}\nSpeichern: \xc3\x84\n"
        );
    });
}

#[test]
fn german_name_errors_and_large_external_details_survive_a_live_switch() {
    let (_directory, mut app) = fixture();
    app.activate(Target::NewFolder, false);
    app.dialog.as_mut().unwrap().field.as_mut().unwrap().set("");
    app.confirm_dialog();
    assert_eq!(
        app.dialog.as_ref().unwrap().complaint.as_deref(),
        Some("A name cannot be empty.")
    );
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert_eq!(
            app.dialog.as_ref().unwrap().complaint.as_deref(),
            Some("Ein Name darf nicht leer sein.")
        );
    });
    let raw = format!("Rename {{count}}\n{}", "ä".repeat(6000));
    app.notice
        .say_owned_with_detail(
            ui::owned("File operation failed", &[]),
            crate::status_line::Tone::Trouble,
            raw.clone(),
        )
        .unwrap();
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert!(app
            .notice
            .text()
            .starts_with("Dateivorgang fehlgeschlagen\n"));
        assert!(app.notice.text().ends_with(&raw));
    });
}

#[test]
fn lossy_full_paths_remain_complete_outside_template_bounds() {
    use std::os::unix::ffi::OsStringExt;
    let (_directory, mut app) = fixture();
    let raw = std::ffi::OsString::from_vec([vec![b'/'], vec![0xff; 4090]].concat());
    let path = PathBuf::from(raw);
    let displayed = path.display().to_string();
    assert!(displayed.len() > 4096);
    app.directory = path.clone();
    app.activate(Target::NewFolder, false);
    let identity = app.dialog.as_ref().unwrap().identity();
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        let dialog = app.dialog.as_ref().unwrap();
        assert!(dialog
            .message
            .starts_with("Erstellen Sie hier ein Verzeichnis."));
        assert!(dialog.message.ends_with(&displayed));
        assert_eq!(dialog.identity(), identity);
        assert_eq!(app.directory.as_os_str(), path.as_os_str());
    });
    app.cancel_dialog();
    app.directory = PathBuf::from("/");
    app.fixture_checks_inline = false;
    app.go(&path);
    let check = app.take_requests().into_iter().find(|request| {
        matches!(request, Request::InspectNavigation { path: checked, .. } if checked == &path)
    }).expect("the full raw path is inspected by the worker");
    let answer = crate::worker::check_answer(check).unwrap();
    let crate::worker::Event::NavigationInspected {
        path: checked,
        directory: Err(reason),
        ..
    } = &answer
    else {
        panic!("the oversized component cannot be opened: {answer:?}");
    };
    assert_eq!(checked.as_os_str(), path.as_os_str());
    let detail = format!("{displayed}\n{reason}");
    assert!(app.worker_event(answer));
    assert!(app.notice.text().ends_with(&detail));
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert!(app
            .notice
            .text()
            .starts_with("Dieses Verzeichnis kann nicht geöffnet werden."));
        assert!(app.notice.text().ends_with(&detail));
        assert_eq!(app.directory, PathBuf::from("/"));
    });
}

#[test]
fn oversized_device_names_keep_their_bytes_in_retained_dialogs() {
    let (_directory, mut app) = fixture();
    let name = format!("Rename {{name}} {}", "ä".repeat(6000));
    let source = ui::format_presented("Unlock {name}", &[("name", &name)], "Unlock", name.clone());
    app.dialog = Some(Dialog::new(
        DialogKind::Notice,
        source,
        ui::owned("device.encrypted.detail", &[]),
    ));
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        let dialog = app.dialog.as_ref().unwrap();
        assert!(dialog.title.starts_with("Entsperren"));
        assert!(dialog.title.ends_with(&name));
        assert_eq!(dialog.message, "Dieser Datenträger ist verschlüsselt. Geben Sie seine Passphrase ein, um ihn zu öffnen.");
    });
}

#[test]
fn completed_worker_refusals_reword_in_both_directions_without_touching_files() {
    let (directory, mut app) = fixture();
    seeddesk_atomic_file::write(directory.join("Trash"), b"Do not replace this target").unwrap();
    let before = std::fs::read(directory.join("Rename")).unwrap();
    let mut history = crate::recovery::History::default();
    let outcome = crate::worker::perform_with_history(
        Request::Rename {
            path: directory.join("Rename"),
            name: "Trash".into(),
        },
        &mut history,
        &mut |_| {},
    );
    assert!(outcome.failed);
    assert!(outcome.owned_message.is_some());
    assert_eq!(
        outcome.display_message(),
        "Something here is already called Trash."
    );
    app.wait("working".to_owned());
    app.apply_finished(outcome);
    let english = app.notice.text().to_owned();
    let identity = app.dialog.as_ref().unwrap().identity();
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert_ne!(app.notice.text(), english);
        assert!(app.notice.text().contains("Trash"));
        assert_eq!(app.dialog.as_ref().unwrap().message, app.notice.text());
        assert_eq!(app.dialog.as_ref().unwrap().identity(), identity);
    });
    app.appearance_changed();
    assert_eq!(app.notice.text(), english);
    assert_eq!(std::fs::read(directory.join("Rename")).unwrap(), before);
    assert_eq!(
        std::fs::read(directory.join("Trash")).unwrap(),
        b"Do not replace this target"
    );
}

#[test]
fn live_tree_root_captions_keep_loaded_children_expansion_selection_and_focus() {
    let (directory, mut app) = fixture();
    std::fs::create_dir(directory.join("Home")).unwrap();
    std::fs::create_dir(directory.join("Computer")).unwrap();
    app.take_requests();
    let root = (0, app.home.clone());
    let event = app.folder_tree.toggle(&root);
    app.folder_event(event);
    let (request, path) = app.take_tree_list_request();
    app.directory_listed(request, path.clone(), files::list(&path));
    let child = (0, directory.join("Home"));
    app.folder_tree.select(&child);
    app.folder_keys = true;
    let selected = app.folder_tree.selected().cloned();
    let focus = app.focus;
    let rows = app
        .folder_tree
        .rows()
        .into_iter()
        .map(|row| {
            (
                row.node.id.clone(),
                row.node.children.clone(),
                row.node.expanded,
            )
        })
        .collect::<Vec<_>>();
    app.take_requests();
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        let actual = app.folder_tree.rows();
        assert_eq!(
            actual
                .iter()
                .find(|row| row.node.id == root)
                .unwrap()
                .node
                .label,
            "Persönlicher Ordner"
        );
        assert_eq!(
            actual
                .iter()
                .find(|row| row.node.id == child)
                .unwrap()
                .node
                .label,
            "Home"
        );
        assert!(actual
            .iter()
            .any(|row| row.node.label == "Computer" && row.depth > 0));
        for (id, children, expanded) in &rows {
            let now = actual.iter().find(|row| &row.node.id == id).unwrap();
            assert_eq!(&now.node.children, children);
            assert_eq!(&now.node.expanded, expanded);
        }
        assert!(layout::compute(&app).sidebar.folders.is_some());
        assert_eq!(app.folder_tree.selected(), selected.as_ref());
        assert!(app.folder_keys);
        assert_eq!(app.focus, focus);
        assert!(app.take_requests().is_empty());
    });
    app.appearance_changed();
    assert_eq!(
        app.folder_tree
            .rows()
            .iter()
            .find(|row| row.node.id == root)
            .unwrap()
            .node
            .label,
        "Home"
    );
    assert_eq!(app.folder_tree.selected(), selected.as_ref());
}

#[test]
fn archive_worker_validation_keeps_owned_errors_after_completion() {
    let (directory, mut app) = fixture();
    let destination = directory.join("Rename {name}.rar");
    let mut events = run_worker_requests([Request::CreateArchive {
        from: vec![directory.join("Rename")],
        destination: destination.clone(),
    }]);
    let crate::worker::Event::Done(outcome) = events.pop().unwrap() else {
        panic!("archive refusal");
    };
    assert!(outcome.failed && outcome.owned_message.is_some());
    app.apply_finished(outcome);
    let english = app.notice.text().to_owned();
    assert!(english.contains(".zip"));
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert_ne!(app.notice.text(), english);
        assert!(app.notice.text().contains(".zip") && app.notice.text().contains(".7z"));
    });
    app.appearance_changed();
    assert_eq!(app.notice.text(), english);
    assert!(!destination.exists());
    assert_eq!(
        std::fs::read(directory.join("Rename")).unwrap(),
        b"Cancel\nRename {name}\nSpeichern: \xc3\x84\n"
    );
}

#[test]
fn trash_restore_worker_refusal_keeps_owned_heading_and_raw_paths_after_completion() {
    use std::os::unix::ffi::OsStringExt;
    let storage = crate::trash::tests::Fixture::new("german-trash-restore");
    let opaque = std::ffi::OsString::from_vec(b"Restore {name} \xff.txt".to_vec());
    let source = storage.root.join(&opaque);
    seeddesk_atomic_file::write(&source, b"recover this original").unwrap();
    let item = storage.put(&source).unwrap();
    let metadata = storage.metadata(&item);
    seeddesk_atomic_file::write(&source, b"do not replace this collision").unwrap();
    let (_directory, mut app) = fixture();
    let mut history = crate::recovery::History::default();
    let outcome = crate::worker::perform_with_history(
        Request::Restore {
            items: vec![item.clone()],
            into: None,
        },
        &mut history,
        &mut |_| {},
    );
    assert!(outcome.failed && outcome.owned_message.is_some());
    assert!(outcome
        .external_detail
        .as_ref()
        .unwrap()
        .contains(&source.display().to_string()));
    app.wait_owned(ui::owned("Restoring…", &[]));
    app.apply_finished(outcome);
    let english = app.notice.text().to_owned();
    let identity = app.dialog.as_ref().unwrap().identity();
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert_ne!(app.notice.text(), english);
        assert!(app.notice.text().contains(&source.display().to_string()));
        assert!(app
            .dialog
            .as_ref()
            .unwrap()
            .message
            .contains(&source.display().to_string()));
        assert_eq!(app.dialog.as_ref().unwrap().identity(), identity);
    });
    app.appearance_changed();
    assert_eq!(app.notice.text(), english);
    assert_eq!(storage.metadata(&item), metadata);
    assert_eq!(
        std::fs::read(&item.entry.path).unwrap(),
        b"recover this original"
    );
    assert_eq!(
        std::fs::read(&source).unwrap(),
        b"do not replace this collision"
    );
    assert_eq!(source.file_name().unwrap(), opaque);
}

#[test]
fn trash_listing_refusals_refresh_individually_with_large_opaque_details() {
    let storage = crate::trash::tests::Fixture::new("german-trash-listing");
    let source = storage.root.join("Trash {name} Grüße.txt");
    seeddesk_atomic_file::write(&source, b"retained payload").unwrap();
    let item = storage.put(&source).unwrap();
    let metadata = storage.metadata(&item);
    let restricted = crate::test_support::Permissions::set(&storage.root.join("Trash"), 0o777);
    let mut listing = storage.listing();
    assert_eq!(listing.failures.len(), 1);
    assert!(listing.failure_presentations[0].message.is_some());
    let opaque = format!("external Rename {{name}}\n{}", "ä".repeat(6000));
    listing.failures.push(opaque.clone());
    let (_directory, mut app) = fixture();
    app.go(Path::new(crate::trash::VIEW));
    app.apply_trash_listing(listing);
    let english = app.notice.text().to_owned();
    let descriptor = app.notice.descriptor().cloned();
    let tone = app.notice.tone();
    app.take_requests();
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert!(app
            .notice
            .text()
            .starts_with("Die Papierkorbliste ist unvollständig."));
        assert!(app.notice.text().contains("2 Papierkorborte"));
        assert!(app
            .notice
            .text()
            .contains("für andere Benutzer nicht beschreibbar"));
        assert!(app.notice.text().ends_with(&opaque));
        assert_eq!(app.notice.descriptor(), descriptor.as_ref());
        assert_eq!(app.notice.tone(), tone);
        assert!(app.take_requests().is_empty());
    });
    app.appearance_changed();
    assert_eq!(app.notice.text(), english);
    // Refreshing a raw replacement must not restore the old listing report.
    app.notice.say(Words::trouble(opaque.clone()));
    regional::with_preferences(&german(), || app.appearance_changed());
    assert_eq!(app.notice.text(), opaque);
    drop(restricted);
    assert_eq!(
        std::fs::read(&item.entry.path).unwrap(),
        b"retained payload"
    );
    assert_eq!(storage.metadata(&item), metadata);
}

#[test]
fn trash_recovery_dialog_rewords_metadata_errors_without_rewriting_names_or_bytes() {
    let storage = crate::trash::tests::Fixture::new("german-trash-metadata");
    let source = storage.root.join("Restore {name} Grüße.txt");
    seeddesk_atomic_file::write(&source, b"preserved recovery payload").unwrap();
    let item = storage.put(&source).unwrap();
    let opaque = b"[Other Info]\r\nPath=Restore%20%7Bname%7D%FF\r\nDeletionDate=opaque ISO\r\n";
    storage.write_metadata(&item, opaque);
    let listing = storage.listing();
    assert_eq!(listing.items.len(), 1);
    assert!(listing.items[0].problem_source().unwrap().message.is_some());
    let (_directory, mut app) = fixture();
    app.go(Path::new(crate::trash::VIEW));
    app.apply_trash_listing(listing);
    app.select(0);
    let name = app.row(0).unwrap().name.clone();
    let path = app.row(0).unwrap().path.clone();
    app.open_selection();
    let english = app.dialog.as_ref().unwrap().message.clone();
    let identity = app.dialog.as_ref().unwrap().identity();
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        let dialog = app.dialog.as_ref().unwrap();
        assert_ne!(dialog.message, english);
        assert!(dialog.message.contains("keinen gültigen Kopf"));
        assert!(dialog.message.contains("wiederherzustellen"));
        assert_eq!(dialog.title, name);
        assert_eq!(dialog.identity(), identity);
        assert_eq!(app.row(0).unwrap().path, path);
        assert_eq!(app.row(0).unwrap().name, name);
    });
    app.appearance_changed();
    assert_eq!(app.dialog.as_ref().unwrap().message, english);
    assert_eq!(storage.metadata(&item), opaque);
    assert_eq!(
        std::fs::read(&item.entry.path).unwrap(),
        b"preserved recovery payload"
    );
}

#[test]
fn checked_message_origins_keep_bounded_instructions_and_explicit_large_details_live() {
    let name = "ä".repeat(2048);
    let oversized = format!("{name}🦀");
    let normal = ui::format_presented("Unlock {name}", &[("name", &name)], "Unlock", name.clone());
    let large = ui::format_presented(
        "Unlock {name}",
        &[("name", &oversized)],
        "Unlock",
        oversized.clone(),
    );
    assert_eq!(normal.text, format!("Unlock {name}"));
    assert!(
        normal.detail.is_none(),
        "a valid long label keeps its complete template"
    );
    assert_eq!(large.detail.as_deref(), Some(oversized.as_str()));
    let (_directory, mut app) = fixture();
    app.dialog = Some(Dialog::new(DialogKind::Notice, normal, large));
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(dialog.title, format!("{name} entsperren"));
        assert_eq!(dialog.message, format!("Entsperren\n{oversized}"));
    });
    app.appearance_changed();
    assert_eq!(app.dialog.as_ref().unwrap().title, format!("Unlock {name}"));
    assert_eq!(
        app.dialog.as_ref().unwrap().message,
        format!("Unlock\n{oversized}")
    );
}

#[test]
fn checked_message_origins_reject_programmer_errors_without_opaque_diagnostics() {
    for language in [Language::English, Language::German] {
        let preferences = Preferences {
            language,
            ..Preferences::default()
        };
        regional::with_preferences(&preferences, || {
            for raw in ["provider credential {name}".to_owned(), "ä".repeat(4097)] {
                for (key, name) in [
                    ("missing.explorer.key", "name"),
                    ("Unlock {name}", "wrong"),
                    ("items", "count"),
                ] {
                    let error = std::panic::catch_unwind(|| {
                        ui::format_presented(key, &[(name, &raw)], "Unlock", raw.clone())
                    })
                    .unwrap_err();
                    let diagnostic = error.downcast_ref::<String>().unwrap();
                    assert_eq!(
                        diagnostic,
                        &format!("invalid Explorer message file-explorer:{key}")
                    );
                    assert!(!diagnostic.contains(&raw));
                }
            }
        });
    }
}

#[test]
fn a_real_trash_warning_batch_uses_flat_parts_and_rewords_every_report() {
    let storage = crate::trash::tests::Fixture::new("german-trash-warning-batch");
    let names = (0..24)
        .map(|index| format!("Restore {{name}} {index} {}.txt", "ä".repeat(70)))
        .collect::<Vec<_>>();
    let mut items = Vec::new();
    let mut metadata = Vec::new();
    for name in &names {
        let source = storage.root.join(name);
        seeddesk_atomic_file::write(&source, b"purge only this fixture payload").unwrap();
        let item = storage.put(&source).unwrap();
        metadata.push(storage.metadata(&item));
        items.push(item);
    }
    let restricted = crate::test_support::Permissions::set(&storage.root.join("Trash/info"), 0o500);
    let mut history = crate::recovery::History::default();
    let outcome = crate::worker::perform_with_history(
        Request::PurgeTrash {
            items: items.clone(),
        },
        &mut history,
        &mut |_| {},
    );
    assert!(
        outcome.failed,
        "completed deletions still report metadata cleanup failures"
    );
    assert!(outcome.message_parts.len() >= 25);
    let english = outcome.display_message();
    assert!(english.len() > 4096);
    for name in &names {
        assert!(english.contains(name));
    }
    let (_directory, mut app) = fixture();
    app.wait_measured_owned(ui::owned("Permanently deleting…", &[]));
    app.apply_finished(outcome);
    let identity = app.dialog.as_ref().unwrap().identity();
    let sources = app.notice.parts_source().unwrap().to_vec();
    regional::with_preferences(&german(), || {
        app.appearance_changed();
        assert_ne!(app.notice.text(), english);
        assert!(app.notice.text().contains("Papierkorbmetadaten"));
        for name in &names {
            assert!(app.notice.text().contains(name));
        }
        assert_eq!(app.dialog.as_ref().unwrap().message, app.notice.text());
        assert_eq!(app.dialog.as_ref().unwrap().identity(), identity);
        assert_eq!(app.notice.parts_source().unwrap(), sources);
    });
    app.appearance_changed();
    assert_eq!(app.notice.text(), english);
    assert_eq!(app.dialog.as_ref().unwrap().message, english);
    drop(restricted);
    for (item, bytes) in items.iter().zip(&metadata) {
        assert!(!item.entry.path.exists());
        assert_eq!(&storage.metadata(item), bytes);
        assert!(!item.original.as_ref().unwrap().exists());
    }
}

#[test]
fn trash_relisting_in_german_keeps_item_identity_and_existing_rows_available() {
    let storage = crate::trash::tests::Fixture::new("german-trash-relisting");
    let source = storage.root.join("Original {name} Größe.txt");
    seeddesk_atomic_file::write(&source, b"relist without modifying this payload").unwrap();
    let item = storage.put(&source).unwrap();
    let metadata = b"[Other Info]\nPath=opaque%FF\nDeletionDate=unchanged\n";
    storage.write_metadata(&item, metadata);
    let english = storage.listing();
    let before = english.items.clone();
    let canonical = before[0].problem.clone();
    let (_directory, mut app) = fixture();
    app.go(Path::new(crate::trash::VIEW));
    app.apply_trash_listing(english);
    app.select(0);
    app.context_menu = Some(ContextMenu {
        about: MenuAbout::Entry(0),
        at: (100, 100),
        selected: None,
    });
    app.capture_trash_menu();
    regional::with_preferences(&german(), || {
        let listing = storage.listing();
        assert_eq!(listing.items, before);
        assert_eq!(listing.items[0].problem, canonical);
        assert!(listing.items[0]
            .problem_source()
            .unwrap()
            .display()
            .contains("keinen gültigen Kopf"));
        app.apply_trash_listing(listing);
        app.appearance_changed();
        assert!(app.file_row_available(0));
        assert!(app.trash_menu_available());
        assert_eq!(app.trash_items, before);
    });
    assert_eq!(storage.metadata(&item), metadata);
    assert_eq!(
        std::fs::read(&item.entry.path).unwrap(),
        b"relist without modifying this payload"
    );
}

fn bare_point(entries: &[DesktopEntry]) -> Point {
    let area = work_area(shell(output()));
    let point = pt(
        f64::from(area.right() - DESKTOP_MARGIN - 1),
        f64::from(area.y + DESKTOP_MARGIN),
    );
    assert!(
        desktop_grid(shell(output()), entries, entries.len())
            .iter()
            .all(|tile| !tile.rectangle.contains(point)),
        "the bare point must not land on a tile"
    );
    point
}

fn open_desktop_menu_by_pressing(state: DesktopState, at: Point) -> DesktopState {
    let (state, action) = press_button_at(state, at.x, at.y, CONTEXT_MENU_BUTTON);
    assert_eq!(action, DesktopAction::None);
    assert!(
        open_desktop_menu(&state).is_some(),
        "the secondary button on the desktop opens the desktop's own menu"
    );
    state
}

fn desktop_menu_labels(state: &DesktopState) -> Vec<String> {
    let (_, layout) = open_desktop_menu(state).expect("the menu must be open");
    layout
        .rows
        .iter()
        .map(|row| row.label.clone())
        .collect::<Vec<_>>()
}

fn pick_desktop_menu(state: DesktopState, label: &str) -> (DesktopState, DesktopAction) {
    let (_, layout) = open_desktop_menu(&state).expect("the menu must be open");
    let row = layout
        .rows
        .iter()
        .find(|row| row.label == label)
        .unwrap_or_else(|| panic!("the menu must offer {label:?}"));
    let at = center_of(row.rectangle);
    mutation_press_at(state, at.x, at.y)
}

fn type_name(state: DesktopState, text: &str) -> DesktopState {
    text.chars().fold(state, |state, character| {
        let (state, action, consumed) = type_character(state, character);
        assert_eq!(action, DesktopAction::None);
        assert!(consumed, "a character typed into a field is the field's");
        state
    })
}

fn set_rename_text(text: &str) {
    update_desktop_rename(|editor| {
        editor.clear();
        editor.insert_str(text);
    });
}

fn renamed_text() -> String {
    desktop_rename()
        .expect("a name must be standing open")
        .editor
        .text()
        .to_owned()
}

#[test]
fn the_secondary_button_on_the_desktop_opens_the_menu_about_the_desktop() {
    let _home = desktop_session(&[(b"album", true)]);
    let (entries, _) = desktop_listing();
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), bare_point(&entries));
    assert_eq!(
        desktop_menu_labels(&state),
        vec![
            "New Folder",
            "New File",
            "Open Terminal Here",
            "Open Desktop Folder",
            "Change background",
            "Displays & Power",
        ]
    );
    let (_, layout) = open_desktop_menu(&state).expect("the menu must be open");
    assert_eq!(
        layout.separators.len(),
        2,
        "the three groups are divided by two hairlines"
    );
}

#[test]
fn the_secondary_button_on_a_tile_opens_the_menu_about_that_entry() {
    let _home = desktop_session(&[(b"album", true), (b"notes.txt", false)]);
    let (entries, _) = desktop_listing();
    for (index, expected) in [
        (
            0,
            vec![
                "Open",
                "Open Terminal Here",
                "Rename",
                "Copy Location",
                "Move to Trash",
            ],
        ),
        (1, vec!["Open", "Rename", "Copy Location", "Move to Trash"]),
    ] {
        let at = tile_center(&entries, index);
        let state = open_desktop_menu_by_pressing(bare_desktop_state(), at);
        assert_eq!(desktop_menu_labels(&state), expected);
    }
}

#[test]
fn the_overflow_tile_opens_the_menu_about_the_desktop() {
    let names = (0..200)
        .map(|index| format!("entry-{index:03}"))
        .collect::<Vec<_>>();
    let _home = desktop_session(
        &names
            .iter()
            .map(|name| (name.as_bytes(), false))
            .collect::<Vec<_>>(),
    );
    let (entries, total) = desktop_listing();
    let tiles = desktop_grid(shell(output()), &entries, total);
    let overflow = tiles.last().expect("a full grid still has tiles");
    assert_eq!(overflow.entry, None);
    let at = center_of(overflow.rectangle);
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), at);
    assert!(desktop_menu_labels(&state).contains(&"New Folder".to_owned()));
}

#[test]
fn making_something_new_names_it_and_opens_that_name_for_typing() {
    for (row, name, suffix, directory) in [
        ("New Folder", "New Folder", "", true),
        ("New File", "New File.txt", ".txt", false),
    ] {
        let home = desktop_session(&[]);
        let (entries, _) = desktop_listing();
        let state = open_desktop_menu_by_pressing(bare_desktop_state(), bare_point(&entries));
        let (state, action) = pick_desktop_menu(state, row);
        assert_eq!(action, DesktopAction::None);
        assert_eq!(
            desktop_menu_state(&state),
            None,
            "picking a row closes the menu"
        );
        let made = home.path().join(DESKTOP_DIRECTORY_NAME).join(name);
        assert_eq!(
            made.is_dir(),
            directory,
            "{row} made the wrong kind of thing"
        );
        assert!(made.exists());
        assert_eq!(renamed_text(), name);
        let renaming = desktop_rename().expect("the new name stands open");
        assert_eq!(
            renaming.editor.selected_text(),
            Some(&name[..name.len() - suffix.len()]),
            "everything but the suffix is selected"
        );
        assert!(
            desktop_rename_field(&state).is_some(),
            "the field stands on the tile the new entry is drawn on"
        );
        mutation_end_rename(RenameEnd::Cancelled);
    }
}

#[test]
fn a_second_new_folder_is_counted_rather_than_taking_the_first_ones_name() {
    let home = desktop_session(&[]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    seeddesk_atomic_file::write(desktop.join("New Folder 2"), b"do not lose me").unwrap();
    for expected in ["New Folder", "New Folder 3"] {
        assert_eq!(
            make_desktop_entry(&bare_desktop_state(), NewEntry::Folder),
            DesktopAction::None
        );
        complete_desktop_mutations(&mut bare_desktop_state());
        assert!(desktop.join(expected).is_dir(), "{expected} was not made");
        mutation_end_rename(RenameEnd::Cancelled);
    }
    assert_eq!(
        fs::read(desktop.join("New Folder 2")).unwrap(),
        b"do not lose me",
        "a name something already holds is never taken"
    );
}

#[test]
fn typing_a_name_and_pressing_return_renames_the_entry() {
    let home = desktop_session(&[(b"notes.txt", false)]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
    let state = bare_desktop_state();
    let state = type_name(state, "minutes");
    assert_eq!(renamed_text(), "minutes.txt", "typing replaced the stem");
    let (state, action, consumed) = mutation_press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed, "Return is the field's while it stands");
    assert_eq!(desktop_rename(), None, "the field is finished with");
    assert!(desktop.join("minutes.txt").is_file());
    assert!(!desktop.join("notes.txt").exists());
    assert!(
        desktop_rename_field(&state).is_none(),
        "nothing is left standing on the grid"
    );
}

#[test]
fn escape_leaves_the_entry_with_the_name_it_had() {
    let home = desktop_session(&[(b"notes.txt", false)]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
    let state = type_name(bare_desktop_state(), "minutes");
    let (_, action, consumed) = mutation_press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert_eq!(desktop_rename(), None);
    assert!(desktop.join("notes.txt").is_file());
    assert!(!desktop.join("minutes.txt").exists());
}

/// Refusing a colliding name leaves the rename field open on Return so the typed text can be
/// repaired rather than lost.
#[test]
fn a_name_another_entry_already_holds_is_refused_and_destroys_nothing() {
    let home = desktop_session(&[(b"notes.txt", false), (b"minutes.txt", false)]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    seeddesk_atomic_file::write(desktop.join("minutes.txt"), b"do not lose me").unwrap();
    begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
    let state = type_name(bare_desktop_state(), "minutes");
    let (_, _, consumed) = mutation_press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert!(
        desktop_rename().is_some(),
        "a name that could not be taken leaves the field standing"
    );
    assert!(desktop.join("notes.txt").is_file());
    assert_eq!(
        fs::read(desktop.join("minutes.txt")).unwrap(),
        b"do not lose me"
    );
}

#[test]
fn a_name_that_is_not_a_name_is_never_taken() {
    let home = desktop_session(&[(b"notes.txt", false)]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
    let state = bare_desktop_state();
    update_desktop_rename(Editor::clear);
    let state = type_name(state, "up/over");
    assert_eq!(
        renamed_text(),
        "upover",
        "a slash is never typed into a name"
    );
    for refused in ["", "   ", ".", ".."] {
        set_rename_text(refused);
        end_desktop_rename(RenameEnd::Confirmed);
        complete_desktop_mutations(&mut bare_desktop_state());
        assert!(
            desktop_rename().unwrap().error.is_some(),
            "{refused:?} is not a name an entry can have"
        );
    }
    assert!(desktop.join("notes.txt").is_file());
    let _ = state;
}

/// Renaming is offered only where it can be honest: a name no encoding
/// explains is drawn with replacement characters, and committing what was
/// drawn would write them onto the file.
#[test]
fn an_entry_whose_name_is_not_text_is_never_offered_a_rename() {
    let _home = desktop_session(&[(b"caf\xe9.txt", false)]);
    let (entries, _) = desktop_listing();
    let at = tile_center(&entries, 0);
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), at);
    let labels = desktop_menu_labels(&state);
    assert!(!labels.contains(&"Rename".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Move to Trash".to_owned()));
    begin_desktop_rename(&bare_desktop_state(), Some(b"caf\xe9.txt"));
    assert_eq!(
        desktop_rename(),
        None,
        "no other way in may open one either"
    );
}

#[test]
fn moving_an_entry_to_the_trash_leaves_it_where_it_can_be_put_back() {
    let home = desktop_session(&[(b"notes.txt", false)]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    let (entries, _) = desktop_listing();
    let at = tile_center(&entries, 0);
    let mut state = bare_desktop_state();
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(WallClockTime {
            year: 2026,
            month: 5,
            day: 18,
            hour: 9,
            minute: 7,
            second: 3,
        });
    });
    let state = open_desktop_menu_by_pressing(state, at);
    let (_, action) = pick_desktop_menu(state, "Move to Trash");
    assert_eq!(action, DesktopAction::None);
    assert!(!desktop.join("notes.txt").exists(), "the entry has gone");
    let trash = home.path().join(TRASH_DIRECTORY);
    assert_eq!(
        fs::read(trash.join(TRASH_FILES_DIRECTORY).join("notes.txt")).unwrap(),
        b"contents",
        "the file itself is in the trash, whole"
    );
    assert_eq!(
        fs::read_to_string(trash.join(TRASH_INFO_DIRECTORY).join("notes.txt.trashinfo")).unwrap(),
        format!(
            "[Trash Info]\nPath={}\nDeletionDate=2026-05-18T09:07:03\n",
            percent_escaped(desktop.join("notes.txt").as_os_str().as_bytes())
        )
    );
    let (entries, _) = desktop_listing();
    assert!(
        entries.is_empty(),
        "the grid is read again the moment the desktop changes it"
    );
}

#[test]
fn the_trash_never_writes_over_what_it_already_holds() {
    let home = desktop_session(&[(b"notes.txt", false)]);
    let trash = home.path().join(TRASH_DIRECTORY);
    fs::create_dir_all(trash.join(TRASH_FILES_DIRECTORY)).unwrap();
    fs::create_dir_all(trash.join(TRASH_INFO_DIRECTORY)).unwrap();
    seeddesk_atomic_file::write(
        trash.join(TRASH_FILES_DIRECTORY).join("notes.txt"),
        b"an older one",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        trash.join(TRASH_INFO_DIRECTORY).join("notes.txt.trashinfo"),
        b"[Trash Info]\n",
    )
    .unwrap();
    let mut state = bare_desktop_state();
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(WallClockTime {
            year: 2026,
            month: 5,
            day: 18,
            hour: 9,
            minute: 7,
            second: 3,
        });
    });
    assert!(trash_desktop_entry(&state, b"notes.txt"));
    complete_desktop_mutations(&mut state);
    assert_eq!(
        fs::read(trash.join(TRASH_FILES_DIRECTORY).join("notes.txt")).unwrap(),
        b"an older one"
    );
    assert_eq!(
        fs::read(trash.join(TRASH_FILES_DIRECTORY).join("notes 2.txt")).unwrap(),
        b"contents"
    );
    assert!(trash
        .join(TRASH_INFO_DIRECTORY)
        .join("notes 2.txt.trashinfo")
        .is_file());
}

/// A session the broker has not reported a clock for yet cannot write the
/// note the trash is made of, so nothing is moved: an entry stays on the
/// desktop rather than going somewhere nothing can restore it from.
#[test]
fn nothing_is_trashed_before_the_session_has_a_clock() {
    let home = desktop_session(&[(b"notes.txt", false)]);
    let state = bare_desktop_state();
    assert_eq!(owned_generation_state(&state).clock, None);
    assert!(!trash_desktop_entry(&state, b"notes.txt"));
    assert!(home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("notes.txt")
        .is_file());
}

#[test]
fn a_refused_desktop_trash_action_explains_recovery_without_deleting() {
    let home = desktop_session(&[(b"notes.txt", false)]);
    let (entries, _) = desktop_listing();
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), tile_center(&entries, 0));
    let (state, action) = pick_desktop_menu(state, "Move to Trash");
    assert_eq!(action, DesktopAction::None);
    assert!(home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("notes.txt")
        .exists());
    let generation = owned_generation_state(&state);
    let notice = &generation
        .notifications
        .items
        .last()
        .expect("a visible failure")
        .notification;
    assert!(notice.is_valid());
    assert!(notice.summary.contains("Could not move"));
    assert!(notice.body.contains("stayed in place"));
    assert!(notice.body.contains("separate choice"));
}

/// Saying where an entry is offers both forms something pasting it can
/// want: the URI a file manager reads, and the plain path a shell takes.
#[test]
fn copying_an_entrys_location_offers_a_uri_and_a_path() {
    let home = desktop_session(&[(b"notes one.txt", false)]);
    let (entries, _) = desktop_listing();
    let at = tile_center(&entries, 0);
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), at);
    let (_, action) = pick_desktop_menu(state, "Copy Location");
    let path = home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("notes one.txt")
        .into_os_string()
        .into_string()
        .unwrap();
    let (contents, _) = expect_set_clipboard(&action);
    assert_eq!(contents.len(), 2);
    assert_eq!(contents[0].mime_types, vec![URI_LIST_MIME_TYPE.to_owned()]);
    assert_eq!(
        contents[0].source,
        ClipboardSource::Text {
            text: format!(
                "file://{}%20one.txt\r\n",
                percent_escaped(
                    home.path()
                        .join(DESKTOP_DIRECTORY_NAME)
                        .join("notes")
                        .as_os_str()
                        .as_bytes()
                )
            ),
        },
        "a space in a name is escaped rather than ending the reference"
    );
    assert_eq!(
        contents[1].source,
        ClipboardSource::Text { text: path },
        "the plain path is what a terminal was meant to receive"
    );
    assert!(validate_clipboard_contents(contents).is_ok());
}

/// Opens SeedTerm in the folder via a launch parameter rather than a synthesized command line;
/// intentionally ignores `xdg-terminals.list`.
#[test]
fn a_terminal_opened_on_a_folder_starts_in_it() {
    let mut seedterm = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    seedterm.open_path = true;
    seedterm.command_argv = true;
    seedterm.xwayland = true;
    let mut chosen = catalog_app("other-terminal", 800, 500);
    chosen.open_path = true;
    chosen.command_argv = true;
    let catalog = hold_catalog(vec![seedterm, chosen]);
    let _preference = state_terminal_preference(&["seeddesk-other-terminal.desktop"]);
    let home = desktop_session(&[(b"album", true)]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    let (entries, _) = desktop_listing();
    for (at, path) in [
        (tile_center(&entries, 0), desktop.join("album")),
        (bare_point(&entries), desktop.clone()),
    ] {
        let mut state = bare_desktop_state();
        state.repository_catalog_id.clone_from(&catalog.identity);
        let state = open_desktop_menu_by_pressing(state, at);
        let (_, action) = pick_desktop_menu(state, "Open Terminal Here");
        assert_eq!(
            action,
            expected_launch(
                SEEDTERM_APPLICATION_ID,
                centered_in_work_area(shell(output()), 940, 620),
            )
            .without_image()
            .with_launch_context(launch_context(0, 1))
            .with_parameters(BTreeMap::from([(
                REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
                path.into_os_string().into_vec(),
            )]))
        );
    }
}

#[test]
fn opening_the_desktop_folder_hands_the_manager_the_directory_the_grid_draws() {
    let catalog = desktop_file_explorer_catalog();
    let home = desktop_session(&[]);
    let (entries, _) = desktop_listing();
    let mut state = bare_desktop_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let state = open_desktop_menu_by_pressing(state, bare_point(&entries));
    let (_, action) = pick_desktop_menu(state, "Open Desktop Folder");
    assert_eq!(
        action,
        expected_launch(
            FILE_EXPLORER_APPLICATION_ID,
            centered_in_work_area(shell(output()), 1000, 640),
        )
        .with_launch_context(launch_context(0, 1))
        .with_parameters(BTreeMap::from([(
            REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
            home.path()
                .join(DESKTOP_DIRECTORY_NAME)
                .into_os_string()
                .into_vec(),
        )]))
    );
}

#[test]
fn opening_an_entry_off_the_menu_opens_it_the_way_the_grid_does() {
    let catalog = desktop_file_explorer_catalog();
    let home = desktop_session(&[(b"album", true), (b"notes.txt", false)]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    let (entries, _) = desktop_listing();
    for (index, application_id, name, height, size) in [
        (
            0,
            FILE_EXPLORER_APPLICATION_ID,
            "album",
            640,
            LaunchSize::Desktop,
        ),
        (
            1,
            FILE_OPENER_APPLICATION_ID,
            "notes.txt",
            OPENED_WINDOW_HEIGHT,
            LaunchSize::Program,
        ),
    ] {
        let at = tile_center(&entries, index);
        let mut state = bare_desktop_state();
        state.repository_catalog_id.clone_from(&catalog.identity);
        let state = open_desktop_menu_by_pressing(state, at);
        let (_, action) = pick_desktop_menu(state, "Open");
        let expected = expected_launch(
            application_id,
            centered_in_work_area(shell(output()), OPENED_WINDOW_WIDTH, height),
        )
        .with_image_declaration(
            (application_id == FILE_EXPLORER_APPLICATION_ID)
                .then(|| expected_registered_launch_image(application_id)),
        )
        .with_launch_context(launch_context(0, 1))
        .with_size(size)
        .with_parameters(BTreeMap::from([(
            OPEN_PATH_PARAMETER.to_owned(),
            desktop.join(name).into_os_string().into_vec(),
        )]))
        .with_activation_target(if application_id == FILE_OPENER_APPLICATION_ID {
            LaunchActivationTarget::SystemSelectedApplication
        } else {
            LaunchActivationTarget::RegisteredApplication
        });
        assert_eq!(action, expected);
    }
}

#[test]
fn the_display_settings_row_opens_the_panel() {
    let _home = desktop_session(&[]);
    let (entries, _) = desktop_listing();
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), bare_point(&entries));
    let (state, action) = pick_desktop_menu(state, "Displays & Power");
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        settings_state(&state).map(|settings| settings.output),
        Some(0)
    );
}

/// A press outside the panel puts the menu away and then means whatever it
/// would have meant, exactly as a press outside every other panel does.
#[test]
fn a_press_outside_the_menu_puts_it_away() {
    let _home = desktop_session(&[(b"album", true)]);
    let (entries, _) = desktop_listing();
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), bare_point(&entries));
    let (_, layout) = open_desktop_menu(&state).expect("the menu must be open");
    let outside = pt(
        f64::from(layout.panel.x) - 10.0,
        f64::from(layout.panel.bottom()) + 10.0,
    );
    assert!(!layout.panel.contains(outside));
    let (state, action) = mutation_press_at(state, outside.x, outside.y);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(desktop_menu_state(&state), None);
}

#[test]
fn pressing_the_secondary_button_again_moves_the_menu() {
    let _home = desktop_session(&[(b"album", true)]);
    let (entries, _) = desktop_listing();
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), bare_point(&entries));
    assert_eq!(desktop_menu_state(&state).and_then(|menu| menu.entry), None);
    let state = open_desktop_menu_by_pressing(state, tile_center(&entries, 0));
    assert_eq!(
        desktop_menu_state(&state).and_then(|menu| menu.entry),
        Some(b"album".to_vec())
    );
}

#[test]
fn the_arrows_walk_the_menu_and_return_picks_the_row_they_stopped_on() {
    let home = desktop_session(&[]);
    let (entries, _) = desktop_listing();
    let mut state = open_desktop_menu_by_pressing(bare_desktop_state(), bare_point(&entries));
    // The pointer opened the menu on the bare desktop, so it is standing
    // outside the panel and the arrows are the only thing lighting a row.
    let (_, layout) = open_desktop_menu(&state).expect("the menu must be open");
    assert_eq!(desktop_menu_lit(&state, &layout), None);
    let (walked, action, consumed) = mutation_press_key(state, MOD_NONE, UP_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed, "an arrow walking a menu is the menu's");
    assert_eq!(
        desktop_menu_lit(&walked, &layout),
        Some(layout.rows.len() - 1),
        "walking up from nothing starts at the end"
    );
    state = walked;
    for _ in 0..layout.rows.len() {
        let (walked, _, _) = mutation_press_key(state, MOD_NONE, DOWN_EVDEV_CODE);
        state = walked;
    }
    assert_eq!(
        desktop_menu_lit(&state, &layout),
        Some(layout.rows.len() - 1),
        "a short list is walked round rather than off its end"
    );
    let folder = desktop_menu_labels(&state)
        .iter()
        .position(|label| label == "New Folder")
        .expect("the desktop menu offers folder creation");
    for _ in folder + 1..layout.rows.len() {
        let (walked, _, _) = mutation_press_key(state, MOD_NONE, UP_EVDEV_CODE);
        state = walked;
    }
    assert_eq!(
        desktop_menu_labels(&state)[desktop_menu_lit(&state, &layout).unwrap()],
        "New Folder"
    );
    let (state, action, consumed) = mutation_press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert_eq!(desktop_menu_state(&state), None);
    assert!(home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("New Folder")
        .is_dir());
}

#[test]
fn escape_closes_the_menu_and_any_other_key_closes_it_and_travels_on() {
    let _home = desktop_session(&[]);
    let (entries, _) = desktop_listing();
    let at = bare_point(&entries);
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), at);
    let (closed, action, consumed) = mutation_press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed, "Escape is answered by the panel it puts away");
    assert_eq!(desktop_menu_state(&closed), None);

    let state = open_desktop_menu_by_pressing(bare_desktop_state(), at);
    let (state, action, consumed) = mutation_press_key(state, MOD_NONE, DIGIT_ONE_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(
        !consumed,
        "a key the menu has no meaning for still reaches whatever wanted it"
    );
    assert_eq!(desktop_menu_state(&state), None);
}

/// A menu about an entry that has gone stands no longer, and a menu on a
/// display that has gone with it stands no longer either.
#[test]
fn a_menu_about_something_that_has_gone_stands_no_longer() {
    let home = desktop_session(&[(b"album", true)]);
    let (entries, _) = desktop_listing();
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), tile_center(&entries, 0));
    fs::remove_dir(home.path().join(DESKTOP_DIRECTORY_NAME).join("album")).unwrap();
    reread_desktop_directory();
    complete_desktop_read();
    assert!(
        open_desktop_menu(&state).is_none(),
        "a menu about an entry that has gone is about nothing"
    );
    let mut nowhere = state;
    nowhere.outputs.clear();
    nowhere.displays.clear();
    assert!(open_desktop_menu(&nowhere).is_none());
}

#[test]
fn the_menu_never_stands_outside_the_work_area() {
    let _home = desktop_session(&[]);
    let area = work_area(shell(output()));
    for at in [
        Point { x: 0.0, y: 0.0 },
        pt(f64::from(area.right() - 1), f64::from(area.bottom() - 1)),
        pt(f64::from(area.right() - 1), 0.0),
        pt(0.0, f64::from(area.bottom() - 1)),
    ] {
        let items = desktop_menu_items(None);
        let layout = desktop_menu_layout(shell(output()), at, &items).expect("the menu must fit");
        assert!(
            rectangle_fits(layout.panel, area),
            "a menu opened at {at:?} stands at {:?}, outside {area:?}",
            layout.panel
        );
        for row in &layout.rows {
            assert!(rectangle_fits(row.rectangle, layout.panel));
        }
    }
}

#[test]
fn the_menu_and_the_open_name_compose_a_desktop_the_broker_accepts() {
    let _home = desktop_session(&[(b"album", true)]);
    let (entries, _) = desktop_listing();
    let before = open_desktop_menu_by_pressing(bare_desktop_state(), tile_center(&entries, 0));
    let mut after = migrate_state(before.clone());
    refresh_scene(&mut after);
    validate_migration(&before, &after).expect("an open desktop menu composes a valid desktop");
    let (_, layout) = open_desktop_menu(&after).expect("the menu must be open");
    assert!(
        after.scene.iter().any(|element| element.pointer_opaque
            && element.rectangle == SceneRect::from_logical(layout.panel)),
        "the panel answers presses, so it takes the pointer from what is under it"
    );

    begin_desktop_rename(&bare_desktop_state(), Some(b"album"));
    let before = bare_desktop_state();
    let mut after = migrate_state(before.clone());
    refresh_scene(&mut after);
    validate_migration(&before, &after).expect("an open name composes a valid desktop");
    let field = desktop_rename_field(&after).expect("the field stands on the tile");
    assert!(
        after.scene.iter().any(|element| element.pointer_opaque
            && element.rectangle == SceneRect::from_logical(field.rectangle)),
        "the field answers presses, so it takes the pointer too"
    );
    assert!(
        after
            .background
            .iter()
            .all(|element| !element.pointer_opaque),
        "nothing about the grid itself ever takes the pointer from a window"
    );
}

#[test]
fn a_press_inside_the_open_name_moves_the_caret_and_one_outside_finishes_it() {
    let home = desktop_session(&[(b"notes.txt", false)]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
    let state = bare_desktop_state();
    let field = desktop_rename_field(&state).expect("the field stands on the tile");
    let (state, action) = mutation_press_at(
        state,
        f64::from(field.text.x) + 0.5,
        f64::from(field.rectangle.y) + 1.0,
    );
    assert_eq!(action, DesktopAction::None);
    let renaming = desktop_rename().expect("a press inside the field keeps it standing");
    assert_eq!(renaming.editor.caret(), 0);
    assert_eq!(renaming.editor.selection(), None);
    let state = type_name(state, "my ");
    assert_eq!(renamed_text(), "my notes.txt");
    let outside = pt(
        f64::from(field.rectangle.right()) + 20.0,
        f64::from(field.rectangle.bottom()) + 20.0,
    );
    assert!(!field.rectangle.contains(outside));
    let (_, action) = mutation_press_at(state, outside.x, outside.y);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(desktop_rename(), None, "the field was left behind");
    assert!(desktop.join("my notes.txt").is_file());
}

#[test]
fn opening_the_start_menu_finishes_a_name_being_typed() {
    let home = desktop_session(&[(b"notes.txt", false)]);
    begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
    let state = type_name(bare_desktop_state(), "minutes");
    let mut state = open_menu(state);
    assert!(
        !desktop_rename().unwrap().active,
        "the menu has its own keyboard immediately"
    );
    complete_desktop_mutations(&mut state);
    assert_eq!(desktop_rename(), None);
    assert!(home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("minutes.txt")
        .is_file());
    let state = type_name(state, "q");
    assert_eq!(menu_session().query(), "q");
    let _ = state;
}

#[test]
fn the_hover_outline_gives_way_to_the_menu() {
    let _home = desktop_session(&[(b"album", true)]);
    let (entries, _) = desktop_listing();
    let mut state = bare_desktop_state();
    state.pointer = tile_center(&entries, 0);
    let outlines = |state: &DesktopState| {
        compose_scene(state, None, SceneDetail::FULL)
            .elements
            .iter()
            .filter(|element| element.rgba == desktop_hover_rgba())
            .count()
    };
    let mut hovered = migrate_state(state.clone());
    refresh_scene(&mut hovered);
    assert_eq!(outlines(&hovered), 4);
    let opened = open_desktop_menu_by_pressing(state, tile_center(&entries, 0));
    assert_eq!(outlines(&opened), 0);
}

#[test]
fn a_key_held_in_the_open_name_repeats_there() {
    let _home = desktop_session(&[(b"notes.txt", false)]);
    begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
    let state = bare_desktop_state();
    update_desktop_rename(|editor| editor.move_to_end(false));
    let (mut state, _, _) = mutation_press_key(state, MOD_NONE, BACKSPACE_EVDEV_CODE);
    assert_eq!(renamed_text(), "notes.tx");
    let held = held_key().expect("the field holds what is being held down");
    assert_eq!(held.place, RepeatPlace::Rename);
    for _ in 0..3 {
        let (woken, _) = pointer_event(
            state,
            DesktopEvent::Wake {
                elapsed_micros: repeat_delay_micros() + repeat_interval_micros() * 2,
            },
        );
        state = woken;
    }
    assert!(
        renamed_text().len() < "notes.tx".len(),
        "a held key goes on erasing: {}",
        renamed_text()
    );
    let _ = state;
}

#[test]
fn a_state_written_before_this_menu_existed_is_read_as_no_menu() {
    let written = serde_json::json!({
        "drag": null,
        "resize": null,
        "menu_output": null,
        "super_tap": false,
        "lock": null,
        "clock": null,
        "frame_rates": {},
        "settings": null,
        "calendar": null,
        "window_menu": null,
        "snip": null,
        "recording": null,
        "recording_notice": null,
        "next_capture": 0,
        "widget_picker": null,
        "switcher": null,
        "bar_order": [],
        "bar_drag": null,
        "restored": {},
        "float": null,
        "cursor_growth": 0,
    });
    let read: GenerationState =
        serde_json::from_value(written).expect("a state without this field is still a state");
    assert_eq!(read.desktop_menu, None);
    // All later optional panel fields must deserialize as `None`/closed across a generation handoff
    // from state written before they existed.
    assert_eq!(read.volume, None);
}

#[test]
fn change_background_opens_settings_background_on_the_monitor_whose_menu_was_pressed() {
    let _home = desktop_session(&[]);
    let catalog = hold_catalog(vec![catalog_app(SETTINGS_APPLICATION_ID, 900, 700)]);
    let mut state = bare_desktop_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let right = rect(800, 0, 1200, 900);
    state.outputs.push(right);
    state.displays = displays_for(&state.outputs);
    let state = open_desktop_menu_by_pressing(state, pt(1750.0, 120.0));
    let (state, action) = pick_desktop_menu(state, "Change background");
    let launch = expect_launch(&action);
    assert_eq!(launch.application_id, SETTINGS_APPLICATION_ID);
    assert!(right.contains(center_of(launch.rectangle)));
    let pending = &generation_state(&state).activation.pending;
    assert!(
        pending
            .iter()
            .any(|pending| pending.application_id == SETTINGS_APPLICATION_ID
                && pending.section == activation::SECTION_BACKGROUND),
        "Settings was not asked for its background tab: {pending:?}"
    );
}

#[test]
fn stationary_pointer_does_not_override_desktop_menu_arrows_or_return() {
    let home = desktop_session(&[]);
    let mut state = open_desktop_menu_by_pressing(bare_desktop_state(), bare_point(&[]));
    let (_, layout) = open_desktop_menu(&state).unwrap();
    let folder = layout
        .rows
        .iter()
        .position(|row| row.label == "New Folder")
        .unwrap();
    let hovered = (folder + layout.rows.len() - 2) % layout.rows.len();
    state.pointer = centre_of(layout.rows[hovered].rectangle);
    for _ in 0..2 {
        state = mutation_press_key(state, MOD_NONE, DOWN_EVDEV_CODE).0;
    }
    assert_eq!(desktop_menu_lit(&state, &layout), Some(folder));
    let position = state.pointer;
    state = pointer_event(state, DesktopEvent::PointerMotion { position }).0;
    assert_eq!(
        desktop_menu_lit(&state, &layout),
        Some(folder),
        "same-position motion preserves keyboard ownership"
    );
    let (after, _, consumed) = mutation_press_key(state.clone(), MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert!(desktop_menu_state(&after).is_none());
    assert!(home.path().join("Desktop/New Folder").is_dir());
    let moved = centre_of(layout.rows[(folder + 1) % layout.rows.len()].rectangle);
    let state = pointer_event(state, DesktopEvent::PointerMotion { position: moved }).0;
    assert_eq!(
        desktop_menu_lit(&state, &layout),
        Some((folder + 1) % layout.rows.len())
    );
}

#[test]
fn copying_a_byte_named_entry_offers_one_reversible_uri_in_both_forms() {
    let name = b"notes\xff%#.txt";
    let home = desktop_session(&[(name, false)]);
    let path = home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join(OsStr::from_bytes(name));
    let (entries, _) = desktop_listing();
    let state = open_desktop_menu_by_pressing(bare_desktop_state(), tile_center(&entries, 0));
    let (_, action) = pick_desktop_menu(state, "Copy Location");
    let (contents, _) = expect_set_clipboard(&action);
    let ClipboardSource::Text { text: uri } = &contents[1].source else {
        panic!("expected text");
    };
    assert!(uri.ends_with("notes%FF%25%23.txt"));
    assert_eq!(
        contents[0].source,
        ClipboardSource::Text {
            text: format!("{uri}\r\n")
        }
    );
    assert!(!uri.contains('\r'));
    assert!(!uri.contains('\n'));
    let mut decoded = Vec::new();
    let mut bytes = uri.strip_prefix("file://").unwrap().bytes();
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let hex = [bytes.next().unwrap(), bytes.next().unwrap()];
            u8::from_str_radix(std::str::from_utf8(&hex).unwrap(), 16).unwrap()
        } else {
            byte
        });
    }
    assert_eq!(decoded, path.as_os_str().as_bytes());
    validate_clipboard_contents(contents).unwrap();
}

/// A name holding a control character is copied as the percent-encoded URI
/// in both forms, never as raw text a terminal would act on.
#[test]
fn copying_an_entry_named_with_a_control_character_offers_only_its_uri() {
    for (name, encoded) in [
        (&b"two\nlines.txt"[..], "two%0Alines.txt"),
        (b"tab\there.txt", "tab%09here.txt"),
        (b"clear\x1b[2J.txt", "clear%1B%5B2J.txt"),
    ] {
        let _home = desktop_session(&[(name, false)]);
        let (entries, _) = desktop_listing();
        let state = open_desktop_menu_by_pressing(bare_desktop_state(), tile_center(&entries, 0));
        let (_, action) = pick_desktop_menu(state, "Copy Location");
        let (contents, _) = expect_set_clipboard(&action);
        let ClipboardSource::Text { text } = &contents[1].source else {
            panic!("expected text");
        };
        assert!(
            text.starts_with("file://") && text.ends_with(encoded),
            "{text}"
        );
        assert!(!text.chars().any(char::is_control), "{text:?}");
        assert_eq!(
            contents[0].source,
            ClipboardSource::Text {
                text: format!("{text}\r\n")
            }
        );
        validate_clipboard_contents(contents).unwrap();
    }
}

#[test]
fn desktop_rename_keeps_unchanged_and_deliberately_typed_whitespace() {
    for name in [
        " padded.txt ",
        " leading.txt",
        "trailing.txt ",
        "\u{2003}unicode.txt\u{2003}",
        "   ",
    ] {
        for end in [RenameEnd::Confirmed, RenameEnd::LeftBehind] {
            let home = desktop_session(&[(name.as_bytes(), false)]);
            let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
            seeddesk_atomic_file::write(desktop.join(name), b"sentinel").unwrap();
            begin_desktop_rename(&bare_desktop_state(), Some(name.as_bytes()));
            mutation_end_rename(end);
            assert!(desktop_rename().is_none());
            assert_eq!(fs::read(desktop.join(name)).unwrap(), b"sentinel");
            if name != name.trim() && !name.trim().is_empty() {
                assert!(!desktop.join(name.trim()).exists());
            }
        }
    }
    for directory in [false, true] {
        for wanted in [" new.txt ", " . ", " .. "] {
            let home = desktop_session(&[(b"notes.txt", directory)]);
            let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
            begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
            set_rename_text(wanted);
            mutation_end_rename(RenameEnd::Confirmed);
            assert!(desktop_rename().is_none());
            assert!(desktop.join(wanted).exists());
            assert!(!desktop.join("notes.txt").exists());
            let (listing, _) = desktop_listing();
            assert!(listing.iter().any(|entry| entry.name == wanted.as_bytes()
                && entry.label == wanted
                && entry.directory == directory));
        }
    }
    let home = desktop_session(&[(b"notes.txt", false), (b" padded.txt ", false)]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    seeddesk_atomic_file::write(desktop.join(" padded.txt "), b"destination").unwrap();
    begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
    set_rename_text(" padded.txt ");
    mutation_end_rename(RenameEnd::Confirmed);
    assert_eq!(renamed_text(), " padded.txt ");
    assert!(desktop.join("notes.txt").exists());
    assert_eq!(
        fs::read(desktop.join(" padded.txt ")).unwrap(),
        b"destination"
    );
    assert!(!desktop.join("padded.txt").exists());
}

#[test]
fn a_refused_rename_keeps_its_draft_while_the_new_target_gets_keys() {
    for wanted in ["occupied.txt", ".."] {
        let home = desktop_session(&[(b"notes.txt", false), (b"occupied.txt", false)]);
        begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
        set_rename_text(wanted);
        let before = desktop_rename().unwrap().editor;
        let mut state = open_menu(bare_desktop_state());
        complete_desktop_mutations(&mut state);
        let kept = desktop_rename().unwrap();
        assert!(!kept.active);
        assert!(kept.error.is_some());
        assert_eq!(kept.editor, before);
        let state = type_name(state, "z");
        assert_eq!(menu_session().query(), "z");
        assert_eq!(desktop_rename().unwrap().editor, before);
        let mut state = state;
        update_generation_state(&mut state, |generation| generation.menu_output = None);
        let field = desktop_rename_field(&state).unwrap();
        let reason = field.reason.unwrap();
        let at = center_of(reason);
        let (state, _) = mutation_press_at(state, at.x, at.y);
        assert!(desktop_rename_has_keys(&state));
        begin_desktop_rename(&bare_desktop_state(), Some(b"occupied.txt"));
        assert_eq!(desktop_rename().unwrap().name, b"notes.txt");
        set_rename_text("correct.txt");
        let (_, _, consumed) = mutation_press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        assert!(consumed);
        assert!(desktop_rename().is_none());
        assert!(home
            .path()
            .join(DESKTOP_DIRECTORY_NAME)
            .join("correct.txt")
            .is_file());
    }
}

#[test]
fn a_refused_rename_survives_click_away_and_other_desktop_focus_routes() {
    for wanted in ["occupied.txt", ".."] {
        let _home = desktop_session(&[(b"notes.txt", false), (b"occupied.txt", false)]);
        begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
        set_rename_text(wanted);
        let state = bare_desktop_state();
        let field = desktop_rename_field(&state).unwrap();
        let at = pt(
            (field.rectangle.right() + 20) as f64,
            (field.rectangle.bottom() + 20) as f64,
        );
        let (mut state, _) = mutation_press_at(state, at.x, at.y);
        assert!(!desktop_rename().unwrap().active);
        let editor = desktop_rename().unwrap().editor;
        let (next, _, consumed) = type_character(state, 'x');
        state = next;
        assert!(!consumed);
        assert_eq!(desktop_rename().unwrap().editor, editor);
        activate_desktop_rename();
        switch_virtual_desktop(&mut state, 1);
        assert!(!desktop_rename().unwrap().active);
        activate_desktop_rename();
        let _ = open_polkit_prompt(&mut state, 794, 795);
        assert!(!desktop_rename().unwrap().active);
        assert_eq!(desktop_rename().unwrap().editor, editor);
        let _ = cancel_polkit_prompt(&mut state);
        activate_desktop_rename();
        mutation_end_rename(RenameEnd::Cancelled);
        assert!(desktop_rename().is_none());
    }
}

#[test]
fn a_rename_reason_stays_inside_a_small_output_without_moving_its_field() {
    let _home = desktop_session(&[(b"notes.txt", false), (b"occupied.txt", false)]);
    begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
    set_rename_text("occupied.txt");
    let mut state = bare_desktop_state();
    // Two tiles must fit; a 1-cell grid collapses to the overflow tile with no visible rename
    // field.
    state.outputs[0].width = 280;
    state.outputs[0].height = 180;
    let before = desktop_rename_field(&state).unwrap().rectangle;
    mutation_end_rename(RenameEnd::Confirmed);
    let field = desktop_rename_field(&state).unwrap();
    assert_eq!(field.rectangle, before);
    let reason = field.reason.unwrap();
    let area = work_area(desktop_output(&state).unwrap().1);
    assert!(area.x <= reason.x && reason.right() <= area.right());
    assert!(area.y <= reason.y && reason.bottom() <= area.bottom());
    assert!(desktop_rename().unwrap().active);
}

fn mutation_press_at(state: DesktopState, x: f64, y: f64) -> (DesktopState, DesktopAction) {
    let (mut state, action) = press_at(state, x, y);
    complete_desktop_mutations(&mut state);
    (state, action)
}
fn mutation_press_key(
    state: DesktopState,
    modifiers: ShortcutModifiers,
    code: u32,
) -> (DesktopState, DesktopAction, bool) {
    let (mut state, action, consumed) = press_key(state, modifiers, code);
    complete_desktop_mutations(&mut state);
    (state, action, consumed)
}
fn mutation_end_rename(end: RenameEnd) {
    end_desktop_rename(end);
    complete_desktop_mutations(&mut bare_desktop_state());
}

#[test]
fn desktop_mutations_wait_for_completion_and_do_not_replace_newer_editors() {
    let home = desktop_session(&[(b"notes.txt", false), (b"other.txt", false)]);
    let directory = home.path().join(DESKTOP_DIRECTORY_NAME);
    let mut state = bare_desktop_state();
    begin_desktop_rename(&bare_desktop_state(), Some(b"notes.txt"));
    set_rename_text("changed.txt");
    end_desktop_rename(RenameEnd::Confirmed);
    let old = desktop_rename().unwrap();
    assert!(old.pending.is_some());
    assert!(directory.join("notes.txt").exists());
    assert!(!directory.join("changed.txt").exists());
    // Polls and unrelated input need no response from the held filesystem lane.
    poll_desktop_mutations(&mut state);
    let (entries, total) = desktop_listing();
    let tile = desktop_grid(desktop_output(&state).unwrap().1, &entries, total)[0];
    let at = pt(
        f64::from(tile.rectangle.x + tile.rectangle.width / 2),
        f64::from(tile.rectangle.y + DESKTOP_ICON_TOP + DESKTOP_ICON_HEIGHT / 2),
    );
    assert!(
        !desktop_rename_field(&state).unwrap().rectangle.contains(at),
        "the context press targets the icon, not its name editor"
    );
    let state = open_desktop_menu_by_pressing(state, at);
    assert!(desktop_menu_action_busy(&state, DesktopMenuAction::Rename));
    assert!(desktop_menu_action_busy(&state, DesktopMenuAction::Trash));
    let (mut state, _) = pick_desktop_menu_without_completion(state, "Rename");
    assert_eq!(desktop_rename().unwrap().identity, old.identity);
    assert!(open_desktop_menu(&state).is_some());
    activate_desktop_rename();
    end_desktop_rename(RenameEnd::Cancelled);
    begin_desktop_rename(&bare_desktop_state(), Some(b"other.txt"));
    update_desktop_rename(|editor| {
        editor.insert_str("draft");
    });
    let newer = desktop_rename().unwrap();
    complete_desktop_mutations(&mut state);
    assert!(directory.join("changed.txt").exists());
    assert_eq!(desktop_rename().unwrap(), newer);
    assert!(desktop_listing()
        .0
        .iter()
        .any(|entry| entry.name == b"changed.txt"));
    end_desktop_rename(RenameEnd::Cancelled);
    make_desktop_entry(&bare_desktop_state(), NewEntry::Folder);
    assert!(!directory.join("New Folder").exists());
    begin_desktop_rename(&bare_desktop_state(), Some(b"other.txt"));
    end_desktop_rename(RenameEnd::Cancelled);
    complete_desktop_mutations(&mut state);
    assert!(directory.join("New Folder").is_dir());
    assert!(
        desktop_rename().is_none(),
        "late creation must not reopen an editor after a newer editing session"
    );
}

fn pick_desktop_menu_without_completion(
    state: DesktopState,
    label: &str,
) -> (DesktopState, DesktopAction) {
    let (_, layout) = open_desktop_menu(&state).unwrap();
    let row = layout.rows.iter().find(|row| row.label == label).unwrap();
    let at = center_of(row.rectangle);
    press_at(state, at.x, at.y)
}

#[test]
fn trashing_a_refused_rename_source_allows_the_next_entry_to_be_renamed() {
    let _home = desktop_session(&[(b"notes.txt", false), (b"occupied.txt", false)]);
    let mut state = bare_desktop_state();
    begin_desktop_rename(&state, Some(b"notes.txt"));
    set_rename_text("occupied.txt");
    end_desktop_rename(RenameEnd::Confirmed);
    complete_desktop_mutations(&mut state);
    assert!(desktop_rename().unwrap().error.is_some());
    end_desktop_rename(RenameEnd::LeftBehind);
    assert!(!desktop_rename().unwrap().active);
    assert!(
        desktop_rename().unwrap().pending.is_none(),
        "clicking away does not retry the refused draft"
    );
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(evening_time())
    });
    assert!(trash_desktop_entry(&state, b"notes.txt"));
    complete_desktop_mutations(&mut state);
    assert!(
        desktop_rename().is_none(),
        "a successful removal retires its draft"
    );
    begin_desktop_rename(&state, Some(b"occupied.txt"));
    let next = desktop_rename().unwrap();
    assert!(next.active);
    assert_eq!(next.name, b"occupied.txt");
    assert!(desktop_rename_field(&state).is_some());
}

#[test]
fn a_pending_rename_keeps_its_editor_and_does_not_swallow_typing() {
    let _home = desktop_session(&[(b"notes.txt", false), (b"other.txt", false)]);
    let state = bare_desktop_state();
    begin_desktop_rename(&state, Some(b"notes.txt"));
    update_desktop_rename(|editor| {
        editor.clear();
        editor.insert_str("changed.txt");
    });
    end_desktop_rename(RenameEnd::Confirmed);
    let pending = desktop_rename().unwrap();
    assert!(pending.pending.is_some());
    end_desktop_rename(RenameEnd::LeftBehind);
    begin_desktop_rename(&state, Some(b"other.txt"));
    let kept = desktop_rename().unwrap();
    assert_eq!(kept.identity, pending.identity);
    assert_eq!(kept.editor, pending.editor);
    assert!(kept.active);
    let (mut state, action, consumed) = type_character(state, 'x');
    assert_eq!(action, DesktopAction::None);
    assert!(
        !consumed,
        "typing during pending work travels to the keyboard owner"
    );
    assert_eq!(desktop_rename().unwrap().editor, pending.editor);
    complete_desktop_mutations(&mut state);
}

#[test]
fn an_overlapping_start_panel_receives_a_press_above_a_kept_rename() {
    seeddesk_test_seal::seal_test!();
    let _clock = StableTargetClock::new();
    let at = keyboard_now();
    let _home = desktop_session(&[(b"notes.txt", false), (b"occupied.txt", false)]);
    // A host scan publishing between layout and press legitimately makes
    // targets settle. This routing fixture owns that catalog as well.
    let _system_catalog = program::hold_test_catalog();
    // A complete owned catalog fills the viewport independently of a host
    // catalog scan or the catalog left by another fixture on this worker.
    let catalog = hold_catalog(
        (0..12)
            .map(|index| catalog_app(&format!("overlap-{index}"), 800, 500))
            .collect(),
    );
    let mut state = bare_desktop_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    // Keep rows over the rename warning with the account line as well as
    // session actions in the Start footer. The press below still comes from
    // the actual intersection, not a remembered menu coordinate.
    state.outputs[0].height = 480;
    rehome_displays(&mut state);
    begin_desktop_rename(&state, Some(b"occupied.txt"));
    update_desktop_rename(|editor| {
        editor.clear();
        editor.insert_str("notes.txt");
    });
    end_desktop_rename(RenameEnd::Confirmed);
    complete_desktop_mutations(&mut state);
    end_desktop_rename(RenameEnd::LeftBehind);
    let field = desktop_rename_field(&state).unwrap();
    open_start_menu(&mut state, 0);
    refresh_scene(&mut state);
    fix_keyboard_clock(at + BAR_SETTLE);
    let layout = menu_layout(shell(state.outputs[0])).unwrap();
    let target = layout.rows.iter().find_map(|row| {
        [Some(field.rectangle), field.reason].into_iter().flatten().find_map(|kept| {
            let left = row.rectangle.x.max(kept.x);
            let top = row.rectangle.y.max(kept.y);
            let right = row.rectangle.right().min(kept.right());
            let bottom = row.rectangle.bottom().min(kept.bottom());
            (left < right && top < bottom).then_some(Point { x: f64::from(left), y: f64::from(top) })
        })
    }).unwrap_or_else(|| panic!("the fixture puts a menu row over the kept field or its reason: rows={:?}, field={:?}, reason={:?}", layout.rows.iter().map(|row| row.rectangle).collect::<Vec<_>>(), field.rectangle, field.reason));
    let (state, action) = press_at(state, target.x, target.y);
    assert!(
        matches!(action, DesktopAction::LaunchApplication { .. }),
        "the panel above the draft owns this press: {action:?}"
    );
    assert!(!desktop_rename().unwrap().active);
    assert!(open_menu_output(&state).is_none());
}

#[test]
fn a_late_creation_does_not_take_keys_back_from_a_typed_start_menu() {
    let home = desktop_session(&[]);
    let mut state = bare_desktop_state();
    make_desktop_entry(&state, NewEntry::Folder);
    assert!(!home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("New Folder")
        .exists());
    state = type_name(open_menu(state), "keep typing");
    complete_desktop_mutations(&mut state);
    assert!(home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("New Folder")
        .is_dir());
    assert_eq!(menu_session().query(), "keep typing");
    assert!(desktop_rename().is_none());
    state = type_name(state, " here");
    assert_eq!(menu_session().query(), "keep typing here");
    assert!(open_menu_output(&state).is_some());
}

#[test]
fn a_trash_worker_refusal_keeps_the_decided_retry_notice() {
    let home = desktop_session(&[(b"notes.txt", false)]);
    let mut state = bare_desktop_state();
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(evening_time())
    });
    assert!(trash_desktop_entry(&state, b"notes.txt"));
    let trash = home.path().join(TRASH_DIRECTORY);
    fs::create_dir_all(&trash).unwrap();
    seeddesk_atomic_file::write(
        trash.join(TRASH_FILES_DIRECTORY),
        b"a file blocks the Trash directory",
    )
    .unwrap();
    complete_desktop_mutations(&mut state);
    assert!(home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("notes.txt")
        .is_file());
    let generation = generation_state(&state);
    let notice = &generation.notifications.items.last().unwrap().notification;
    assert_eq!(notice.body, "The item stayed in place. Open its folder in File Explorer to retry and see the reason. Delete Permanently is a separate choice there.");
}

#[test]
fn a_trash_worker_disconnect_reports_an_unconfirmed_outcome_once() {
    let _home = desktop_session(&[(b"notes.txt", false)]);
    let mut state = bare_desktop_state();
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(evening_time())
    });
    assert!(trash_desktop_entry(&state, b"notes.txt"));
    disconnect_desktop_mutations();
    poll_desktop_mutations(&mut state);
    let generation = generation_state(&state);
    let count = generation.notifications.items.len();
    let notice = &generation.notifications.items.last().unwrap().notification;
    assert!(!notice.body.contains("stayed in place"));
    assert!(notice.body.contains("check the item"));
    poll_desktop_mutations(&mut state);
    assert_eq!(generation_state(&state).notifications.items.len(), count);
}

#[test]
fn a_locked_creation_completion_preserves_a_kept_rename_draft() {
    let home = desktop_session(&[(b"notes.txt", false), (b"occupied.txt", false)]);
    let mut state = bare_desktop_state();
    begin_desktop_rename(&state, Some(b"notes.txt"));
    set_rename_text("occupied.txt");
    end_desktop_rename(RenameEnd::Confirmed);
    complete_desktop_mutations(&mut state);
    end_desktop_rename(RenameEnd::LeftBehind);
    let kept = desktop_rename().unwrap();
    assert!(kept.error.is_some() && !kept.active);
    make_desktop_entry(&state, NewEntry::Folder);
    establish_lock_curtain(&mut state);
    assert!(generation_state(&state).locked());
    assert!(desktop_rename_field(&state).is_none());
    complete_desktop_mutations(&mut state);
    assert!(home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("New Folder")
        .is_dir());
    state.power.unlock_requested = true;
    answer_machine_unlock(&mut state);
    assert!(!generation_state(&state).locked());
    assert_eq!(desktop_rename().unwrap(), kept);
    assert!(desktop_rename_field(&state).is_some());
}

#[test]
fn rename_failures_keep_the_description_without_the_os_error_suffix() {
    for error in [
        io::Error::new(
            io::ErrorKind::StorageFull,
            "No space left on device (os error 28)",
        ),
        io::Error::from_raw_os_error(libc::ENOSPC),
    ] {
        let refusal = RenameRefusal::from_io(error);
        let lines = rename_reason_lines(&refusal, true, 1200).join(" ");
        assert!(
            lines.starts_with("The rename failed: No space left on device"),
            "{lines}"
        );
        assert!(!lines.contains("(os error"));
        assert!(lines.contains("Enter tries again"));
    }
}

#[test]
fn a_disconnected_rename_worker_reports_an_uncertain_outcome() {
    let _home = desktop_session(&[(b"notes.txt", false)]);
    let mut state = bare_desktop_state();
    begin_desktop_rename(&state, Some(b"notes.txt"));
    update_desktop_rename(|editor| {
        editor.clear();
        editor.insert_str("renamed.txt");
    });
    end_desktop_rename(RenameEnd::Confirmed);
    disconnect_desktop_mutations();
    poll_desktop_mutations(&mut state);
    let kept = desktop_rename().unwrap();
    assert_eq!(kept.editor.text(), "renamed.txt");
    assert!(kept.pending.is_none());
    let message = rename_reason_lines(kept.error.as_ref().unwrap(), true, 1200).join(" ");
    assert!(message.starts_with("SeedDesk lost track of the rename before it finished. Check the item in File Explorer before trying again."));
    assert!(!message.contains("The rename failed"));
}

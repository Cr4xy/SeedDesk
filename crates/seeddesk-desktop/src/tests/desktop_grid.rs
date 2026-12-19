/// A session whose desktop directory holds exactly `entries`, adopted as
/// this test's own. The returned directory has to outlive the test: it
/// takes the desktop with it when it is dropped.
fn desktop_session(entries: &[(&[u8], bool)]) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    fs::create_dir(&desktop).unwrap();
    for (name, directory) in entries {
        let path = desktop.join(OsStr::from_bytes(name));
        if *directory {
            fs::create_dir(&path).unwrap();
        } else {
            seeddesk_atomic_file::write(&path, b"contents").unwrap();
        }
    }
    adopt_session_home(home.path().to_str().unwrap()).unwrap();
    complete_desktop_read();
    home
}

fn bare_desktop_state() -> DesktopState {
    let mut state = click_focus_state();
    state.windows.clear();
    state.focused_window = None;
    state
}

fn desktop_file_explorer_catalog() -> HeldCatalog {
    let mut application = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    application.title = "File Explorer".to_owned();
    application.open_path = true;
    hold_catalog(vec![application])
}

fn entry(name: &str, directory: bool) -> DesktopEntry {
    DesktopEntry {
        name: name.as_bytes().to_vec(),
        label: name.to_owned(),
        directory,
    }
}

fn tile_center(entries: &[DesktopEntry], index: usize) -> Point {
    let tile = desktop_grid(shell(output()), entries, entries.len())
        .into_iter()
        .nth(index)
        .expect("the grid must have a tile at this index");
    pt(
        f64::from(tile.rectangle.x + tile.rectangle.width / 2),
        f64::from(tile.rectangle.y + tile.rectangle.height / 2),
    )
}

#[test]
fn a_session_with_no_desktop_directory_is_given_one() {
    let home = tempfile::tempdir().unwrap();
    adopt_session_home(home.path().to_str().unwrap()).unwrap();
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    assert!(
        !desktop.exists(),
        "adoption schedules I/O rather than doing it"
    );
    complete_desktop_read();
    assert!(
        desktop.is_dir(),
        "a desktop nobody has put anything on yet is empty, not absent"
    );
    let (entries, total) = desktop_listing();
    assert!(entries.is_empty());
    assert_eq!(total, 0);
}

#[test]
fn the_listing_puts_folders_first_and_leaves_dot_names_out() {
    let _home = desktop_session(&[
        (b"zebra.txt", false),
        (b"Album", true),
        (b".hidden", false),
        (b".config", true),
        (b"apple.txt", false),
        (b"notes", true),
    ]);
    let (entries, total) = desktop_listing();
    assert_eq!(
        entries
            .iter()
            .map(|entry| (entry.label.as_str(), entry.directory))
            .collect::<Vec<_>>(),
        vec![
            ("Album", true),
            ("notes", true),
            ("apple.txt", false),
            ("zebra.txt", false),
        ]
    );
    assert_eq!(total, entries.len());
}

/// A link to a folder opens like the folder it names, which means the
/// listing has to follow it rather than report the link itself.
#[test]
fn a_link_to_a_folder_is_a_folder() {
    let home = desktop_session(&[(b"target", true)]);
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    std::os::unix::fs::symlink(desktop.join("target"), desktop.join("shortcut")).unwrap();
    std::os::unix::fs::symlink(desktop.join("nothing"), desktop.join("broken")).unwrap();
    let (entries, _) = read_desktop_entries(&desktop).unwrap();
    let kind = |name: &str| {
        entries
            .iter()
            .find(|entry| entry.label == name)
            .map(|entry| entry.directory)
    };
    assert_eq!(kind("shortcut"), Some(true));
    // A link to nothing is offered as a file, so opening it reports the
    // breakage instead of the desktop quietly hiding it.
    assert_eq!(kind("broken"), Some(false));
}

#[test]
fn a_name_that_is_not_text_is_drawn_lossily_and_opened_whole() {
    let name = b"caf\xe9.txt";
    let home = desktop_session(&[(name, false)]);
    let (entries, _) = desktop_listing();
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0].label.contains('\u{fffd}'),
        "a byte no encoding explains is drawn as a replacement"
    );
    let state = bare_desktop_state();
    let center = tile_center(&entries, 0);
    fix_pointer_clock(seeddesk_core::clock::behaviour());
    let (state, first) = press_at(state, center.x, center.y);
    assert_eq!(first, DesktopAction::None);
    let (_, opened) = press_at(state, center.x, center.y);
    forget_pointer_motion();
    let parameters = expect_launch(&opened).parameters;
    assert_eq!(
        parameters.get(OPEN_PATH_PARAMETER).unwrap().as_slice(),
        home.path()
            .join(DESKTOP_DIRECTORY_NAME)
            .join(OsStr::from_bytes(name))
            .as_os_str()
            .as_bytes()
    );
}

#[test]
fn the_grid_fills_columns_downward_inside_the_work_area() {
    let entries = (0..8)
        .map(|index| entry(&format!("entry-{index}"), false))
        .collect::<Vec<_>>();
    let tiles = desktop_grid(shell(output()), &entries, entries.len());
    assert_eq!(tiles.len(), entries.len());
    let area = work_area(shell(output()));
    for tile in &tiles {
        assert!(
            rectangle_fits(tile.rectangle, area),
            "a tile must stand inside the work area"
        );
    }
    // Five rows fit this output, so the sixth entry starts a new column.
    assert_eq!(tiles[0].rectangle.x, tiles[4].rectangle.x);
    assert!(tiles[1].rectangle.y > tiles[0].rectangle.y);
    assert!(tiles[5].rectangle.x > tiles[0].rectangle.x);
    assert_eq!(tiles[5].rectangle.y, tiles[0].rectangle.y);
}

/// More entries than the screen holds are not silently dropped: the last
/// tile says how many are not shown, and opens the directory holding them.
#[test]
fn entries_the_grid_has_no_room_for_are_counted_and_reachable() {
    let _catalog = desktop_file_explorer_catalog();
    let entries = (0..200)
        .map(|index| entry(&format!("entry-{index:03}"), false))
        .collect::<Vec<_>>();
    let tiles = desktop_grid(shell(output()), &entries, entries.len());
    let overflow = tiles.last().expect("a full grid still has tiles");
    assert_eq!(overflow.entry, None);
    assert_eq!(overflow.remaining, entries.len() - (tiles.len() - 1));
    let home = desktop_session(&[]);
    let state = bare_desktop_state();
    let target = desktop_target(*overflow).expect("the overflow tile opens the directory");
    assert_eq!(
        open_desktop_target(&state, &target),
        expected_launch(
            FILE_EXPLORER_APPLICATION_ID,
            centered_in_work_area(shell(output()), 1000, 640),
        )
        .with_parameters(BTreeMap::from([(
            REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
            home.path()
                .join(DESKTOP_DIRECTORY_NAME)
                .into_os_string()
                .into_vec(),
        )]))
    );
}

/// Folders go to File Explorer and other files to the file opener on the second press. Windows
/// programs also go to the opener (never launched directly): it queries `program_files` in the
/// session-bus holder or reuses a prior choice.
#[test]
fn a_second_press_opens_a_folder_in_the_manager_and_a_file_by_association() {
    let catalog = desktop_file_explorer_catalog();
    let home = desktop_session(&[
        (b"album", true),
        (b"notes.txt", false),
        (b"setup.exe", false),
    ]);
    let (entries, _) = desktop_listing();
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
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
        (
            2,
            FILE_OPENER_APPLICATION_ID,
            "setup.exe",
            OPENED_WINDOW_HEIGHT,
            LaunchSize::Program,
        ),
    ] {
        let mut state = bare_desktop_state();
        state.repository_catalog_id.clone_from(&catalog.identity);
        let center = tile_center(&entries, index);
        let (state, first) = press_at(state, center.x, center.y);
        assert_eq!(
            first,
            DesktopAction::None,
            "one press on {name:?} must open nothing"
        );
        let (_, opened) = press_at(state, center.x, center.y);
        assert_eq!(
            opened,
            expected_launch(
                application_id,
                centered_in_work_area(shell(output()), OPENED_WINDOW_WIDTH, height),
            )
            .with_image_declaration(
                (application_id == FILE_EXPLORER_APPLICATION_ID)
                    .then(|| expected_registered_launch_image(application_id))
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
            })
        );
    }
}

#[test]
fn a_directory_stays_closed_when_file_explorer_cannot_open_paths() {
    let catalog = hold_catalog(vec![catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640)]);
    let _home = desktop_session(&[(b"album", true)]);
    let mut state = bare_desktop_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    assert_eq!(
        open_desktop_target(
            &state,
            &DesktopTarget {
                name: b"album".to_vec(),
                directory: true,
            },
        ),
        DesktopAction::None,
        "the desktop must not bypass the catalog's typed open-path declaration"
    );
}

#[test]
fn pressing_one_entry_and_then_another_opens_neither() {
    let _home = desktop_session(&[(b"album", true), (b"notes.txt", false)]);
    let (entries, _) = desktop_listing();
    let state = bare_desktop_state();
    let first = tile_center(&entries, 0);
    let second = tile_center(&entries, 1);
    let (state, action) = press_at(state, first.x, first.y);
    assert_eq!(action, DesktopAction::None);
    let (state, action) = press_at(state, second.x, second.y);
    assert_eq!(action, DesktopAction::None);
    let (_, action) = press_at(state, first.x, first.y);
    assert_eq!(
        action,
        DesktopAction::None,
        "the press on the second entry disarms the first"
    );
}

#[test]
fn a_press_that_landed_on_a_window_never_opens_a_desktop_entry() {
    let _home = desktop_session(&[(b"album", true)]);
    let (entries, _) = desktop_listing();
    let center = tile_center(&entries, 0);
    let state = click_focus_state();
    for _ in 0..2 {
        let (_, action) = send_event(
            state.clone(),
            pointer_button_on(
                DESKTOP_OPEN_BUTTON,
                center,
                DesktopPointerButtonState::Pressed,
                Some(1),
            ),
        );
        assert_eq!(action, DesktopAction::None);
    }
}

#[test]
fn the_desktop_grid_is_composed_into_the_desktop_of_its_own() {
    let _home = desktop_session(&[(b"album", true), (b"notes.txt", false)]);
    let before = bare_desktop_state();
    let mut after = migrate_state(before.clone());
    refresh_scene(&mut after);
    validate_migration(&before, &after).expect("the desktop grid must compose a valid desktop");
    assert!(
        !after.background.is_empty(),
        "a desktop with entries on it draws them under the windows"
    );
    assert_eq!(after.background_id, scene_identity(&after.background));
    let area = work_area(shell(output()));
    for element in &after.background {
        assert!(
            !element.pointer_opaque,
            "a desktop element must never take the pointer from a window"
        );
        assert!(
            element.rectangle.y >= area.y * SCENE_UNITS_PER_PIXEL
                && element.rectangle.bottom()
                    <= i64::from(area.bottom()) * i64::from(SCENE_UNITS_PER_PIXEL),
            "the grid stays clear of the bar"
        );
    }
}

/// The paired wall-second events recompose the shell once; the desktop
/// under it keeps its name until something really changes it, which is
/// what keeps a screen of file names off the wire with that repaint.
#[test]
fn a_paired_clock_tick_renames_the_scene_once_and_leaves_the_desktop_alone() {
    let _home = desktop_session(&[(b"album", true), (b"notes.txt", false)]);
    let mut state = migrate_state(bare_desktop_state());
    refresh_scene(&mut state);
    let composed = state.clone();
    let (staged, _) = send_event(
        state.clone(),
        DesktopEvent::Clock {
            time: evening_time(),
        },
    );
    assert_eq!(
        staged.scene_id, composed.scene_id,
        "the clock half keeps the current scene until the paired frame report"
    );
    let (ticked, _) = send_event(
        staged,
        DesktopEvent::Frames {
            interval_micros: 1_000_000,
            displays: vec![DisplayFrameCount {
                display: "card0-DP-1".to_owned(),
                presented: 60,
            }],
        },
    );
    assert_ne!(
        ticked.scene_id, composed.scene_id,
        "the bar's paired readings are part of what the scene is"
    );
    assert_eq!(
        ticked.background_id, composed.background_id,
        "nothing about the desktop changed, so it keeps the name it had"
    );
}

fn drawn_tile_rows(name: &str) -> Vec<String> {
    let entries = [entry(name, false)];
    let mut elements = Vec::new();
    let ((), drawn) = shown_text::recording(|| {
        push_desktop_grid(
            &mut elements,
            OutputGrid {
                output: output(),
                scale_percent: 100,
            },
            shell(output()),
            &entries,
            &[true],
            entries.len(),
            true,
        );
    });
    shown_text::drawn_lines(&drawn)
        .map(|(_, line)| {
            let start = line.layout.clusters.iter().map(|c| c.source.start).min();
            let end = line.layout.clusters.iter().map(|c| c.source.end).max();
            start
                .zip(end)
                .map_or_else(String::new, |(start, end)| line.text[start..end].to_owned())
        })
        .collect()
}

#[test]
fn a_short_name_is_drawn_whole() {
    assert_eq!(drawn_tile_rows("notes.txt"), vec!["notes.txt".to_owned()]);
}

/// A name too long for its lines is cut in the middle, the way File Explorer
/// shortens one: the start of it, the cut mark, then its real suffix, so a
/// long name cannot push what it really is out of view.
#[test]
fn a_long_name_wraps_and_is_cut_before_its_suffix() {
    let width = DESKTOP_TILE_WIDTH - DESKTOP_LABEL_PADDING * 2;
    let rows = drawn_tile_rows("a-screenshot-taken-on-a-very-long-evening-by-the-sea.png.exe");
    assert_eq!(rows.len(), DESKTOP_LABEL_LINES);
    for row in &rows {
        assert!(text_width(body_font(), row) <= width, "{row}");
    }
    assert!(
        rows[0].starts_with("a-screenshot"),
        "the name starts in order"
    );
    assert!(
        rows.last()
            .unwrap()
            .ends_with(&format!("{LABEL_CUT_MARK}.exe")),
        "{rows:?}"
    );
}

#[test]
fn a_name_with_a_very_long_suffix_keeps_its_ending() {
    let rows =
        drawn_tile_rows("short.a-suffix-far-too-long-for-any-tile-to-hold-whole-and-then-exe");
    assert_eq!(rows.len(), DESKTOP_LABEL_LINES);
    let last = rows.last().unwrap();
    assert!(last.contains(LABEL_CUT_MARK), "{rows:?}");
    assert!(last.ends_with("then-exe"), "{rows:?}");
}

/// A character that would turn the end of a name round, or show nothing, is
/// drawn as its code point, as File Explorer draws it.
#[test]
fn a_name_is_drawn_with_its_hidden_characters_named() {
    let rows = drawn_tile_rows("cat-\u{202E}gnp.jar");
    let drawn = rows.concat();
    assert!(drawn.contains("\\u{202e}gnp.jar"), "{rows:?}");
    assert!(!drawn.contains('\u{202E}'), "{rows:?}");
    let rows = drawn_tile_rows("two\nlines");
    assert_eq!(rows.concat(), "two\\u{a}lines");
}

/// The grid is bounded however much room a screen has, because one entry's
/// name costs more elements than the whole rest of the shell and every
/// pointer motion pays for all of them.
#[test]
fn the_grid_draws_a_bounded_number_of_tiles_however_large_the_screen() {
    let wide = rect(0, 0, 3840, 2160);
    let entries = (0..200)
        .map(|index| entry(&format!("entry-{index:03}"), false))
        .collect::<Vec<_>>();
    let tiles = desktop_grid(shell(wide), &entries, entries.len());
    assert_eq!(tiles.len(), MAX_DESKTOP_TILES);
    let overflow = tiles.last().expect("a bounded grid still has tiles");
    assert_eq!(overflow.entry, None);
    assert_eq!(
        overflow.remaining,
        entries.len() - (MAX_DESKTOP_TILES - 1),
        "the overflow tile counts every entry the bound left out"
    );
}

/// When an open Start menu forces ladder fallback on every pointer motion, rungs with identical
/// grids must reuse the cached `Rc` rather than recomposing file names twice per motion.
/// `Rc::ptr_eq` checks reuse directly without a counter.
#[test]
fn a_ladder_pass_that_keeps_the_names_reuses_the_desktop_it_already_composed() {
    let _home = desktop_session(&[(b"album", true), (b"notes.txt", false)]);
    let state = bare_desktop_state();
    let composed = |detail| compose_background(&state, detail).elements;
    let full = composed(SceneDetail::FULL);
    assert!(!full.is_empty(), "the grid draws the entries it was given");
    // `Controls` differs from `Full` only in the bar's readings, which are
    // not the desktop's to draw.
    assert!(
        Rc::ptr_eq(&full, &composed(SceneDetail::CONTROLS)),
        "a rung that draws the same grid must reuse the composition"
    );
    // And the rung that really does change it composes a second one, which
    // is what says the reuse above is not simply a cache that never checks.
    let unnamed = composed(SceneDetail::ENTRIES);
    assert!(
        !Rc::ptr_eq(&full, &unnamed),
        "the rung that gives up the names must compose its own grid"
    );
    assert!(
        unnamed.len() < full.len(),
        "the grid without names is the smaller composition: \
         {} against {}",
        unnamed.len(),
        full.len()
    );
    // Coming back is a fresh composition rather than a stale one: the
    // cache holds one, and the one it holds is now the unnamed grid.
    let again = composed(SceneDetail::FULL);
    assert_eq!(
        again.as_ref(),
        full.as_ref(),
        "the grid composed again at the first rung is the grid it drew there"
    );
}

/// A scene that will not fit sheds the desktop's names before the labels
/// that name the shell's own controls: the bar is what the whole desktop
/// is reached through, and the icons still say what is on the desktop.
#[test]
fn a_crowded_desktop_sheds_its_entry_names_before_the_shells_control_labels() {
    let entries = (0..8)
        .map(|index| entry(&format!("entry-{index:03}"), index % 2 == 0))
        .collect::<Vec<_>>();
    let grid_at = |detail: SceneDetail| {
        let mut elements = Vec::new();
        push_desktop_grid(
            &mut elements,
            OutputGrid {
                output: output(),
                scale_percent: 100,
            },
            shell(output()),
            &entries,
            &vec![true; entries.len()],
            entries.len(),
            detail.draws_entry_names(),
        );
        elements.len()
    };
    let named = grid_at(SceneDetail::FULL);
    let unnamed = grid_at(SceneDetail::ENTRIES);
    assert!(
        unnamed > 0,
        "the icons that say what is on the desktop stay at every level"
    );
    assert!(
        unnamed * 4 < named,
        "a name is most of what a tile costs: {unnamed} of {named} elements remain"
    );
    // The shell's own labels are untouched at that level: nothing but the
    // bar's readings has gone before it.
    let mut shell_state = desk_state();
    update_generation_state(&mut shell_state, |generation| {
        generation.clock = None;
        generation.frame_rates = BTreeMap::new();
    });
    assert_eq!(
        compose_scene(&shell_state, None, SceneDetail::ENTRIES).len(),
        compose_scene(&shell_state, None, SceneDetail::CONTROLS).len(),
        "the level that drops entry names keeps every label naming a control"
    );
}

#[test]
fn a_press_on_a_window_between_two_on_an_entry_opens_nothing() {
    let _home = desktop_session(&[(b"album", true)]);
    let (entries, _) = desktop_listing();
    let center = tile_center(&entries, 0);
    let state = bare_desktop_state();
    let (state, action) = press_at(state, center.x, center.y);
    assert_eq!(action, DesktopAction::None);
    let mut state = state;
    state.windows = click_focus_state().windows.clone();
    let (mut state, action) = send_event(
        state,
        pointer_button_on(
            DESKTOP_OPEN_BUTTON,
            center,
            DesktopPointerButtonState::Pressed,
            Some(1),
        ),
    );
    assert_eq!(action, DesktopAction::None);
    state.windows.clear();
    state.focused_window = None;
    let (_, action) = press_at(state, center.x, center.y);
    assert_eq!(
        action,
        DesktopAction::None,
        "the press that went to a window ended the pair"
    );
}

/// Hover outlines are composed by the shell so pointer motion across tiles never puts the desktop
/// back on the wire; tiles covered by a window are not outlined because presses go to the window.
#[test]
fn the_hovered_tile_is_outlined_by_the_shell_and_only_when_it_is_reachable() {
    let _home = desktop_session(&[(b"album", true)]);
    let (entries, _) = desktop_listing();
    let center = tile_center(&entries, 0);
    let mut state = bare_desktop_state();
    state.pointer = center;
    let mut hovered = migrate_state(state.clone());
    refresh_scene(&mut hovered);
    let outline = |state: &DesktopState| {
        state
            .scene
            .iter()
            .filter(|element| element.rgba == desktop_hover_rgba())
            .count()
    };
    assert_eq!(outline(&hovered), 4, "an outline is the tile's four edges");
    assert!(
        hovered
            .background
            .iter()
            .all(|element| element.rgba != desktop_hover_rgba()),
        "nothing about the hover belongs to the desktop's own composition"
    );
    let mut elsewhere = hovered.clone();
    elsewhere.pointer = pt(700.0, 500.0);
    refresh_scene(&mut elsewhere);
    assert_eq!(outline(&elsewhere), 0);
    assert_eq!(elsewhere.background_id, hovered.background_id);
    let mut covered = state;
    covered.pointer = center;
    covered.windows = click_focus_state().windows.clone();
    let mut covered = migrate_state(covered);
    refresh_scene(&mut covered);
    assert_eq!(outline(&covered), 0);
}

#[test]
fn a_pick_over_a_covered_tile_inspects_the_window_standing_on_it() {
    let _home = desktop_session(&[(b"album", true)]);
    let (entries, _) = desktop_listing();
    let center = tile_center(&entries, 0);
    let mut bare = bare_desktop_state();
    bare.pointer = center;
    let covering = window_at(7, "first");
    assert!(
        covering.rectangle.contains(center),
        "the fixture window must stand over the tile it is meant to cover"
    );

    let (uncovered, action) = pointer_event(
        bare.clone(),
        DesktopEvent::WidgetPickRequested { picker: 91 },
    );
    assert_eq!(
        action,
        DesktopAction::None,
        "a tile nothing covers is the shell's own answer, with no client to ask"
    );
    let picker = owned_generation_state(&uncovered)
        .widget_picker
        .expect("the requested picker stands");
    assert_eq!(picker.window, None);
    assert_eq!(
        picker.inspection.nodes.last().expect("a leaf level").label,
        "Desktop item"
    );

    let mut covered = bare;
    covered.windows = vec![covering];
    let (covered, action) =
        pointer_event(covered, DesktopEvent::WidgetPickRequested { picker: 92 });
    assert_eq!(
        action,
        DesktopAction::QueryWidget {
            picker: 92,
            query: 1,
            window: 7,
        },
        "the window in front owns the point, so its client is the one asked"
    );
    let picker = owned_generation_state(&covered)
        .widget_picker
        .expect("the requested picker stands");
    assert_eq!(picker.window, Some(7));
    assert_eq!(
        picker.inspection.nodes.last().expect("a leaf level").label,
        "Application window"
    );
}

/// Drive a completed worker request explicitly: no thread schedule decides
/// when these generation fixtures acquire their first complete listing.
fn complete_desktop_read() {
    DESKTOP.with(|cell| {
        let mut directory = cell.borrow_mut();
        let directory = directory.as_mut().unwrap();
        let listing = read_desktop_snapshot(&directory.path, &mut None, true);
        directory.accept(DesktopReadResult {
            epoch: directory.epoch,
            listing,
        });
    });
}

#[test]
fn desktop_reads_keep_complete_data_during_pending_failed_and_stale_work() {
    let home = desktop_session(&[(b"kept", false)]);
    let (reader, requests, answers) = super::desktop_reader::DesktopReader::mailboxes();
    DESKTOP.with(|cell| {
        let mut directory = cell.borrow_mut();
        let directory = directory.as_mut().unwrap();
        directory.worker = Some(reader);
        directory.poll();
    });
    let old = requests.try_recv().unwrap();
    // No answer is supplied: this is a reader stuck inside a filesystem call.
    refresh_desktop_directory();
    assert_eq!(desktop_listing().0.as_ref(), &[entry("kept", false)]);
    make_desktop_entry(&bare_desktop_state(), NewEntry::Folder);
    complete_desktop_mutations(&mut bare_desktop_state());
    assert!(desktop_listing()
        .0
        .iter()
        .any(|entry| entry.label == "New Folder"));
    assert!(desktop_rename_field(&bare_desktop_state()).is_some());
    answers
        .try_send(DesktopReadResult {
            epoch: old.epoch,
            listing: Ok(Some(vec![entry("old", false)])),
        })
        .unwrap();
    refresh_desktop_directory();
    assert!(!desktop_listing().0.iter().any(|entry| entry.label == "old"));
    let current = requests.try_recv().unwrap();
    assert!(current.force);
    answers
        .try_send(DesktopReadResult {
            epoch: current.epoch,
            listing: Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        })
        .unwrap();
    refresh_desktop_directory();
    assert!(desktop_unavailable().is_some());
    assert!(desktop_listing()
        .0
        .iter()
        .any(|entry| entry.label == "kept"));
    // An explicit retry has its own epoch and recovers only on completion.
    reread_desktop_directory();
    let retry = requests.try_recv().unwrap();
    answers
        .try_send(DesktopReadResult {
            epoch: retry.epoch,
            listing: read_desktop_snapshot(
                &home.path().join(DESKTOP_DIRECTORY_NAME),
                &mut None,
                true,
            ),
        })
        .unwrap();
    refresh_desktop_directory();
    assert!(desktop_unavailable().is_none());
    assert_eq!(desktop_listing().1, 2);
}

/// Deliver a complete observation on the ordinary Clock path without relying
/// on the directory worker's schedule or sleeping for its polling interval.
fn desktop_grid_observe(
    state: DesktopState,
    listing: io::Result<Vec<DesktopEntry>>,
) -> DesktopState {
    let (reader, _, answers) = super::desktop_reader::DesktopReader::mailboxes();
    let epoch = DESKTOP.with(|cell| {
        let mut directory = cell.borrow_mut();
        let directory = directory.as_mut().unwrap();
        directory.worker = Some(reader);
        directory.pending = Some(directory.epoch);
        directory.epoch
    });
    answers
        .try_send(DesktopReadResult {
            epoch,
            listing: listing.map(Some),
        })
        .unwrap();
    send_answered_event(
        state,
        DesktopEvent::Clock {
            time: evening_time(),
        },
    )
    .0
}

#[test]
fn desktop_grid_holds_the_newest_snapshot_over_tiles_and_empty_cells() {
    let _home = desktop_session(&[(b"beta", false)]);
    let entries = desktop_listing().0;
    let mut state = bare_desktop_state();
    let point = tile_center(&entries, 0);
    state = drag_event(state, DesktopEvent::PointerMotion { position: point });
    let original = desktop_tile_at(&state).unwrap();
    state = desktop_grid_observe(state, Ok(vec![entry("alpha", false), entry("beta", false)]));
    assert_eq!(desktop_listing().1, 1);
    assert_eq!(desktop_tile_at(&state), Some(original));
    state = desktop_grid_observe(state, Ok(vec![entry("beta", false), entry("delta", false)]));
    assert_eq!(desktop_target(original).unwrap().name, b"beta");
    state = drag_event(state, pointer_motion(700.0, 300.0));
    assert_eq!(
        desktop_listing().0.as_ref(),
        &[entry("beta", false), entry("delta", false)]
    );
    // The next empty cell is protected too: an arrival cannot appear there.
    let empty = tile_center(
        &[
            entry("beta", false),
            entry("delta", false),
            entry("epsilon", false),
        ],
        2,
    );
    state = drag_event(state, DesktopEvent::PointerMotion { position: empty });
    state = desktop_grid_observe(
        state,
        Ok(vec![
            entry("beta", false),
            entry("delta", false),
            entry("epsilon", false),
        ]),
    );
    assert!(desktop_tile_at(&state).is_none());
    assert_eq!(desktop_listing().1, 2);
    let _ = drag_event(state, pointer_motion(700.0, 300.0));
    assert_eq!(desktop_listing().1, 3);
}

#[test]
fn desktop_grid_keeps_a_press_after_exit_and_applies_on_release() {
    let _home = desktop_session(&[(b"beta", false)]);
    let point = tile_center(&desktop_listing().0, 0);
    let (state, action) = pointer_down_at(bare_desktop_state(), point.x, point.y);
    assert_eq!(action, DesktopAction::None);
    let outside = pt(700.0, 300.0);
    let state = drag_event(state, DesktopEvent::PointerMotion { position: outside });
    let state = desktop_grid_observe(state, Ok(vec![entry("alpha", false), entry("beta", false)]));
    assert_eq!(desktop_listing().1, 1);
    let state = release_at(state, outside.x, outside.y);
    assert_eq!(desktop_listing().1, 2);
    // Start the second independent gesture on alpha, so it cannot complete
    // the earlier beta double-click and put a launch surface over the grid.
    let point = tile_center(&desktop_listing().0, 0);
    let (state, action) = pointer_down_at(state, point.x, point.y);
    assert_eq!(action, DesktopAction::None);
    let state = desktop_grid_observe(
        state,
        Ok(vec![
            entry("alpha", false),
            entry("beta", false),
            entry("gamma", false),
        ]),
    );
    let state = release_at(state, point.x, point.y);
    assert_eq!(
        desktop_listing().1,
        2,
        "release over the grid still protects it"
    );
    let _ = drag_event(state, DesktopEvent::PointerMotion { position: outside });
    assert_eq!(desktop_listing().1, 3);
}

#[test]
fn desktop_grid_disables_vanished_and_changed_kind_slots() {
    for replacement in [vec![entry("alpha", false)], vec![entry("beta", true)]] {
        let _home = desktop_session(&[(b"beta", false)]);
        let _catalog = desktop_file_explorer_catalog();
        let point = tile_center(&desktop_listing().0, 0);
        let state = drag_event(
            bare_desktop_state(),
            DesktopEvent::PointerMotion { position: point },
        );
        let original = desktop_tile_at(&state).unwrap();
        let before = compose_background(&state, SceneDetail::FULL);
        let mut state = desktop_grid_observe(state, Ok(replacement));
        assert_eq!(desktop_tile_at(&state), Some(original));
        assert!(desktop_target(original).is_none());
        let inspection = shell_widget_inspection(&state).unwrap();
        assert!(!inspection.nodes.last().unwrap().interactive);
        let after = compose_background(&state, SceneDetail::FULL);
        assert_ne!(
            before.identity, after.identity,
            "availability invalidates the background cache"
        );
        assert!(after
            .elements
            .iter()
            .any(|element| element.rgba == file_page_rgba().map(|channel| channel / 2)));
        refresh_scene(&mut state);
        assert!(state
            .scene
            .iter()
            .all(|element| element.rgba != desktop_hover_rgba()));
        for _ in 0..2 {
            let (next, action) = press_at(state, point.x, point.y);
            assert_eq!(action, DesktopAction::None);
            state = next;
        }
        open_desktop_menu_at(&mut state);
        assert!(
            desktop_menu_state(&state).is_none(),
            "an unavailable slot cannot open a background menu"
        );
    }
}

#[test]
fn desktop_grid_keeps_menu_and_rename_anchors_and_explicit_edits_immediate() {
    let _home = desktop_session(&[(b"beta", false)]);
    let point = tile_center(&desktop_listing().0, 0);
    let mut state = bare_desktop_state();
    state.pointer = point;
    open_desktop_menu_at(&mut state);
    let (_, menu) = open_desktop_menu(&state).unwrap();
    state = drag_event(state, pointer_motion(700.0, 300.0));
    state = desktop_grid_observe(state, Ok(vec![entry("alpha", false), entry("beta", false)]));
    assert_eq!(open_desktop_menu(&state).unwrap().1.panel, menu.panel);
    assert_eq!(desktop_listing().1, 1);
    update_generation_state(&mut state, |generation| generation.desktop_menu = None);
    refresh_scene(&mut state);
    assert_eq!(desktop_listing().1, 2);
    begin_desktop_rename(&state, Some(b"beta"));
    update_desktop_rename(|editor| editor.insert_str("typed"));
    let field = desktop_rename_field(&state).unwrap().rectangle;
    let typed = desktop_rename().unwrap().editor.text().to_owned();
    state = desktop_grid_observe(
        state,
        Ok(vec![
            entry("aardvark", false),
            entry("alpha", false),
            entry("beta", false),
        ]),
    );
    assert_eq!(desktop_rename_field(&state).unwrap().rectangle, field);
    assert_eq!(desktop_rename().unwrap().editor.text(), typed);
    state = desktop_grid_observe(state, Ok(vec![entry("alpha", false)]));
    desktop_entry_changed(None, Some(entry("created", false)));
    assert!(desktop_listing()
        .0
        .iter()
        .any(|item| item.name == b"created"));
    let beta = desktop_listing()
        .0
        .iter()
        .position(|item| item.name == b"beta")
        .unwrap();
    assert!(
        !desktop_availability()[beta],
        "an explicit creation cannot revive another vanished name"
    );
    desktop_entry_changed(Some(b"created"), Some(entry("renamed", false)));
    assert!(desktop_listing()
        .0
        .iter()
        .any(|item| item.name == b"renamed"));
    desktop_entry_changed(Some(b"renamed"), None);
    assert!(!desktop_listing()
        .0
        .iter()
        .any(|item| item.name == b"renamed"));
    end_desktop_rename(RenameEnd::Cancelled);
    refresh_scene(&mut state);
    assert!(
        !desktop_listing()
            .0
            .iter()
            .any(|item| item.name == b"aardvark"),
        "an explicit edit discarded the old pending snapshot"
    );
    // A later failed read also discards a pending success, without implying deletion.
    state.pointer = point;
    synchronize_desktop_grid(&state);
    state = desktop_grid_observe(state, Ok(vec![entry("later", false)]));
    state = desktop_grid_observe(state, Err(io::Error::from(io::ErrorKind::PermissionDenied)));
    assert!(desktop_unavailable().is_some());
    let _ = drag_event(state, pointer_motion(700.0, 300.0));
    assert!(!desktop_listing().0.iter().any(|item| item.name == b"later"));
}

#[test]
fn desktop_grid_refreshes_when_a_window_covers_the_point() {
    let _home = desktop_session(&[(b"beta", false)]);
    let point = tile_center(&desktop_listing().0, 0);
    let mut state = click_focus_state();
    state.windows[0].rectangle = rect(0, 0, 300, 400);
    state.pointer = point;
    assert!(pointer_on_a_window(&state));
    let _ = desktop_grid_observe(state, Ok(vec![entry("alpha", false), entry("beta", false)]));
    assert_eq!(desktop_listing().1, 2);
}

#[test]
fn desktop_grid_withdraws_a_vanished_menu_and_publishes_its_pending_snapshot() {
    let _home = desktop_session(&[(b"beta", false)]);
    let mut state = bare_desktop_state();
    state.pointer = tile_center(&desktop_listing().0, 0);
    open_desktop_menu_at(&mut state);
    assert!(open_desktop_menu(&state).is_some());
    let outside = pt(
        f64::from(state.outputs[0].right() - 2),
        f64::from(state.outputs[0].y + 2),
    );
    state = drag_event(state, DesktopEvent::PointerMotion { position: outside });
    state = desktop_grid_observe(state, Ok(vec![entry("alpha", false)]));
    assert!(
        desktop_menu_state(&state).is_none(),
        "the vanished target withdraws the menu's authority"
    );
    assert_eq!(
        desktop_listing().0.as_ref(),
        &[entry("alpha", false)],
        "a withdrawn menu cannot hold the old grid indefinitely"
    );
}

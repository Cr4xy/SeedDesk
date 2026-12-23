use super::*;
use crate::test_helpers::{
    carries_colour, fixture_app, new_chooser, payload_at, render_pixels, seeded_app, Directory,
};

#[track_caller]
fn window(name: &str) -> (Directory, Store, App) {
    let (home, mut app) = seeded_app(
        name,
        &["photos", "music", "work"],
        &[("note.txt", b"x"), ("music/song.ogg", b"la")],
    );
    app.resized(1000, 800);
    let store = Store::at(home.join(".state/pinned.json"));
    app.remember_pinned_in(&store);
    finish(&mut app);
    (home, store, app)
}

/// Do what the window asked about its pins, as its worker would.
fn finish(app: &mut App) {
    loop {
        let (asks, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut app.requests)
            .into_iter()
            .partition(|request| matches!(request, Request::Pinned(_)));
        app.requests = rest;
        if asks.is_empty() {
            return;
        }
        for ask in asks {
            let Request::Pinned(ask) = ask else {
                unreachable!();
            };
            for found in crate::pinned::perform_now(ask) {
                app.worker_event(crate::worker::Event::Pinned(found));
            }
        }
    }
}

fn names(app: &App) -> Vec<String> {
    app.pins().iter().map(Pin::name).collect()
}

#[track_caller]
fn pin(app: &mut App, path: &Path) -> Id {
    app.pin_folder(path.to_path_buf());
    finish(app);
    app.pin_to(path).expect("it is pinned").id
}

#[track_caller]
fn row(app: &App, id: Id) -> Rect {
    app.layout_now()
        .sidebar
        .pinned
        .iter()
        .find(|row| row.id == id)
        .expect("a row for the pin")
        .area
}

#[track_caller]
fn pin_menu(app: &mut App, id: Id) {
    let area = row(app, id);
    app.hover_rect(area);
    assert!(app.secondary_press(), "a pinned folder has a menu");
}

fn offered(app: &App, action: ContextMenuAction) -> Option<bool> {
    app.menu()
        .iter()
        .filter_map(crate::menu::Row::item)
        .find(|item| item.action == action)
        .map(|item| item.enabled)
}

#[test]
fn a_folder_is_pinned_from_its_menu_opened_from_the_sidebar_and_let_go_of_again() {
    let (home, store, mut app) = window("pin-menu");
    assert!(app.layout_now().sidebar.pinned_heading.is_empty());
    let network = app.layout_now().sidebar.network_heading;

    app.open_entry_menu("note.txt");
    assert_eq!(offered(&app, ContextMenuAction::Pin), None, "only folders");
    app.open_entry_menu("photos");
    assert_eq!(offered(&app, ContextMenuAction::Unpin), None);
    app.press_menu_row(ContextMenuAction::Pin);
    finish(&mut app);
    assert_eq!(names(&app), ["photos"]);
    assert_eq!(store.recall().unwrap()[0].path, home.join("photos"));

    let sidebar = app.layout_now().sidebar;
    assert!(sidebar.pinned_heading.y >= sidebar.folders.as_ref().unwrap().view.bottom());
    assert_eq!(
        sidebar.network_heading.y,
        network.y + sidebar.pinned_heading.height + sidebar.pinned[0].area.height
    );
    let id = app.pins()[0].id;
    let area = row(&app, id);
    let node = payload_at(&app, area).nodes.pop().unwrap();
    assert_eq!((node.label.as_str(), node.role), ("photos", "list-item"));
    app.click_rect(area, 100);
    app.finish_fixture_checks();
    app.finish_fixture_listing();
    assert_eq!(app.directory, home.join("photos"));
    let pixels = render_pixels(&app, true);
    assert!(carries_colour(
        &pixels,
        &app,
        area,
        app.folder_style().chosen
    ));
    let inventory = crate::inspect::inventory(&app, 5000);
    let described = inventory
        .nodes
        .iter()
        .find(|node| node.label == "photos" && node.role == "list-item")
        .expect("the pin is in the inventory");
    assert_eq!(described.interaction.selected, Some(true));

    // The folder stands open, so its own empty space offers no second pin.
    assert!(!app
        .context_menu_rows(MenuAbout::Directory)
        .contains(&ContextMenuAction::PinHere));
    app.go(&home.path);
    app.finish_fixture_checks();
    app.finish_fixture_listing();
    app.open_entry_menu("photos");
    assert_eq!(offered(&app, ContextMenuAction::Pin), None);
    app.press_menu_row(ContextMenuAction::Unpin);
    finish(&mut app);
    assert!(app.pins().is_empty());
    assert_eq!(app.layout_now().sidebar.network_heading, network);
    assert!(home.join("photos").is_dir());
}

#[test]
fn the_open_folder_is_pinned_from_its_empty_space_and_from_actions_but_trash_never() {
    let (home, _store, mut app) = window("pin-here");
    for about in [MenuAbout::Directory, MenuAbout::Selection] {
        assert!(app
            .context_menu_rows(about)
            .contains(&ContextMenuAction::PinHere));
    }
    app.press_char(crate::test_helpers::alt(), "a");
    app.press_menu_row(ContextMenuAction::PinHere);
    finish(&mut app);
    assert_eq!(app.pins()[0].path, home.path);
    app.unpin_folder(&home.path);
    finish(&mut app);

    let managed =
        PathBuf::from(crate::network_locations_protocol::SESSION_FILESYSTEMS_DIRECTORY).join("a");
    for unfit in [
        Path::new(crate::trash::VIEW),
        &managed,
        Path::new("remote://a/b"),
    ] {
        assert!(!app.can_pin(unfit), "{}", unfit.display());
    }
    app.go(Path::new(crate::trash::VIEW));
    assert!(!app
        .context_menu_rows(MenuAbout::Selection)
        .contains(&ContextMenuAction::PinHere));

    // A browser that keeps none offers none.
    let bare = fixture_app(&home.path);
    assert!(!bare
        .context_menu_rows(MenuAbout::Directory)
        .contains(&ContextMenuAction::PinHere));
}

#[test]
fn a_pin_s_own_menu_renames_orders_copies_and_opens_without_touching_the_folder() {
    let (home, store, mut app) = window("pin-row-menu");
    let [photos, music, work] =
        ["photos", "music", "work"].map(|name| pin(&mut app, &home.join(name)));
    pin_menu(&mut app, photos);
    assert_eq!(offered(&app, ContextMenuAction::MovePinUp), Some(false));
    let pixels = render_pixels(&app, true);
    drop(pixels);
    app.press_menu_row(ContextMenuAction::MovePinDown);
    finish(&mut app);
    assert_eq!(names(&app), ["music", "photos", "work"]);
    pin_menu(&mut app, work);
    assert_eq!(offered(&app, ContextMenuAction::MovePinDown), Some(false));
    app.press_menu_row(ContextMenuAction::MovePinUp);
    finish(&mut app);
    assert_eq!(names(&app), ["music", "work", "photos"]);

    pin_menu(&mut app, photos);
    app.press_menu_row(ContextMenuAction::Rename);
    assert_eq!(
        app.dialog.as_ref().map(|dialog| &dialog.kind),
        Some(&DialogKind::PinLabel { id: photos })
    );
    let _ = render_pixels(&app, true);
    app.type_text("Holidays");
    app.press_key(Key::Enter);
    finish(&mut app);
    assert!(app.dialog.is_none());
    assert_eq!(names(&app), ["music", "work", "Holidays"]);
    assert_eq!(store.recall().unwrap()[2].path, home.join("photos"));
    assert!(home.join("photos").is_dir(), "the folder keeps its name");

    pin_menu(&mut app, music);
    app.press_menu_row(ContextMenuAction::CopyPath);
    assert_eq!(
        app.copied_paths.take(),
        Some(home.join("music").display().to_string())
    );
    pin_menu(&mut app, music);
    app.press_menu_row(ContextMenuAction::OpenInNewTab);
    let area = row(&app, photos);
    app.hover_rect(area);
    assert!(app.middle_press(), "so does the middle button");
    assert_eq!(
        app.tab_directories()[1..],
        [home.join("photos").as_path(), &home.join("music")]
    );
    assert_eq!(app.shown_tab(), 0);

    pin_menu(&mut app, photos);
    app.press_menu_row(ContextMenuAction::Unpin);
    finish(&mut app);
    assert_eq!(names(&app), ["music", "work"]);
}

#[test]
fn a_folder_that_is_gone_stays_pinned_dimmed_and_says_why_it_does_not_open() {
    let (home, store, mut app) = window("pin-offline");
    let id = pin(&mut app, &home.join("work"));
    let there = render_pixels(&app, false);
    let area = row(&app, id);
    std::fs::rename(home.join("work"), home.join("elsewhere")).unwrap();
    app.refresh_pinned();
    finish(&mut app);
    assert_eq!(names(&app), ["work"]);
    assert!(!app.pin_available(&app.pins()[0]));
    assert_eq!(
        store.recall().unwrap().len(),
        1,
        "never let go of by itself"
    );
    let gone = render_pixels(&app, true);
    let words = app.layout_now().sidebar.pinned[0].label;
    assert_ne!(
        crate::test_helpers::pixel_patch(&there, &app, words),
        crate::test_helpers::pixel_patch(&gone, &app, words)
    );
    assert!(payload_at(&app, area)
        .nodes
        .last()
        .unwrap()
        .label
        .contains(ui::text("Unavailable")));

    let before = app.directory.clone();
    app.click_rect(area, 100);
    app.finish_fixture_checks();
    assert_eq!(app.directory, before);
    let _ = render_pixels(&app, true);
    let said = crate::paint::status_message(&app);
    assert!(said.text.contains("work"), "{}", said.text);
    assert_eq!(said.text, ui::format("pinned.missing", &[("name", "work")]));
    assert_eq!(
        app.folder_tree.selected().map(|(role, _)| *role),
        Some(places::HOME),
        "the sidebar still marks where this is"
    );
    // Any other reason is told with it.
    let path = home.join("work");
    assert!(app.pin_could_not_open(&path, Some("Permission denied")));
    assert!(crate::paint::status_message(&app)
        .text
        .ends_with("Permission denied"));
    app.notice.clear();
    app.hover_rect(area);
    assert!(app.middle_press());
    assert_eq!(app.tab_count(), 1);
    assert!(crate::paint::status_message(&app).text.contains("work"));
    pin_menu(&mut app, id);
    assert_eq!(offered(&app, ContextMenuAction::OpenInNewTab), Some(false));
    assert_eq!(offered(&app, ContextMenuAction::OpenTerminal), Some(false));
    assert_eq!(offered(&app, ContextMenuAction::Unpin), Some(true));
    app.press_key(Key::Escape);

    // Back again, it opens even before anybody looked for it.
    std::fs::rename(home.join("elsewhere"), home.join("work")).unwrap();
    app.click_rect(area, 5_000);
    app.finish_fixture_checks();
    assert_eq!(app.directory, home.join("work"));
    assert!(app.pin_available(&app.pins()[0]));
}

#[test]
fn what_another_window_pins_waits_while_the_sidebar_is_in_use() {
    let (home, store, mut app) = window("pin-sync");
    let first = pin(&mut app, &home.join("photos"));
    let area = row(&app, first);
    app.hover_rect(area);
    app.press();

    let mut other = fixture_app(&home.path);
    other.remember_pinned_in(&Store::at(store.path()));
    finish(&mut other);
    assert_eq!(names(&other), ["photos"]);
    pin(&mut other, &home.join("music"));
    let second = other.pins()[1].id;
    other.change_pins(Change::Move {
        id: second,
        up: true,
    });
    finish(&mut other);
    assert_eq!(names(&other), ["music", "photos"]);

    app.refresh_pinned();
    finish(&mut app);
    assert_eq!(row(&app, first), area, "nothing moves under the press");
    app.release(100);
    app.finish_fixture_checks();
    assert_eq!(app.directory, home.join("photos"), "what was pressed");
    assert_eq!(names(&app), ["photos"]);
    let body = app.layout_now().list.body;
    app.hover_rect(body);
    assert_eq!(names(&app), ["music", "photos"]);

    // What the person does here shows at once, the pointer where it is.
    app.hover_rect(row(&app, first));
    app.change_pins(Change::Unpin { id: first });
    finish(&mut app);
    assert_eq!(names(&app), ["music"]);
}

fn drop_at(app: &mut App, x: i32, y: i32, paths: Vec<PathBuf>) -> Option<bool> {
    app.drag_moved(f64::from(x), f64::from(y));
    assert!(app.drop_began());
    app.drag_left();
    let preparation = app.drop_preparation().expect("a drop");
    let prepared = preparation.prepare(paths).expect("memory");
    let taken = app.adopt_prepared_drop(prepared).ok().map(|owner| {
        let (settled, success) = app.take_drop_receipt().expect("settled at once");
        assert_eq!(settled, owner);
        success
    });
    finish(app);
    taken
}

#[test]
fn a_folder_carried_to_the_section_is_pinned_where_the_line_shows_and_stays_where_it_lies() {
    let (home, _store, mut app) = window("pin-drop");
    let list = app.layout_now().list.body;
    assert!(!app.pinned_section());
    // The empty section stands from the moment something is carried in.
    assert!(app.drag_moved(f64::from(list.x + 5), f64::from(list.y + 5)));
    let hint = app.layout_now().sidebar.pinned_hint;
    assert!(!hint.is_empty());
    app.drag_moved(f64::from(hint.centre_x()), f64::from(hint.centre_y()));
    assert!(app.drop_target().unwrap().pins());
    assert!(!app.drop_preparation().is_some_and(|drop| drop.inline()));
    assert_eq!(
        crate::paint::status_message(&app).text,
        ui::text("pinned.drop")
    );
    let _ = render_pixels(&app, true);
    assert!(app.drag_left());
    assert!(!app.pinned_section(), "and goes with it");

    app.drag_moved(f64::from(list.x + 5), f64::from(list.y + 5));
    let taken = drop_at(
        &mut app,
        hint.centre_x(),
        hint.centre_y(),
        vec![
            home.join("photos"),
            home.join("note.txt"),
            home.join("work"),
        ],
    );
    assert_eq!(taken, Some(true));
    assert_eq!(names(&app), ["photos", "work"], "the file is left out");
    assert!(home.join("photos").is_dir() && home.join("note.txt").is_file());
    assert!(!app.foreground_pending(), "no file work was asked for");

    // Between the two, a line says where.
    let second = app.pins()[1].id;
    let area = row(&app, second);
    app.drag_moved(f64::from(area.centre_x()), f64::from(area.y + 1));
    assert_eq!(
        app.drop_target().unwrap().mark,
        Some(Target::PinnedGap(Some(second)))
    );
    let pixels = render_pixels(&app, true);
    let line = Rect::new(area.x, area.y - 2, area.width, 4);
    assert!(carries_colour(
        &pixels,
        &app,
        line,
        crate::theme::drop_edge()
    ));
    drop_at(
        &mut app,
        area.centre_x(),
        area.y + 1,
        vec![home.join("music")],
    );
    assert_eq!(names(&app), ["photos", "music", "work"]);

    let last = row(&app, app.pins()[2].id);
    let taken = drop_at(
        &mut app,
        last.centre_x(),
        last.bottom() - 1,
        vec![home.join("note.txt")],
    );
    assert_eq!(taken, None);
    assert_eq!(
        crate::paint::status_message(&app).text,
        ui::text("pinned.only_folders")
    );
    assert_eq!(names(&app).len(), 3);
}

#[test]
fn files_dropped_on_a_pinned_folder_go_into_it() {
    let (home, _store, mut app) = window("pin-drop-into");
    let id = pin(&mut app, &home.join("photos"));
    let area = row(&app, id);
    for (action, moving) in [(DropAction::Move, true), (DropAction::Copy, false)] {
        app.drag_action(action);
        app.drag_moved(f64::from(area.centre_x()), f64::from(area.centre_y()));
        let target = app.drop_target().expect("the folder").clone();
        assert_eq!(target.mark, Some(Target::Pinned(id)));
        assert_eq!(
            (target.into, target.name),
            (home.join("photos"), "photos".into())
        );
        let pixels = render_pixels(&app, true);
        assert!(carries_colour(
            &pixels,
            &app,
            area,
            crate::theme::drop_target()
        ));
        assert!(app.drop_began());
        let prepared = app
            .drop_preparation()
            .unwrap()
            .prepare(vec![home.join("note.txt")])
            .unwrap();
        assert!(app.adopt_prepared_drop(prepared).is_ok());
        let asked = app.take_admitted_file_request();
        let into = home.join("photos");
        let from = vec![home.join("note.txt")];
        assert_eq!(
            asked,
            if moving {
                Request::MoveMany { from, into }
            } else {
                Request::CopyMany { from, into }
            }
        );
        app = window("pin-drop-into-again").2;
        app.remember_pinned_in(&Store::at(home.join(".state/pinned.json")));
        finish(&mut app);
    }

    // Carrying a file alone out of this window leaves no gap to miss the row
    // by, and one that is gone takes nothing.
    let note = app.row_rect(app.row_index_of("note.txt"));
    app.pointer_moved(f64::from(note.x + 40), f64::from(note.centre_y()));
    app.press();
    app.pointer_moved(f64::from(note.x + 140), f64::from(note.centre_y()));
    let area = row(&app, id);
    app.drag_moved(f64::from(area.centre_x()), f64::from(area.y + 1));
    assert_eq!(
        app.drop_target().and_then(|target| target.mark),
        Some(Target::Pinned(id))
    );
    std::fs::remove_dir(home.join("photos")).unwrap();
    app.look_for_pins();
    finish(&mut app);
    app.drag_moved(f64::from(area.centre_x()), f64::from(area.centre_y()));
    assert_eq!(app.drop_target(), None);
    app.drag_left();
    app.drag_ended();
    app.drag_moved(f64::from(area.centre_x()), f64::from(area.y + 1));
    assert!(
        app.drop_target().unwrap().pins(),
        "a folder still can be pinned there"
    );
}

#[test]
fn the_keys_walk_from_the_places_to_the_pins_and_open_a_pin_s_menu() {
    let (home, _store, mut app) = window("pin-keys");
    let [photos, music] = ["photos", "music"].map(|name| pin(&mut app, &home.join(name)));
    app.click_rect(row(&app, photos), 100);
    app.finish_fixture_checks();
    app.finish_fixture_listing();
    assert!(app.pin_has_keys(photos));
    app.press_key(Key::Down);
    assert!(app.pin_has_keys(music));
    let _ = render_pixels(&app, true);
    assert!(app.press_key(Key::Menu));
    assert_eq!(app.sidebar_menu_name(), Some("music"));
    while app.menu_choice() != Some(ContextMenuAction::MovePinUp) {
        app.press_key(Key::Down);
    }
    app.press_key(Key::Enter);
    finish(&mut app);
    assert_eq!(names(&app), ["music", "photos"]);
    assert!(
        app.pin_has_keys(music),
        "the keys stay on the pin they moved"
    );
    app.press_key(Key::Enter);
    app.finish_fixture_checks();
    app.finish_fixture_listing();
    assert_eq!(app.directory, home.join("music"));

    // Up from the first is the folders above, and down again comes back.
    app.press_key(Key::Up);
    assert!(app.folder_keys && !app.pin_has_keys(music));
    app.press_key(Key::End);
    app.press_key(Key::Down);
    assert!(app.pin_has_keys(music));
    app.press_key(Key::F2);
    assert_eq!(
        app.dialog.as_ref().map(|dialog| &dialog.kind),
        Some(&DialogKind::PinLabel { id: music })
    );
    app.press_key(Key::Escape);
    assert!(app.dialog.is_none() && app.pin_has_keys(music));
    app.press_key(Key::Escape);
    assert!(!app.pin_has_keys(music));
}

#[test]
fn a_file_question_shows_opens_and_pins_the_same_folders() {
    let (home, store, mut app) = window("pin-chooser");
    let id = pin(&mut app, &home.join("photos"));
    let mut chooser = new_chooser(crate::chooser::Purpose::Open, &home.path);
    chooser.browser.remember_pinned_in(&store);
    finish(&mut chooser.browser);
    chooser.lay_out(Rect::new(0, 0, 1000, 800));
    let area = row(&chooser.browser, id);
    chooser.pointer_moved(Some((area.centre_x(), area.centre_y())));
    assert!(chooser.middle_press());
    assert_eq!(chooser.browser.tab_count(), 2);
    let area = row(&chooser.browser, id);
    chooser.click_rect(area, 100);
    chooser.browser.finish_fixture_checks();
    assert_eq!(chooser.browser.directory, home.join("photos"));
    let directory = chooser.browser.directory.clone();
    assert!(!chooser.browser.can_pin(&directory), "pinned already");
    pin(&mut chooser.browser, &home.join("music"));
    let mut bytes = vec![0_u8; 1000 * 800 * 4];
    let mut canvas = crate::canvas::Canvas::new(&mut bytes, 1000, 800, 1);
    crate::chooser::paint::frame(&mut canvas, &chooser);
    crate::frame_png::keep(&bytes, 1000, 800, 1);
    assert_eq!(names(&chooser.browser), ["photos", "music"]);
    app.refresh_pinned();
    finish(&mut app);
    assert_eq!(names(&app), ["photos", "music"]);
}

#[test]
fn the_headings_that_open_something_light_up_under_the_pointer() {
    let (_home, _store, mut app) = window("pin-headings");
    let lit = |app: &mut App, area: Rect| {
        app.pointer_left();
        let rest = render_pixels(app, false);
        app.hover_rect(area);
        let over = render_pixels(app, true);
        let patch = |pixels: &[u32]| crate::test_helpers::pixel_patch(pixels, app, area);
        patch(&rest) != patch(&over)
    };
    let sidebar = app.layout_now().sidebar;
    assert!(lit(&mut app, sidebar.network_heading));
    assert!(lit(&mut app, sidebar.network_add));
    assert!(!lit(&mut app, sidebar.places_heading));
    assert!(
        !lit(&mut app, sidebar.volumes_heading),
        "nothing to open before the device service has answered"
    );
    app.removable_read(Ok(crate::test_support::device_service_reply(&[])));
    let heading = app.layout_now().sidebar.volumes_heading;
    assert!(lit(&mut app, heading));
}

#[test]
fn a_missing_document_says_nothing_and_a_damaged_one_says_so() {
    let home = Directory::new("pin-damaged");
    home.write("pinned.json", "damaged");
    let mut app = fixture_app(&home.path);
    app.notice.clear();
    app.remember_pinned_in(&Store::at(home.join("none.json")));
    assert_ne!(
        crate::paint::status_message(&app).text,
        ui::text("pinned.unreadable")
    );
    app.remember_pinned_in(&Store::at(home.join("pinned.json")));
    assert!(crate::paint::status_message(&app)
        .text
        .starts_with(ui::text("pinned.unreadable")));
}

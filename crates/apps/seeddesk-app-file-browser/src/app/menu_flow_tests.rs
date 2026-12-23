use super::*;
use crate::app::tests::device_model;
use crate::network_locations_protocol::State;
use crate::test_helpers::{
    connection, fixture_app, plain, rect_centre, render_pixels, sample_app, seeded_app, shift,
    Directory,
};
use ContextMenuAction as Row;

fn enabled(app: &App, action: Row) -> bool {
    app.menu()
        .iter()
        .filter_map(crate::menu::Row::item)
        .find(|item| item.action == action)
        .unwrap_or_else(|| panic!("{action:?} is not offered"))
        .enabled
}

fn label(app: &App, action: Row) -> String {
    app.menu()
        .iter()
        .filter_map(crate::menu::Row::item)
        .find(|item| item.action == action)
        .expect("the row")
        .label
        .clone()
}

#[track_caller]
fn press_beside_the_rows(app: &mut App) {
    let body = layout::compute(app).list.body;
    app.pointer_moved(f64::from(body.right() - 12), f64::from(body.bottom() - 12));
    assert!(app.secondary_press());
}

#[track_caller]
fn press_second(app: &mut App, area: Rect) -> bool {
    app.hover_rect(area);
    app.secondary_press()
}

#[track_caller]
fn sidebar_row(app: &App, name: &str) -> Rect {
    let layout = layout::compute(app);
    let index = app
        .places
        .iter()
        .position(|place| place.name == name)
        .unwrap_or_else(|| panic!("no place called {name}"));
    layout.sidebar.places[index]
}

#[test]
fn a_menu_cuts_and_copies_the_choice_and_pastes_into_the_folder_it_was_opened_over() {
    let (home, mut app) = sample_app("menu-clipboard");
    for (row, cut) in [(Row::Copy, false), (Row::Cut, true)] {
        app.open_entry_menu("notes.txt");
        app.press_menu_row(row);
        assert!(app.context_menu.is_none());
        let (wanted, cleanup) = app.take_menu_clipboard().expect("files for the clipboard");
        assert_eq!(
            wanted,
            WindowClipboard::Files(Clip {
                paths: vec![home.join("notes.txt")],
                cut,
            })
        );
        assert!(cleanup.is_some(), "the files come with their cleanup");
        assert!(app.take_menu_clipboard().is_none(), "asked once");
    }

    press_beside_the_rows(&mut app);
    app.press_menu_row(Row::Paste);
    let (wanted, cleanup) = app.take_menu_clipboard().expect("files are wanted");
    assert_eq!(wanted, WindowClipboard::WantedFiles);
    assert!(cleanup.is_none());
    let copied = Clip {
        paths: vec![home.join("Bilder")],
        cut: false,
    };
    assert!(app.paste_files_from_window(copied));
    assert_eq!(
        app.take_admitted_file_request(),
        Request::Copy {
            from: home.join("Bilder"),
            into: home.path.clone(),
        }
    );
}

#[test]
fn the_archive_row_names_what_it_does_to_the_entry_and_does_it() {
    let (_home, mut app) = sample_app("menu-archive");
    app.open_entry_menu("archive.tar");
    assert_eq!(label(&app, Row::Archive), "Extract");
    app.press_menu_row(Row::Archive);
    assert!(matches!(
        app.dialog.as_ref().map(|dialog| &dialog.kind),
        Some(DialogKind::ExtractArchive { .. })
    ));
    app.cancel_dialog();

    app.open_entry_menu("notes.txt");
    assert_eq!(label(&app, Row::Archive), "Compress");
    app.press_menu_row(Row::Archive);
    assert!(matches!(
        app.dialog.as_ref().map(|dialog| &dialog.kind),
        Some(DialogKind::CreateArchive { .. })
    ));
}

#[test]
fn actions_grey_what_needs_a_choice_or_an_idle_window() {
    let (_home, mut app) = sample_app("menu-greyed");
    app.clear_selection();
    app.activate(Target::Actions, false);
    for row in [
        Row::Cut,
        Row::Copy,
        Row::Archive,
        Row::Rename,
        Row::CopyPath,
        Row::OpenWith,
    ] {
        assert!(!enabled(&app, row), "{row:?} with nothing chosen");
    }
    assert!(enabled(&app, Row::Paste));
    assert!(!app.menu_rows().contains(&Row::OpenInNewTab));
    app.context_menu = None;

    let file = app.row_index_of("notes.txt");
    app.select(file);
    app.busy = Some("Working".into());
    app.context_menu = Some(ContextMenu {
        about: MenuAbout::Selection,
        at: (0, 0),
        selected: None,
    });
    for row in [Row::Cut, Row::Paste, Row::Archive, Row::Rename] {
        assert!(!enabled(&app, row), "{row:?} while something runs");
    }
    assert!(enabled(&app, Row::Copy), "copying changes nothing here");
}

#[test]
fn actions_offer_for_one_folder_or_picture_what_its_own_menu_does() {
    let (home, mut app) = seeded_app("menu-parity", &["folder"], &[("sky.png", b"png")]);
    let folder = app.row_index_of("folder");
    app.select(folder);
    app.activate(Target::Actions, false);
    app.activate(Target::ContextMenu(Row::OpenInNewTab), false);
    assert_eq!(app.tab_directories()[1], home.join("folder"));

    let picture = app.row_index_of("sky.png");
    app.select(picture);
    app.activate(Target::Actions, false);
    let rows = app.menu_rows();
    for row in [
        Row::OpenWith,
        Row::SetBackground,
        Row::Rename,
        Row::CopyPath,
    ] {
        assert!(rows.contains(&row) && enabled(&app, row), "{row:?}");
    }
    app.activate(Target::ContextMenu(Row::Rename), false);
    assert!(app.renaming());
}

#[test]
fn the_menu_key_opens_the_choices_menu_beside_it_and_the_folders_with_nothing_chosen() {
    assert_eq!(
        crate::keys::pressed(0xffc7, None, shift()),
        Some((Key::Menu, None)),
        "Shift+F10 is the Menu key"
    );
    let (_home, mut app) = sample_app("menu-key");
    let file = app.row_index_of("notes.txt");
    app.select(file);
    for modifiers in [plain(), shift()] {
        assert!(app.press_key_mod(Key::Menu, modifiers));
        let menu = app.context_menu.expect("the entry's menu");
        assert_eq!(menu.about, MenuAbout::Entry(file));
        assert_eq!(app.menu_choice(), Some(Row::Open), "the first row is lit");
        let layout = app.layout_now();
        let panel = layout.context_menu.unwrap().placed.panel;
        assert_eq!(panel.intersect(layout.window), panel);
        assert!(app.press_key_mod(Key::Menu, modifiers));
        assert!(app.context_menu.is_none(), "the same key puts it away");
    }

    app.clear_selection();
    assert!(app.press_key(Key::Menu));
    assert_eq!(
        app.context_menu.map(|menu| menu.about),
        Some(MenuAbout::Directory)
    );
    assert!(app.press_key(Key::Escape));

    app.focus = Focus::Filter;
    app.press_key(Key::Menu);
    assert!(app.context_menu.is_none(), "a field keeps its own keys");
}

#[test]
fn the_menu_key_keeps_several_chosen_entries_and_brings_them_into_view() {
    let files: Vec<_> = (0..60).map(|index| format!("item-{index:02}")).collect();
    let files: Vec<(&str, &[u8])> = files
        .iter()
        .map(|name| (name.as_str(), b"x".as_slice()))
        .collect();
    let (_home, mut app) = seeded_app("menu-key-many", &[], &files);
    app.resized(720, 400);
    app.select(50);
    app.toggle_selection(51);
    app.scroll.reset();
    assert!(app.press_key(Key::Menu));
    assert_eq!(
        app.context_menu.map(|menu| menu.about),
        Some(MenuAbout::Entry(51))
    );
    assert_eq!(app.selection_count(), 2);
    assert!(layout::table(&app).drawn().contains(&51));
}

#[test]
fn a_menu_taller_than_its_window_scrolls_to_every_row() {
    let (_home, mut app) = sample_app("menu-tall");
    app.resized(480, 320);
    app.select(0);
    app.activate(Target::Actions, false);
    let shown = |app: &App, action: Row| {
        app.layout_now()
            .context_menu
            .unwrap()
            .choices()
            .into_iter()
            .find(|(_, row, _)| *row == action)
            .is_some_and(|(area, _, _)| !area.is_empty())
    };
    assert!(!shown(&app, Row::Properties));
    assert!(app.press_key(Key::Up), "up from nothing goes to the end");
    assert_eq!(app.menu_choice(), Some(Row::Properties));
    assert!(shown(&app, Row::Properties), "the keys bring it along");
    let _ = render_pixels(&app, true);

    let list = app.scroll;
    let panel = app.layout_now().context_menu.unwrap().placed.panel;
    app.hover_rect(panel);
    app.reset_wheel_routing();
    for _ in 0..20 {
        app.scroll_wheel(crate::scroll_view::Wheel::notches(-1));
    }
    assert!(!shown(&app, Row::Properties));
    assert_eq!(
        app.scroll.offset(),
        list.offset(),
        "the list behind stays put"
    );

    // The bar is held and let go of without choosing a row.
    let bar = app.layout_now().context_menu.unwrap().placed.bar.track;
    app.pointer_moved(f64::from(bar.centre_x()), f64::from(bar.bottom() - 1));
    assert!(app.press());
    assert!(app.release(1));
    assert!(app.context_menu.is_some());
    assert!(shown(&app, Row::Properties));
}

/// The window draws its command toolbar over whatever the browser painted, so
/// a menu reaching up to it would lose the rows that stand there.
#[test]
fn no_menu_reaches_up_over_the_toolbar() {
    let (_home, mut app) = sample_app("menu-below-toolbar");
    app.resized(1000, 610);
    app.select(0);
    app.activate(Target::Actions, false);
    let below = |app: &App| {
        let layout = app.layout_now();
        let toolbar = layout.toolbar.area;
        let menu = layout.context_menu.expect("a menu");
        assert!(menu.placed.bar.track.height > 0, "taller than its room");
        assert!(menu.placed.panel.y >= toolbar.bottom());
        assert!(menu.placed.panel.bottom() <= layout.window.bottom());
        let first = menu.choices()[0].0;
        assert!(!first.is_empty() && first.y >= toolbar.bottom());
        let button = layout.toolbar.rect(Target::Actions);
        assert!(
            !menu
                .placed
                .holds(f64::from(button.centre_x()), f64::from(button.centre_y())),
            "the button that opened the menu can close it"
        );
    };
    below(&app);

    // The same holds beside a press low in the list.
    app.context_menu = None;
    app.resized(1000, 420);
    let row = app.layout_now().list.rows[0].0;
    app.hover_rect(row);
    assert!(app.secondary_press());
    below(&app);

    // A file question stands anywhere in its window, with its own toolbar.
    app.context_menu = None;
    app.placed_in(Rect::new(40, 70, 900, 420));
    app.activate(Target::Actions, false);
    below(&app);
}

#[test]
fn a_place_and_a_folder_below_it_offer_a_tab_a_terminal_and_their_path() {
    let (home, mut app) = sample_app("menu-place");
    let chosen = app.row_index_of("notes.txt");
    app.select(chosen);
    let place = sidebar_row(&app, "Home");
    let rows = [Row::OpenInNewTab, Row::OpenTerminal, Row::CopyPath];
    assert!(press_second(&mut app, place));
    assert_eq!(app.menu_rows(), rows);
    assert!(app.is_selected(chosen), "the list keeps its choice");
    let menu = app.layout_now().context_menu.unwrap();
    let named = crate::inspect::payload(
        &app,
        f64::from(menu.placed.panel.x + 1),
        f64::from(menu.placed.panel.centre_y()),
    )
    .unwrap();
    assert!(named.nodes.iter().any(|node| node.label == "Menu for Home"));
    app.press_menu_row(Row::CopyPath);
    assert_eq!(
        app.take_copied_paths(),
        Some(WindowClipboard::Offer(home.path.display().to_string()))
    );

    assert!(press_second(&mut app, place));
    app.press_menu_row(Row::OpenInNewTab);
    assert_eq!(app.tab_count(), 2);
    assert_eq!(app.shown_tab(), 0);

    let place = sidebar_row(&app, "Home");
    assert!(press_second(&mut app, place));
    app.take_requests();
    app.press_menu_row(Row::OpenTerminal);
    assert_eq!(
        app.take_requests(),
        [Request::OpenSeedTerm {
            directory: home.path.clone()
        }]
    );
}

#[test]
fn an_expanded_folder_offers_its_menu_to_the_pointer_and_to_the_keys() {
    let (home, mut app) = sample_app("menu-tree-folder");
    let root = (places::HOME, home.path.clone());
    let event = app.folder_tree.toggle(&root);
    app.folder_event(event);
    let (request, path) = app.take_tree_list_request();
    app.directory_listed(request, path.clone(), files::list(&path));
    let below = (places::HOME, home.join("Bilder"));
    app.folder_tree.select(&below);
    app.folder_keys = true;

    assert!(app.press_key(Key::Menu));
    assert_eq!(
        app.context_menu.map(|menu| menu.about),
        Some(MenuAbout::Sidebar)
    );
    app.press_menu_row(Row::CopyPath);
    let expected = Some(WindowClipboard::Offer(
        home.join("Bilder").display().to_string(),
    ));
    assert_eq!(app.take_copied_paths(), expected);

    let layout = app.layout_now();
    let row = layout
        .sidebar
        .folders
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .find(|row| row.id == below)
        .unwrap()
        .visible;
    assert!(press_second(&mut app, row));
    app.press_menu_row(Row::CopyPath);
    assert_eq!(app.take_copied_paths(), expected);
}

#[test]
fn only_a_mounted_volume_and_a_connected_location_have_a_menu() {
    let (_home, mut app) = sample_app("menu-volume");
    app.resized(900, 900);
    app.deliver_removable(device_model());
    let located = |name: &str, state| crate::network_locations_protocol::Connection {
        local_path: PathBuf::from(format!("/run/seeddesk-filesystems/1/{name}")),
        ..connection(format!("{name:0>32}"), name, state)
    };
    app.deliver_network_settled(vec![
        located("server", State::Connected),
        located("away", State::Disconnected),
    ]);
    let volume = |app: &App, title: &str| {
        let index = app.volumes.iter().position(|row| row.title == title);
        app.layout_now().sidebar.volumes[index.unwrap()].title
    };
    let stick = volume(&app, "STICK");
    assert!(press_second(&mut app, stick));
    assert_eq!(
        app.menu_rows(),
        [Row::OpenInNewTab, Row::OpenTerminal, Row::CopyPath]
    );
    app.press_menu_row(Row::CopyPath);
    assert_eq!(
        app.take_copied_paths(),
        Some(WindowClipboard::Offer("/media/seedtest/STICK".into()))
    );
    let locked = volume(&app, "SECRET");
    press_second(&mut app, locked);
    assert!(app.context_menu.is_none(), "nothing is mounted there");

    let rows = app.layout_now().sidebar.network;
    assert!(press_second(&mut app, rows[0].title));
    app.press_menu_row(Row::OpenInNewTab);
    assert_eq!(
        app.tab_directories()[1],
        Path::new("/run/seeddesk-filesystems/1/server")
    );
    let rows = app.layout_now().sidebar.network;
    press_second(&mut app, rows[1].title);
    assert!(app.context_menu.is_none());
}

#[test]
fn emptying_trash_from_the_sidebar_shows_it_first_and_asks_only_then() {
    let fixture = crate::trash::tests::Fixture::new("menu-empty-trash");
    let source = fixture.root.join("old");
    seeddesk_atomic_file::write(&source, b"kept").unwrap();
    let item = fixture.put(&source).unwrap();
    let listing = || crate::trash::Listing {
        items: vec![item.clone()],
        ..crate::trash::Listing::default()
    };
    for wander in [false, true] {
        let home = Directory::new("menu-empty-trash-window");
        let mut app = fixture_app(&home.path);
        let trash = sidebar_row(&app, "Trash");
        assert!(press_second(&mut app, trash));
        assert_eq!(app.menu_rows(), [Row::OpenInNewTab, Row::EmptyTrash]);
        app.press_menu_row(Row::EmptyTrash);
        assert!(app.in_trash());
        assert!(app.dialog.is_none(), "nothing is listed yet");
        if wander {
            // Something else done meanwhile withdraws the question.
            app.note_file_manager_input();
        }
        let request = app.pending_listing_request.unwrap();
        app.trash_listed(request, listing());
        assert_eq!(
            app.dialog.as_ref().is_some_and(|dialog| matches!(
                &dialog.kind,
                DialogKind::ConfirmPermanent { items, .. } if items.len() == 1
            )),
            !wander
        );
    }
}

#[test]
fn directories_first_is_ticked_and_turning_it_off_mixes_them_into_the_order() {
    let (_home, mut app) = seeded_app(
        "menu-directories-first",
        &["beta", "delta"],
        &[("alpha.txt", b"1"), ("gamma.txt", b"2")],
    );
    assert_eq!(app.row_names(), ["beta", "delta", "alpha.txt", "gamma.txt"]);
    let ticked = |app: &mut App| {
        app.activate(Target::Actions, false);
        app.menu()
            .iter()
            .filter_map(crate::menu::Row::item)
            .find(|item| item.action == Row::DirectoriesFirst)
            .unwrap()
            .current
    };
    assert!(ticked(&mut app));
    app.activate(Target::ContextMenu(Row::DirectoriesFirst), false);
    assert_eq!(app.row_names(), ["alpha.txt", "beta", "delta", "gamma.txt"]);
    assert!(!ticked(&mut app));
    app.activate(Target::ContextMenu(Row::DirectoriesFirst), false);
    assert_eq!(app.row_names(), ["beta", "delta", "alpha.txt", "gamma.txt"]);
}

#[test]
fn choices_are_kept_for_the_next_window_and_taking_them_up_writes_nothing() {
    let (home, mut app) = sample_app("menu-preferences");
    let file = home.join("state/preferences.json");
    let memory = crate::preferences::Memory::at(&file);
    app.remember_preferences_in(&memory);
    app.show_hidden = true;
    app.go(&home.path.clone());
    memory.finish_for_test();
    assert!(!file.exists(), "only a choice the person makes is kept");

    app.show_hidden = false;
    app.set_view(View::Grid);
    app.sort_by(Column::Size);
    app.toggle_hidden();
    app.toggle_directories_first();
    memory.finish_for_test();
    let before = std::fs::read(&file).unwrap();

    let mut next = fixture_app(&home.path);
    next.remember_preferences_in(&crate::preferences::Memory::at(&file));
    assert_eq!(next.view, View::Grid);
    assert_eq!(next.sort, Sort::new(Column::Size, false));
    assert!(next.show_hidden && !next.directories_first);
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn a_middle_press_opens_whatever_folder_the_window_names_in_a_tab_behind() {
    let (home, mut app) = sample_app("menu-middle");
    app.resized(1000, 900);
    app.deliver_removable(device_model());
    let middle = |app: &mut App, area: Rect| {
        let (x, y) = rect_centre(area);
        app.pointer_moved(x, y);
        app.middle_press()
    };
    let trash = sidebar_row(&app, "Trash");
    assert!(middle(&mut app, trash));
    assert_eq!(app.tab_directories()[1], Path::new(crate::trash::VIEW));
    let stick = app
        .volumes
        .iter()
        .position(|row| row.title == "STICK")
        .unwrap();
    let area = app.layout_now().sidebar.volumes[stick].title;
    assert!(middle(&mut app, area));
    assert_eq!(app.tab_directories()[1], Path::new("/media/seedtest/STICK"));
    let locked = app
        .volumes
        .iter()
        .position(|row| row.title == "SECRET")
        .unwrap();
    let area = app.layout_now().sidebar.volumes[locked].title;
    assert!(!middle(&mut app, area), "a locked volume has no folder yet");

    let crumbs = app.layout_now().toolbar.crumbs;
    let (area, parent, _) = crumbs[crumbs.len() - 2].clone();
    assert!(middle(&mut app, area));
    assert_eq!(app.tab_directories()[1], parent);
    assert_eq!(app.shown_tab(), 0);
    assert_eq!(app.directory, home.path, "the shown tab stays where it is");
}

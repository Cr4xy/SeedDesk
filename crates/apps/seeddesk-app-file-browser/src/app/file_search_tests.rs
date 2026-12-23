use super::*;
use crate::test_helpers::{
    control_shift, file_entry, german_preferences, new_dir_app, payload_at, plain, raw_app,
    search_batch_event, Directory, TestShellBrowser,
};
use std::os::unix::ffi::OsStringExt;

#[track_caller]
fn app() -> (Directory, App) {
    new_dir_app("search-window")
}

#[track_caller]
fn execute_listing(app: &mut App, command: crate::listing_worker::Command) {
    let replies = command.replies.clone();
    let response = crate::listing_worker::execute(&command, &|| false).unwrap();
    replies.replace(response);
    app.worker_event(crate::worker::Event::ListingReady(replies));
}

fn drive_listing(app: &mut App) {
    let mut rest = Vec::new();
    loop {
        let mut ran = false;
        for request in app.take_requests() {
            if let Request::Listing(slot) = request {
                if let Some(command) = slot.take() {
                    execute_listing(app, command);
                    ran = true;
                }
            } else {
                rest.push(request);
            }
        }
        if let Some(command) = app.listing.commands.take() {
            execute_listing(app, command);
            ran = true;
        }
        if !ran {
            break;
        }
    }
    app.requests.extend(rest);
}

#[track_caller]
fn start_live_search(app: &mut App, text: &str) -> u64 {
    app.focus_search(false);
    app.press_char(plain(), text);
    app.flush_search_debounce();
    let (generation, root) = app.take_search_start();
    assert_eq!(root, app.directory);
    generation
}

fn batch(app: &mut App, generation: u64, entries: Vec<Entry>, complete: bool, first: bool) -> bool {
    app.worker_event(search_batch_event(generation, entries, complete, first))
}

#[test]
fn typing_debounces_recursive_walk_keeps_zero_extra_chrome_and_shows_location_column() {
    let (root, mut app) = app();
    let now = std::time::Instant::now();
    app.control_time = Some(now);
    app.resized(900, 600);
    let idle_list_y = layout::compute(&app).list.area.y;
    assert_eq!(layout::compute(&app).list.active_columns, &layout::COLUMNS);

    assert!(app.key(Key::Character, Default::default(), Some("n")));
    assert!(app.dialog.is_none());
    assert_eq!(app.focus, Focus::Filter);
    assert!(app.searching());
    assert_eq!(
        layout::compute(&app).list.area.y,
        idle_list_y,
        "searching adds 0 px of extra chrome height"
    );
    assert_eq!(
        layout::compute(&app).list.active_columns,
        &layout::SEARCH_COLUMNS
    );
    assert!(
        !app.has_request(|r| matches!(r, Request::Search(Command::Start { .. }))),
        "recursive walk waits for debounce"
    );
    assert_eq!(app.status_wait(now), Some(SEARCH_DEBOUNCE));
    assert!(!app.expire_status_controls(now + SEARCH_DEBOUNCE / 2));
    assert!(app.expire_status_controls(now + SEARCH_DEBOUNCE));
    let (generation, _) = app.take_search_start();

    let direct = file_entry(&root.path, "near.txt");
    let nested = file_entry(&root.path, "one/two/nested.txt");
    assert!(batch(
        &mut app,
        generation,
        vec![direct.clone(), nested.clone()],
        true,
        true
    ));
    drive_listing(&mut app);

    assert_eq!(app.entry_location(&direct), ".");
    assert_eq!(app.entry_location(&nested), "one/two");
    assert_eq!(app.entry_display_name(&nested), "nested.txt");

    let laid = layout::compute(&app);
    let row_rect = laid.list.rows[1].0;
    let loc_cell = laid.list.table.cell(1, row_rect);
    let inspected = payload_at(&app, loc_cell);
    assert!(
        inspected.nodes.iter().any(|n| n.label == "one/two"),
        "{:?}",
        inspected.nodes
    );

    app.press_key(Key::Escape);
    assert!(!app.searching());
    assert!(app.filter.is_empty());
    assert_eq!(layout::compute(&app).list.active_columns, &layout::COLUMNS);
}

#[test]
fn streaming_batches_append_in_arrival_order_even_with_pointer_over_list() {
    let (root, mut app) = app();
    app.resized(900, 600);
    let generation = start_live_search(&mut app, "item");

    // Place pointer directly over the list body: streaming search hits must NOT
    // be hidden by hover-lock.
    let body = layout::compute(&app).list.body;
    app.hover_rect(body);

    let near = file_entry(&root.path, "z_item.txt");
    let far = file_entry(&root.path, "deep/a_item.txt");
    assert!(batch(&mut app, generation, vec![near.clone()], false, true));
    drive_listing(&mut app);
    assert_eq!(app.row_count(), 1);
    assert_eq!(app.row(0), Some(&near));

    // Second batch appends at the bottom without moving row 0 under the pointer.
    assert!(batch(&mut app, generation, vec![far.clone()], true, false));
    drive_listing(&mut app);
    assert_eq!(app.row_count(), 2);
    assert_eq!(
        app.rows().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["z_item.txt", "a_item.txt"]
    );
    assert!(!app.search_sorted());

    app.activate(Target::Heading(Column::Name), false);
    drive_listing(&mut app);
    assert!(app.search_sorted());
    assert_eq!(
        app.rows().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["a_item.txt", "z_item.txt"]
    );

    app.activate(Target::Heading(Column::Location), false);
    drive_listing(&mut app);
    assert_eq!(
        app.rows().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["z_item.txt", "a_item.txt"]
    );
}

#[test]
fn narrowing_refines_in_place_and_widening_restarts_with_new_generation() {
    let (root, mut app) = app();
    let generation = start_live_search(&mut app, "rech");

    let a = file_entry(&root.path, "sub/rechnung.txt");
    let b = file_entry(&root.path, "sub/rechner.txt");
    assert!(batch(&mut app, generation, vec![a, b], false, true));
    drive_listing(&mut app);
    assert_eq!(app.row_count(), 2);

    app.focus = Focus::Filter;
    app.press_char(plain(), "n");
    app.press_char(plain(), "u");
    drive_listing(&mut app);
    let requests = app.take_requests();
    assert!(
        requests
            .iter()
            .any(|r| matches!(r, Request::Search(Command::Refine { generation: g, .. }) if *g == generation)),
        "expected in-place Refine, got {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|r| matches!(r, Request::Search(Command::Start { .. }))),
        "narrowing must not restart the disk walk"
    );
    assert_eq!(
        app.rows().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["rechnung.txt"]
    );

    app.press_key(Key::Backspace);
    app.flush_search_debounce();
    let (newer, _) = app.take_search_start();
    assert_ne!(newer, generation);
    assert!(!batch(&mut app, generation, Vec::new(), true, false));
}

#[test]
fn enter_focuses_list_before_opening_and_space_never_types_into_search() {
    let (root, mut app) = app();
    let generation = start_live_search(&mut app, "report");
    let file = file_entry(&root.path, "docs/report.txt");
    assert!(batch(&mut app, generation, vec![file.clone()], true, true));
    drive_listing(&mut app);

    app.focus = Focus::Filter;
    app.press_key(Key::Enter);
    assert_eq!(app.focus, Focus::List);
    assert!(
        !app.has_request(|r| matches!(r, Request::Open { .. })),
        "first Enter must not open"
    );

    // Space in the list while filter is non-empty must never append " " to filter.
    let before = app.filter.text().to_owned();
    app.press_char(plain(), " ");
    assert_eq!(app.filter.text(), before);
    assert_eq!(app.focus, Focus::List);

    app.select(0);
    drive_listing(&mut app);
    app.press_key(Key::Enter);
    assert!(app.has_request(|r| matches!(r, Request::Open { path, .. } if *path == file.path)));
}

#[test]
fn actions_open_containing_back_history_empty_right_click_and_in_place_mutations_work() {
    let (root, mut app) = app();
    app.resized(900, 600);
    let generation = start_live_search(&mut app, "name");
    let relative = Path::new("sub").join(std::ffi::OsString::from_vec(b"name-\xff.txt".to_vec()));
    let entry = file_entry(&root.path, &relative);
    let exact = entry.path.clone();
    let other = file_entry(&root.path, "sub/name-two.txt");
    assert!(batch(
        &mut app,
        generation,
        vec![entry, other.clone()],
        true,
        true
    ));
    drive_listing(&mut app);

    // Right-click on empty list background during search never opens an invisible menu.
    let laid = layout::compute(&app);
    let empty_y = laid.list.body.bottom() - 4;
    app.pointer_moved(f64::from(laid.list.body.centre_x()), f64::from(empty_y));
    app.secondary_press();
    assert!(app.context_menu.is_none());

    app.hover_rect(laid.list.rows[0].0);
    app.secondary_press();
    let rows = app.menu_rows();
    assert!(rows.contains(&ContextMenuAction::Open));
    assert!(rows.contains(&ContextMenuAction::OpenContaining));
    assert!(rows.contains(&ContextMenuAction::Rename));
    assert!(rows.contains(&ContextMenuAction::Trash));
    assert!(rows.contains(&ContextMenuAction::Properties));
    app.context_menu = None;

    // Actions -> Open (MenuAbout::Selection) opens the exact raw-byte path.
    app.select(0);
    drive_listing(&mut app);
    app.activate(Target::Actions, false);
    assert!(app.menu_rows().contains(&ContextMenuAction::Open));
    app.activate(Target::ContextMenu(ContextMenuAction::Open), false);
    assert!(app.has_request(|r| matches!(r, Request::Open { path, .. } if *path == exact)));

    app.queue_visible_work();
    assert!(app.take_size_jobs().is_empty());
    assert!(!app.take_preview_jobs().is_empty());

    app.note_search_mutation(&Request::Delete {
        path: other.path.clone(),
    });
    app.apply_finished(Outcome::default());
    drive_listing(&mut app);
    assert_eq!(app.row_count(), 1);
    assert_eq!(app.row(0).unwrap().path, exact);

    app.select(0);
    drive_listing(&mut app);
    app.open_search_containing();
    assert!(!app.searching());
    assert_eq!(app.directory, exact.parent().unwrap());
    assert_eq!(app.listing_selection.as_ref(), Some(&exact));
    assert!(app.can_go_back());

    app.go_back();
    assert_eq!(app.directory, root.path);
    assert!(app.searching());
    assert_eq!(app.filter.text(), "name");
}

#[test]
fn symlink_to_directory_result_resolves_and_opens_as_directory() {
    let (root, mut app) = app();
    let real_dir = root.join("real_dir");
    std::fs::create_dir_all(&real_dir).unwrap();
    let generation = start_live_search(&mut app, "linkdir");
    let link_path = root.join("sub/linkdir");
    let mut pending_link = crate::test_helpers::entry_of(link_path.clone(), files::Kind::Other, 0);
    pending_link.link = true;
    pending_link.facts = files::Facts::Pending;
    assert!(batch(&mut app, generation, vec![pending_link], true, true));
    drive_listing(&mut app);
    app.select(0);
    drive_listing(&mut app);
    app.open_selection();

    let req = app.take_request_matching("ResolveLink", |r| match r {
        Request::ResolveLink { request, path } if path == link_path => Some(request),
        _ => None,
    });
    let mut resolved = crate::test_helpers::entry_of(link_path.clone(), files::Kind::Directory, 0);
    resolved.link = true;
    assert!(app.link_resolved(req, resolved));
    assert!(app.has_request(
        |r| matches!(r, Request::InspectNavigation { path, .. } if *path == link_path)
    ));
}

#[test]
fn ctrl_shift_f_content_toggle_clear_button_and_narrow_toolbar_stay_usable() {
    let (_root, mut app) = app();
    assert!(app.press_char(control_shift(), "F"));
    assert!(app.dialog.is_none());
    assert_eq!(app.focus, Focus::Filter);
    assert!(app.search_contents);

    app.press_char(plain(), "budget");
    app.flush_search_debounce();
    let options = app.take_request_matching("content search start", |r| match r {
        Request::Search(Command::Start { options, .. }) => Some(options),
        _ => None,
    });
    assert!(options.include_contents);
    assert!(options.query.matches("budget"));

    for width in [480, 560, 720, 1000, 1200] {
        app.resized(width, 600);
        let laid = layout::compute(&app);
        assert!(
            laid.toolbar.path.width >= 120,
            "{width}: {:?}",
            laid.toolbar.path
        );
        assert!(
            laid.toolbar.search.area.width >= 100,
            "{width}: {:?}",
            laid.toolbar.search.area
        );
        assert!(
            !laid.toolbar.search_contents.is_empty(),
            "{width}: content toggle missing"
        );
        assert!(
            laid.toolbar
                .path
                .intersect(laid.toolbar.search.area)
                .is_empty(),
            "{width}: path overlaps search"
        );
        assert!(
            laid.toolbar
                .search
                .area
                .intersect(laid.toolbar.search_contents)
                .is_empty(),
            "{width}: search overlaps content toggle"
        );
    }

    let clear = layout::compute(&app).toolbar.search.clear.unwrap();
    app.click_rect(clear, 10);
    assert!(!app.searching());
    assert!(app.filter.is_empty());

    let toggle = layout::compute(&app).toolbar.search_contents;
    app.click_rect(toggle, 20);
    assert!(!app.search_contents);
}

#[test]
fn each_tab_retains_its_own_search_across_switches() {
    let (_root, mut app) = app();
    start_live_search(&mut app, "alpha");
    assert!(app.searching());
    assert_eq!(app.filter.text(), "alpha");

    app.new_tab();
    assert_eq!(app.shown_tab(), 1);
    assert!(!app.searching());
    assert!(app.filter.is_empty());

    app.show_tab(0);
    assert_eq!(app.shown_tab(), 0);
    assert!(app.searching());
    assert_eq!(app.filter.text(), "alpha");
}

#[test]
fn trash_filters_locally_and_disables_content_search() {
    let root = Directory::new("search-trash");
    let mut app = raw_app(&root.path, Path::new(crate::trash::VIEW));
    app.take_requests();
    assert!(!app.can_search_subfolders());
    app.focus_search(true);
    assert!(!app.search_contents);
    app.press_char(plain(), "doc");
    assert!(!app.searching());
    assert!(
        !app.has_request(|r| matches!(r, Request::Search(Command::Start { .. }))),
        "Trash filters locally without launching subfolder walk"
    );
}

#[test]
fn search_status_empty_message_and_worker_error_follow_current_language() {
    let (root, mut app) = app();
    app.resized(900, 600);
    let generation = start_live_search(&mut app, "name");
    assert_eq!(crate::paint::empty_list_message(&app), "Searching…");

    app.worker_event(crate::worker::Event::SearchBatch {
        generation,
        entries: Vec::new(),
        pruned: Vec::new(),
        coverage: Coverage {
            examined: 4,
            matches: 0,
            skipped: 1,
            ..Default::default()
        },
        complete: true,
        first: true,
    });
    drive_listing(&mut app);
    assert_eq!(crate::paint::empty_list_message(&app), "No matches found.");
    assert_eq!(
        app.search_status_text(),
        "0 matches · 1 mounted folder skipped"
    );

    crate::regional::with_preferences(&german_preferences(), || {
        app.appearance_changed();
        assert_eq!(
            crate::paint::empty_list_message(&app),
            "Keine Treffer gefunden."
        );
        assert_eq!(
            app.search_status_text(),
            "0 Treffer · 1 eingehängter Ordner übersprungen"
        );
        let toggle = layout::compute(&app).toolbar.search_contents;
        let names: Vec<String> = payload_at(&app, toggle)
            .nodes
            .into_iter()
            .map(|n| n.label)
            .collect();
        assert!(
            names.contains(&"Dateiinhalt durchsuchen".to_owned()),
            "{names:?}"
        );

        app.worker_event(crate::worker::Event::WorkerStopped(
            crate::worker::WorkerSource::Search,
        ));
        assert!(app
            .search_problem_detail()
            .unwrap()
            .starts_with("Das Hilfsprogramm der Dateinamensuche"));
    });
    app.appearance_changed();
    assert!(app
        .search_problem_detail()
        .unwrap()
        .starts_with("The filename search helper stopped."));
    let _ = root;
}

#[test]
fn the_test_window_reaches_unified_search_paints_location_column_and_clears_inline() {
    use crate::shell::Keysym;
    use crate::shell::{
        test::{TestWindow, CTRL},
        Window,
    };
    let (root, app) = app();
    let mut window = TestWindow::open(
        seeddesk_app_ui::stall::SeedDeskComponent::from_id("filename-search-fixture").unwrap(),
        Window::new("Search", 900, 600),
        |_, _| TestShellBrowser(app),
    );
    window.chord(CTRL, Keysym::F);
    assert!(window.app().0.dialog.is_none());
    assert_eq!(window.app().0.focus, Focus::Filter);
    window.type_text("name").key(Keysym::Return);
    let generation = window.app().0.file_search.as_ref().unwrap().generation;
    let entry = file_entry(&root.path, "inside/name.txt");
    batch(&mut window.app_mut().0, generation, vec![entry], true, true);
    drive_listing(&mut window.app_mut().0);
    window.repaint();
    assert_eq!(window.app().0.row(0).unwrap().name, "name.txt");
    assert_eq!(
        window
            .app()
            .0
            .entry_location(window.app().0.row(0).unwrap()),
        "inside"
    );
    assert!(window.frame().pixels.iter().any(|p| *p != 0));
    let clear = layout::compute(&window.app().0)
        .toolbar
        .search
        .clear
        .expect("inline clear button visible when non-empty");
    window.click_in(clear);
    assert!(!window.app().0.searching());
    assert!(window.app().0.filter.is_empty());
}

#[test]
fn the_location_column_is_resized_and_shows_the_end_of_a_long_path() {
    let (home, mut app) = app();
    app.resized(1000, 600);
    let deep = "one-long-folder/another-long-folder/yet-another-long-folder/deepest";
    std::fs::create_dir_all(home.join(deep)).unwrap();
    home.write(format!("{deep}/match.txt"), "x");
    let generation = start_live_search(&mut app, "m");
    let entry = file_entry(&app.directory, format!("{deep}/match.txt"));
    batch(&mut app, generation, vec![entry], true, true);
    drive_listing(&mut app);

    let widths = |app: &App| {
        let table = app.layout_now().list.table;
        table
            .spans
            .iter()
            .map(|(_, width)| *width)
            .collect::<Vec<_>>()
    };
    let before = widths(&app);
    assert!((before[0] - before[1]).abs() <= 1, "{before:?}");
    // The line between the two columns that shared what was left.
    let line = app.layout_now().list.table.dividers[0];
    app.hover_rect(line);
    app.press();
    app.pointer_moved(f64::from(line.centre_x() + 60), f64::from(line.centre_y()));
    app.release(100);
    assert_eq!(
        widths(&app),
        [before[0] + 60, before[1] - 60, before[2], before[3]]
    );

    let ((), shown) =
        crate::shown_text::recording(Vec::new(), (1, (app.width, app.height)), || {
            crate::test_helpers::render_pixels(&app, true);
        });
    let line = shown
        .lines()
        .iter()
        .find(|line| line.whole.as_deref() == Some(deep))
        .expect("the folder is drawn, and copies whole");
    assert!(
        line.text.starts_with(crate::text::ELLIPSIS),
        "{}",
        line.text
    );
    assert!(line.text.ends_with("/deepest"), "{}", line.text);
}

#[test]
fn the_words_searched_for_are_lit_up_in_names_in_every_view() {
    let (home, mut app) = app();
    app.resized(1000, 600);
    let long = format!("{} harbour {}.txt", "very".repeat(30), "long".repeat(30));
    for name in ["Harbour plan.txt", "letter.txt", long.as_str()] {
        home.write(name, "x");
    }
    app.toggle_search_contents();
    let generation = start_live_search(&mut app, "hárbour");
    let entries = ["Harbour plan.txt", "letter.txt", long.as_str()]
        .map(|name| file_entry(&app.directory, name))
        .into();
    batch(&mut app, generation, entries, true, true);
    drive_listing(&mut app);

    let lit = crate::find_bar::role_match();
    for view in [View::List, View::Preview, View::Grid] {
        app.set_view(view);
        drive_listing(&mut app);
        let (pixels, shown) =
            crate::shown_text::recording(Vec::new(), (1, (app.width, app.height)), || {
                crate::test_helpers::render_pixels(&app, true)
            });
        let label = |row: usize| app.layout_now().list.label(app.row_rect(row));
        let count = |area: Rect| {
            (area.y..area.bottom())
                .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
                .filter(|(x, y)| pixels[(y * app.width + x) as usize] == lit)
                .count()
        };
        assert!(count(label(0)) > 50, "{view:?}: the word is lit up");
        assert_eq!(count(label(1)), 0, "{view:?}: found by its text alone");
        assert_eq!(count(label(2)), 0, "{view:?}: the word gave way");
        for name in ["Harbour plan.txt", long.as_str()] {
            assert_eq!(
                shown
                    .lines()
                    .iter()
                    .filter(|line| &*line.text == name || line.whole.as_deref() == Some(name))
                    .count(),
                1,
                "{view:?}: {name} copies whole, once"
            );
        }
    }
    // Nothing stays lit once the search is over.
    app.clear_search();
    drive_listing(&mut app);
    let pixels = crate::test_helpers::render_pixels(&app, false);
    assert!(!pixels.contains(&lit));
}

#[test]
fn narrowing_a_finished_search_inside_files_asks_about_its_own_results_alone() {
    let (_home, mut app) = app();
    app.toggle_search_contents();
    let generation = start_live_search(&mut app, "harbour");
    let entries: Vec<Entry> = ["harbour plan.txt", "letter.txt", "diary.txt"]
        .map(|name| file_entry(&app.directory, name))
        .into();
    let diary = entries[2].path.clone();
    batch(&mut app, generation, entries, true, true);
    drive_listing(&mut app);
    assert_eq!(app.row_count(), 3);
    assert!(!app.search_running());

    app.focus = Focus::Filter;
    app.press_char(plain(), " r");
    drive_listing(&mut app);
    let asked = app.take_requests();
    assert!(
        asked.iter().any(|request| matches!(
            request,
            Request::Search(Command::Refine { generation: g, .. }) if *g == generation
        )),
        "{asked:?}"
    );
    assert!(!asked.iter().any(|request| matches!(
        request,
        Request::Search(Command::Start { .. } | Command::Cancel)
    )));
    assert!(app.search_running(), "until the files have been read again");
    assert_eq!(app.row_count(), 3, "nothing flashes away meanwhile");

    let narrowed = |app: &mut App, pruned| {
        app.worker_event(crate::worker::Event::SearchBatch {
            generation,
            entries: Vec::new(),
            pruned,
            coverage: Coverage::default(),
            complete: true,
            first: false,
        });
        drive_listing(app);
    };
    narrowed(&mut app, vec![diary]);
    assert!(!app.search_running());
    assert_eq!(
        app.rows()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["harbour plan.txt", "letter.txt"]
    );

    // A renamed result is unknown to the walker: only a new walk is right.
    let from = app.row(1).unwrap().path.clone();
    let renamed = file_entry(&app.directory, "note.txt");
    app.mutate_search_results(Vec::new(), vec![(from, renamed)]);
    drive_listing(&mut app);
    app.press_char(plain(), "e");
    app.flush_search_debounce();
    let (newer, _) = app.take_search_start();
    assert_ne!(newer, generation);
}

#[test]
fn files_ruled_out_before_the_first_results_are_shown_never_appear() {
    let (_home, mut app) = app();
    app.toggle_search_contents();
    let generation = start_live_search(&mut app, "harbour");
    let entries: Vec<Entry> = ["letter.txt", "diary.txt"]
        .map(|name| file_entry(&app.directory, name))
        .into();
    let diary = entries[1].path.clone();
    batch(&mut app, generation, entries, true, true);
    app.worker_event(crate::worker::Event::SearchBatch {
        generation,
        entries: Vec::new(),
        pruned: vec![diary],
        coverage: Coverage::default(),
        complete: true,
        first: false,
    });
    drive_listing(&mut app);
    assert_eq!(
        app.rows()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["letter.txt"]
    );
}

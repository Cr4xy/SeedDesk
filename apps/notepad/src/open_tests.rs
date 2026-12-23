use super::*;
use crate::app::Command;
use crate::test_support::{open_viewer as viewer, open_window, run_window_command};
use seeddesk_app_window::shell::test::TestWindow;

#[test]
fn window_commands_keep_newer_tabs_in_front_of_a_pending_open() {
    for action in [Command::NewTab, Command::NextTab] {
        let (mut app, scratch) = App::scratch("window-command-open-intent");
        app.new_local_tab();
        app.select_tab(0);
        let path = scratch.path("late.txt");
        seeddesk_atomic_file::write(&path, "late").unwrap();
        let mut window = open_window(app);
        window.app_mut().app.open_path(&path);
        let selected = window.with(|notepad, desk| {
            assert!(notepad.command(desk, notepad.window, action as u32));
            notepad.app.active_tab().unwrap().record.id.clone()
        });
        window.app_mut().app.finish_open_for_test();
        assert_eq!(window.app.active_tab().unwrap().record.id, selected);
        assert_eq!(window.app.tabs.last().unwrap().document.text(), "late");
    }
}

fn captured(name: &str) -> app::snapshot::Item {
    serde_json::from_value(serde_json::json!({
        "name": name, "subtitle": "/work", "text": "captured\n",
    }))
    .unwrap()
}

fn close_active_tab(window: &mut TestWindow<Notepad>) {
    run_window_command(window, Command::CloseTab as u32);
}

#[test]
fn a_temporary_window_closes_with_its_last_tab_and_leaves_other_windows_open() {
    let mut window = viewer(None);
    let mut other = viewer(None);
    let (id, other_id) = (window.window(), other.window());
    window.turn();
    assert!(
        window.is_open(id),
        "a window nothing was opened in yet stays"
    );
    for name in ["first.rs", "second.rs"] {
        window.app_mut().app.open_item(captured(name)).unwrap();
    }
    other.app_mut().app.open_item(captured("other.rs")).unwrap();
    close_active_tab(&mut window);
    assert_eq!(window.app.tabs.len(), 1);
    assert!(window.is_open(id), "a tab is left");
    close_active_tab(&mut window);
    assert!(!window.is_open(id));
    other.turn();
    assert!(other.is_open(other_id));
    assert_eq!(other.app.tabs.len(), 1);
}

#[test]
fn escape_keeps_the_same_tab_in_an_ordinary_notepad_window() {
    let (app, _scratch) = App::scratch("ordinary-escape");
    let mut window = open_window(app);
    let tab = window.app.active_tab().unwrap().record.id.clone();
    window.key(shell::Keysym::Escape);
    assert!(window.is_open(window.window()));
    assert_eq!(window.app.active_tab().unwrap().record.id, tab);
}

#[test]
fn an_ordinary_window_stays_open_with_a_new_note_after_its_last_tab() {
    let (app, _scratch) = App::scratch("ordinary-last-tab");
    let mut window = open_window(app);
    let id = window.window();
    close_active_tab(&mut window);
    assert!(window.is_open(id));
    assert_eq!(window.app.tabs.len(), 1);
}

#[test]
fn a_file_still_opening_keeps_a_temporary_window_whose_last_tab_closed() {
    let scratch = crate::app::ScratchStore::new("viewer-open-pending");
    let path = scratch.path("late.txt");
    seeddesk_atomic_file::write(&path, "late").unwrap();
    let mut window = viewer(None);
    let id = window.window();
    window
        .app_mut()
        .app
        .open_item(captured("first.rs"))
        .unwrap();
    window.app_mut().app.open_path(&path);
    // Without a turn of the loop, which may finish the read.
    window.app_mut().app.close_tab(0);
    assert!(window.app.tabs.is_empty());
    assert!(!window.app.closes_itself());
    window.app_mut().app.finish_open_for_test();
    window.turn();
    assert!(window.is_open(id));
    assert_eq!(window.app.tabs.len(), 1);
    close_active_tab(&mut window);
    assert!(!window.is_open(id));
}

#[test]
fn a_file_that_cannot_open_keeps_the_emptied_temporary_window_to_say_so() {
    let scratch = crate::app::ScratchStore::new("viewer-open-failed");
    let mut window = viewer(None);
    let id = window.window();
    window
        .app_mut()
        .app
        .open_item(captured("first.rs"))
        .unwrap();
    window.app_mut().app.open_path(&scratch.path("missing.txt"));
    window.app_mut().app.close_tab(0);
    window.app_mut().app.finish_open_for_test();
    window.turn();
    assert!(window.is_open(id));
    assert!(window.app.tabs.is_empty());
    assert!(window.app.status_words().text.contains("missing.txt"));
}

#[test]
fn a_captured_item_that_cannot_open_keeps_the_emptied_temporary_window() {
    let mut app = App::start(Store::unkept()).unwrap();
    app.open_item(captured("first.rs")).unwrap();
    app.close_tab(0);
    assert!(app.closes_itself());
    app.open_prepared_item(app::snapshot::PreparedItem::Failed("unreadable".into()))
        .unwrap_err();
    assert!(!app.closes_itself());
}

#[test]
fn an_item_being_handed_over_keeps_an_owner_window_whose_last_tab_closed() {
    let scratch = seeddesk_app_storage::test_support::Directory::new("np-handed");
    let request = owner::Request {
        owner: "Mutator".into(),
        ..Default::default()
    };
    let owner::Started::Window(owner) = owner::start_at(&scratch.path, &request).unwrap() else {
        panic!("first window")
    };
    let mut window = viewer(Some(owner));
    let id = window.window();
    window
        .app_mut()
        .app
        .open_item(captured("first.rs"))
        .unwrap();
    // A sender that has not finished its request: its reader cannot end first.
    let directory = seeddesk_ui::notepad_owner::directory(&scratch.path, "Mutator");
    let sender = seeddesk_ui::notepad_owner::connect(&directory)
        .unwrap()
        .unwrap();
    close_active_tab(&mut window);
    assert!(window.app.tabs.is_empty());
    assert!(window.is_open(id));
    drop(window);
    drop(sender);
    seeddesk_app_storage::owned_work::finish_retirements_for_test();
}

#[test]
fn a_drop_opens_all_distinct_files_in_order_with_only_the_first_in_front() {
    let (app, scratch) = App::scratch("drop-queue");
    let mut window = open_window(app);
    let paths: Vec<_> = (0..4)
        .map(|index| scratch.path(&format!("file-{index}.txt")))
        .collect();
    for (index, path) in paths.iter().enumerate() {
        seeddesk_atomic_file::write(path, format!("text {index}")).unwrap();
    }
    let uris = paths
        .iter()
        .chain(paths.iter().take(2))
        .map(|path| format!("file://{}\r\n", path.display()))
        .collect::<String>();
    window.drop_at(
        300.0,
        300.0,
        vec![(
            seeddesk_app_ui::file_exchange::URI_LIST.into(),
            uris.into_bytes(),
        )],
        DndAction::Copy,
    );
    for _ in 0..4 {
        window.app_mut().app.finish_open_for_test();
    }
    assert_eq!(window.app.tabs.len(), 5);
    for (tab, path) in window.app.tabs[1..].iter().zip(&paths) {
        assert!(
            matches!(&tab.record.backing, crate::store::Backing::File { path: open } if open == path)
        );
    }
    assert_eq!(window.app.active, 1);
}

#[test]
fn refused_document_cut_keeps_the_selection_through_the_window_clipboard_route() {
    let (app, _scratch) = App::scratch("window-cut-refused");
    let mut window = open_window(app);
    window.type_text("keep these words");
    window.chord(
        seeddesk_app_window::shell::test::CTRL,
        shell::Keysym::from_char('a'),
    );
    let before = window.app.active_tab().unwrap().document.text().to_owned();
    let selection = window.app.active_tab().unwrap().document.selections();
    // A decoded Ctrl+X with no usable input serial makes the real clipboard
    // refuse. This tests the window's bool acknowledgement, without a size cap.
    let event = shell::KeyEvent {
        time: 0,
        raw_code: 45,
        keysym: shell::Keysym::from_char('x'),
        utf8: Some("\u{18}".into()),
    };
    window.seat_key(
        &event,
        seeddesk_app_window::shell::test::CTRL,
        0,
        true,
        false,
    );
    assert_eq!(window.app.active_tab().unwrap().document.text(), before);
    assert_eq!(
        window.app.active_tab().unwrap().document.selections(),
        selection
    );
    assert_eq!(window.copied_text(), None);
    assert!(window.app.status_words().text.contains("was not cut"));
}

#[test]
fn file_activation_opens_a_selected_tab_and_preserves_unsaved_work() {
    use std::os::unix::ffi::OsStrExt;
    let (app, scratch) = App::scratch("activated-file");
    let path = scratch.path("café notes.txt");
    seeddesk_atomic_file::write(&path, "opened from Explorer").unwrap();
    let mut window = open_window(app);
    window.type_text("unsaved draft");
    let body = serde_json::to_vec(&serde_json::json!({
        "event":"open", "version":1, "path":path.as_os_str().as_bytes(),
    }))
    .unwrap();
    let requested = activation::path_from(&body).unwrap();
    assert_eq!(requested, path);
    window.app_mut().app.open_path(&requested);
    window.app_mut().app.finish_open_for_test();
    assert_eq!(
        window.app.tabs.len(),
        2,
        "{}",
        window.app.status_words().text
    );
    assert_eq!(window.app.active, 1);
    assert_eq!(
        window.app.active_tab().unwrap().document.text(),
        "opened from Explorer"
    );
    assert_eq!(window.app.tabs[0].document.text(), "unsaved draft");
    assert!(window.app.tabs[0].record.modified);
    window.type_text("edited ");
    let edited = window.app.active_tab().unwrap().document.text().to_owned();
    window.app_mut().app.select_tab(0);
    window.app_mut().app.open_path(&requested);
    assert_eq!(window.app.tabs.len(), 2);
    assert_eq!(window.app.active, 1);
    assert_eq!(window.app.active_tab().unwrap().document.text(), edited);
    assert!(window.app.active_tab().unwrap().record.modified);
}

#[test]
fn file_activation_refuses_invalid_paths_and_unrecognized_messages() {
    for body in [
        serde_json::json!({"event":"open", "version":2, "path":b"/note.txt"}),
        serde_json::json!({"event":"open", "version":1, "path":b"relative.txt"}),
        serde_json::json!({"event":"open", "version":1, "path":b"/note\0.txt"}),
        serde_json::json!({"event":"open", "version":1, "path":Vec::<u8>::new()}),
        serde_json::json!({"event":"open", "version":1, "path":vec![b'/';4097]}),
        serde_json::json!({"event":"ready", "version":1}),
    ] {
        assert_eq!(
            activation::path_from(&serde_json::to_vec(&body).unwrap()),
            None
        );
    }
    assert_eq!(activation::path_from(b"invalid"), None);
}

#[test]
fn file_activation_preserves_non_utf8_path_bytes_at_the_delivery_boundary() {
    use std::os::unix::ffi::OsStrExt;
    let path = b"/home/seedtest/caf\xff notes.txt";
    let body = serde_json::to_vec(&serde_json::json!({
        "event": "open", "version": 1, "path": path,
    }))
    .unwrap();
    assert_eq!(
        activation::path_from(&body).unwrap().as_os_str().as_bytes(),
        path
    );
}

fn paged_item() -> app::snapshot::Item {
    serde_json::from_value(serde_json::json!({
        "path": "src/example.rs",
        "against": "Against base",
        "diff_socket": "app/seeddesk-notepad/example.sock",
    }))
    .unwrap()
}

fn inline_comparison_item() -> app::snapshot::Item {
    serde_json::from_value(serde_json::json!({
        "path": "Automatic repair",
        "against": "Against base",
        "diff": "@@ -1 +1 @@\n-old\n+new\n",
    }))
    .unwrap()
}

fn open_with_initial_window(
    request: &owner::Request,
    owner: Option<owner::Owner>,
) -> TestWindow<Notepad> {
    let spec = initial_window(request, owner.as_ref());
    TestWindow::open(seeddesk_app_ui::this_application!(), spec, |_, window| {
        let mut app = App::start(Store::unkept()).unwrap();
        let mut fonts = Fonts::load().expect("the embedded fonts");
        let layout = view::layout(&mut app, &mut fonts);
        Notepad {
            app: crate::measured::Measured::new(app),
            fonts,
            layout,
            laid_for: None,
            window,
            logical: (INITIAL_WIDTH, INITIAL_HEIGHT),
            scale: 1,
            launches: Launches::default(),
            started: Vec::new(),
            pending_paste: Default::default(),
            activation: None,
            owner,
        }
    })
}

fn send_owner_request(window: &mut TestWindow<Notepad>, request: &owner::Request) {
    use std::io::Read;
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;

    let socket = window
        .app_mut()
        .owner
        .as_ref()
        .expect("owner window")
        .socket_path()
        .to_path_buf();
    let mut sender = UnixStream::connect(socket).unwrap();
    serde_json::to_writer(&mut sender, request).unwrap();
    sender.shutdown(Shutdown::Write).unwrap();
    window
        .app_mut()
        .owner
        .as_mut()
        .unwrap()
        .accept_and_finish_for_test();
    let mut ack = [0];
    sender.read_exact(&mut ack).unwrap();
    assert_eq!(ack, [1]);
    window.turn();
}

#[test]
fn mutator_changes_comparisons_open_maximized_while_other_items_stay_windowed() {
    let scratch = seeddesk_app_storage::test_support::Directory::new("np-init-max");
    let cases = [
        (Some("Mutator"), Some(paged_item()), true),
        (Some("Mutator"), Some(captured("file.rs")), false),
        (Some("Mutator"), Some(inline_comparison_item()), false),
        (Some("Mutator"), None, false),
        (Some("Other"), Some(paged_item()), false),
        (None, Some(paged_item()), false),
        (None, None, false),
    ];
    for (index, (owner_name, comparison, expected_maximized)) in cases.into_iter().enumerate() {
        let request = owner::Request {
            owner: owner_name.unwrap_or_default().to_owned(),
            comparison,
            ..Default::default()
        };
        let owner = owner_name.map(|_| {
            let dir = scratch.join(format!("case-{index}"));
            let owner::Started::Window(owner) = owner::start_at(&dir, &request).unwrap() else {
                panic!("case {index} becomes owner window");
            };
            owner
        });
        let window = open_with_initial_window(&request, owner);
        assert_eq!(
            window.maximized(),
            expected_maximized,
            "case {index} owner={owner_name:?}"
        );
        let expected_requests: &[bool] = if expected_maximized { &[true] } else { &[] };
        assert_eq!(
            window.maximize_requests(),
            expected_requests,
            "case {index} owner={owner_name:?}"
        );
    }
    seeddesk_app_storage::owned_work::finish_retirements_for_test();
}

#[test]
fn delivering_a_mutator_changes_comparison_maximizes_an_already_open_window() {
    let scratch = seeddesk_app_storage::test_support::Directory::new("np-live-max");
    let base = owner::Request {
        owner: owner::MUTATOR_OWNER.to_owned(),
        ..Default::default()
    };
    let owner::Started::Window(owner) = owner::start_at(&scratch.path, &base).unwrap() else {
        panic!("first window");
    };
    let mut window = viewer(Some(owner));
    assert!(!window.maximized());
    assert!(window.maximize_requests().is_empty());

    // Text links and inline repair patches delivered to the Mutator window
    // leave its windowed state alone.
    send_owner_request(
        &mut window,
        &owner::Request {
            owner: owner::MUTATOR_OWNER.to_owned(),
            comparison: Some(captured("note.rs")),
            ..Default::default()
        },
    );
    assert!(!window.maximized());
    assert!(window.maximize_requests().is_empty());

    send_owner_request(
        &mut window,
        &owner::Request {
            owner: owner::MUTATOR_OWNER.to_owned(),
            comparison: Some(inline_comparison_item()),
            ..Default::default()
        },
    );
    assert!(!window.maximized());
    assert!(window.maximize_requests().is_empty());

    send_owner_request(
        &mut window,
        &owner::Request {
            owner: owner::MUTATOR_OWNER.to_owned(),
            comparison: Some(paged_item()),
            ..Default::default()
        },
    );
    assert!(window.maximized());
    assert_eq!(window.maximize_requests(), &[true]);

    // Another Changes click while already maximized sends no redundant request.
    window
        .app_mut()
        .owner
        .as_mut()
        .unwrap()
        .queue_for_test(owner::Received {
            path: None,
            prepared: Some(inline_comparison_item().prepare()),
            activation: None,
            from_changes: true,
        });
    window.turn();
    assert!(window.maximized());
    assert_eq!(window.maximize_requests(), &[true]);

    // After the person restores the window, the next Changes click maximizes it again.
    window.set_maximized_state(false);
    assert!(!window.maximized());
    send_owner_request(
        &mut window,
        &owner::Request {
            owner: owner::MUTATOR_OWNER.to_owned(),
            comparison: Some(paged_item()),
            ..Default::default()
        },
    );
    assert!(window.maximized());
    assert_eq!(window.maximize_requests(), &[true, true]);

    drop(window);

    // Another owner's window is not maximized by paged comparisons.
    let other_dir = scratch.join("other");
    let other_base = owner::Request {
        owner: "Other".to_owned(),
        ..Default::default()
    };
    let owner::Started::Window(other_owner) = owner::start_at(&other_dir, &other_base).unwrap()
    else {
        panic!("other owner window");
    };
    let mut other = viewer(Some(other_owner));
    send_owner_request(
        &mut other,
        &owner::Request {
            owner: "Other".to_owned(),
            comparison: Some(paged_item()),
            ..Default::default()
        },
    );
    assert!(!other.maximized());
    assert!(other.maximize_requests().is_empty());
    drop(other);
    seeddesk_app_storage::owned_work::finish_retirements_for_test();
}

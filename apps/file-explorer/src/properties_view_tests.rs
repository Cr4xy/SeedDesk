use super::*;
use crate::file_manager_host::Event;
use seeddesk_app_file_browser::app::ContextMenuAction;
use seeddesk_app_file_browser::file_manager;
use seeddesk_app_file_browser::file_properties::Timestamp;
use seeddesk_app_file_browser::keys::Key;
use seeddesk_app_file_browser::shell::{self, test::TestWindow, Keysym};
use seeddesk_app_file_browser::test_support::Directory;
use std::path::Path;

fn open(root: &Directory) -> TestWindow<Explorer> {
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new("File Explorer", 720, 480),
        |desk, id| Explorer::fixture_open(desk, id, root.path.clone(), root.path.clone()).unwrap(),
    )
}

fn request(lifetime: u64, path: &Path) -> Event {
    Event::Intent(file_manager::Event::Files {
        version: file_manager::VERSION,
        intent: file_manager::Intent {
            correlation: lifetime,
            kind: file_manager::Kind::Properties,
            directory: path
                .parent()
                .unwrap()
                .as_os_str()
                .as_encoded_bytes()
                .to_vec(),
            selection: vec![path.as_os_str().as_encoded_bytes().to_vec()],
            startup_id: String::new(),
        },
    })
}

fn cancel(lifetime: u64) -> Event {
    Event::Intent(file_manager::Event::Cancelled {
        version: file_manager::VERSION,
        correlation: lifetime,
    })
}

fn completion(lifetime: u64, path: &Path, metadata: Result<Metadata, String>) -> Completion {
    Completion {
        lifetime,
        entries: vec![Properties {
            path: path.to_owned(),
            name: path.file_name().unwrap().to_owned(),
            metadata,
            link_target: None,
            target_metadata: None,
        }],
    }
}

fn metadata() -> Metadata {
    let timestamp = Timestamp {
        seconds: 0,
        nanoseconds: 0,
    };
    Metadata {
        kind: Kind::File,
        bytes: 24,
        allocated_bytes: 4096,
        mode: 0o640,
        uid: 1000,
        gid: 1000,
        device: 1,
        inode: 42,
        hard_links: 1,
        modified: timestamp,
        accessed: timestamp,
        changed: timestamp,
        created: None,
    }
}

fn current(window: &TestWindow<Explorer>) -> Words {
    let explorer = window.app();
    words(
        &explorer.file_manager.as_ref().unwrap().host,
        &explorer.app.zone,
    )
    .unwrap()
}

fn complete(window: &mut TestWindow<Explorer>, answer: Completion) -> bool {
    window.with(|explorer, desk| {
        let changed = explorer
            .file_manager
            .as_mut()
            .unwrap()
            .host
            .properties_completed(answer);
        explorer.dirty |= changed;
        desk.redraw(explorer.window);
        changed
    })
}

fn close_button(window: &TestWindow<Explorer>) -> Rect {
    window
        .app()
        .with_properties_layout(|_, _, _, placed| placed.buttons[0])
        .unwrap()
}

#[test]
fn properties_owns_browser_shortcuts_pointer_and_escape_through_loading_ready_and_error() {
    let root = Directory::new("properties-input");
    root.write("ordinary.txt", b"unchanged");
    let path = root.join("ordinary.txt");
    let mut window = open(&root);
    let row = seeddesk_app_file_browser::layout::compute(&window.app().app)
        .list
        .rows[0]
        .0;
    window.click_in(row);
    let selected = window.app().app.selection().unwrap().path.clone();
    let directory = window.app().app.directory.clone();
    window.with(|explorer, desk| explorer.file_manager_event(desk, request(1, &path)));
    assert!(window.app().showing_properties());
    assert_eq!(current(&window).note, Some("Reading the details…"));
    assert!(current(&window).message.contains("ordinary.txt"));
    let loading = window.frame();

    // Each would otherwise navigate, type into a browser field, ask to
    // mutate a file, or put the selected file on the clipboard.
    window.chord(shell::test::CTRL, Keysym::l);
    window.type_text("do-not-navigate");
    window.chord(shell::test::CTRL, Keysym::f);
    window.chord(shell::test::CTRL, Keysym::x);
    window.press_key(Key::F2).press_key(Key::Delete);
    window.chord(shell::test::ALT, Keysym::Up);
    window.click(5.0, 5.0);
    assert_eq!(window.app().app.directory, directory);
    assert_eq!(window.app().app.selection().unwrap().path, selected);
    assert!(window.app().app.dialog.is_none());
    assert!(window.app().app.filter.text().is_empty());
    assert!(!window.app().app.foreground_pending());
    assert!(window.copied_text().is_none());

    assert!(complete(&mut window, completion(1, &path, Ok(metadata()))));
    let ready = current(&window);
    assert!(ready.note.is_none());
    assert!(ready.message.contains("Permissions: rw-r-----"));
    assert!(ready
        .message
        .contains("Created: not recorded by this file system"));
    assert_ne!(loading, window.frame());
    window.press_key(Key::Escape);
    assert!(!window.app().showing_properties());
    assert!(window.is_open(window.window()));
    assert_eq!(window.app().app.directory, directory);

    window.with(|explorer, desk| explorer.file_manager_event(desk, request(2, &path)));
    assert!(complete(
        &mut window,
        completion(2, &path, Err("permission denied".into()))
    ));
    assert!(current(&window)
        .message
        .contains("Its details could not be read: permission denied"));
    let close = close_button(&window);
    window.click_in(close);
    assert!(!window.app().showing_properties());
    assert!(window.is_open(window.window()));
    assert_eq!(window.app().app.selection().unwrap().path, selected);
    assert_eq!(std::fs::read(path).unwrap(), b"unchanged");
}

#[test]
fn a_mutation_dialog_keeps_its_field_and_defers_properties_until_it_is_dismissed() {
    let root = Directory::new("properties-dialog-owner");
    root.write("ordinary.txt", b"unchanged");
    let mut window = open(&root);
    window.with(|explorer, desk| {
        explorer
            .app
            .window_command(ContextMenuAction::NewFolder as u32);
        explorer.dirty = true;
        desk.redraw(explorer.window);
    });
    window.type_text("not created");
    let owner = window.app().app.dialog.as_ref().unwrap().identity();
    let field = window
        .app()
        .app
        .dialog
        .as_ref()
        .unwrap()
        .field
        .as_ref()
        .unwrap()
        .text()
        .to_owned();
    window.with(|explorer, desk| {
        explorer.file_manager_event(desk, request(1, &root.join("ordinary.txt")))
    });
    assert!(!window.app().showing_properties());
    assert_eq!(window.app().app.dialog.as_ref().unwrap().identity(), owner);
    assert_eq!(
        window
            .app()
            .app
            .dialog
            .as_ref()
            .unwrap()
            .field
            .as_ref()
            .unwrap()
            .text(),
        field
    );
    assert!(!root.join("not created").exists());

    window.press_key(Key::Escape);
    assert!(window.app().app.dialog.is_none());
    assert!(window.app().showing_properties());
    assert_eq!(current(&window).lifetime, 1);
    window.press_key(Key::Escape);
    assert!(!window.app().showing_properties());
    assert!(!root.join("not created").exists());
    assert!(!window.app().app.foreground_pending());
}

#[test]
fn stale_metadata_close_and_held_pointer_cannot_change_the_replacement_panel() {
    let root = Directory::new("properties-replacement");
    root.write("first.txt", b"first");
    root.write("second.txt", b"second");
    let mut window = open(&root);
    window.with(|explorer, desk| {
        explorer.file_manager_event(desk, request(1, &root.join("first.txt")))
    });
    let close = close_button(&window);
    window.hover(close).press(BTN_LEFT);
    window.with(|explorer, desk| {
        explorer.file_manager_event(desk, cancel(1));
        explorer.file_manager_event(desk, request(2, &root.join("second.txt")));
        // The prior frame still names lifetime 1; closing that frame must
        // leave the newer request intact, even before it has been painted.
        assert_eq!(explorer.properties.painted, Some(1));
        explorer.close_properties_view(desk);
        assert_eq!(
            explorer
                .file_manager
                .as_ref()
                .unwrap()
                .host
                .properties_request()
                .unwrap()
                .lifetime,
            2
        );
    });
    window.release(BTN_LEFT);
    assert_eq!(current(&window).lifetime, 2);
    assert!(!complete(
        &mut window,
        completion(1, &root.join("first.txt"), Err("late failure".into()))
    ));
    assert!(!current(&window).message.contains("late failure"));
    assert!(current(&window).message.contains("second.txt"));
    window.with(|explorer, desk| explorer.file_manager_event(desk, cancel(1)));
    assert_eq!(current(&window).lifetime, 2);
    assert!(complete(
        &mut window,
        completion(2, &root.join("second.txt"), Ok(metadata()))
    ));
    assert!(current(&window).message.contains("Name: second.txt"));
    window.press_key(Key::Escape);
    assert!(!window.app().showing_properties());
}

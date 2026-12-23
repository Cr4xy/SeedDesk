use super::*;
use crate::test_helpers::{
    control_node, fixture_app, german_preferences, run_worker_requests, Directory,
};
use crate::{inspect, layout};
use std::os::unix::fs::{symlink, PermissionsExt};

struct Fixture {
    root: Directory,
    app: App,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let root = Directory::new(label);
        std::fs::create_dir_all(root.join("folder/inner")).unwrap();
        root.write("folder/a", b"12345");
        root.write("folder/inner/b", b"123");
        root.write("plain.txt", b"hello");
        symlink("folder/a", root.join("way")).unwrap();
        let mut app = fixture_app(&root.path);
        app.resized(1100, 900);
        Self { root, app }
    }

    fn choose(&mut self, names: &[&str]) {
        self.app.clear_selection();
        for name in names {
            let index = self.app.rows().position(|row| row.name == *name).unwrap();
            self.app.toggle_selection(index);
        }
    }

    /// Everything the window asked its workers, answered.
    fn answer(&mut self) {
        for event in run_worker_requests(self.app.take_requests()) {
            self.app.worker_event(event);
        }
    }

    fn open(&mut self, names: &[&str]) {
        self.choose(names);
        assert!(self.app.press_key_mod(
            Key::Enter,
            TextFieldModifiers {
                alt: true,
                ..Default::default()
            }
        ));
        assert!(self.app.properties_dialog_open());
    }

    fn message(&self) -> String {
        self.app.properties_presentation().message
    }

    fn settle_controls(&mut self) {
        self.app
            .set_control_clock_for_test(self.app.control_now() + std::time::Duration::from_secs(1));
    }
}

#[test]
fn one_entry_shows_its_facts_and_access_in_one_dialog_that_does_not_move() {
    let mut f = Fixture::new("properties-one");
    std::fs::set_permissions(
        f.root.join("plain.txt"),
        std::fs::Permissions::from_mode(0o640),
    )
    .unwrap();
    f.open(&["plain.txt"]);
    let before = layout::compute(&f.app).dialog.unwrap();
    assert_eq!(
        f.app.properties_presentation().note.as_deref(),
        Some("Reading the details…")
    );
    f.answer();
    let after = layout::compute(&f.app).dialog.unwrap();
    assert_eq!(before.frame.buttons, after.frame.buttons);
    assert_eq!(
        before.permissions, after.permissions,
        "the boxes hold still"
    );
    assert_eq!(
        f.app.dialog.as_ref().unwrap().title,
        "Properties of plain.txt"
    );
    assert_eq!(
        f.app.dialog.as_ref().unwrap().buttons(),
        ["Close", "Refresh", "Apply"]
    );
    let message = f.message();
    let metadata = std::fs::metadata(f.root.join("plain.txt")).unwrap();
    use std::os::unix::fs::MetadataExt;
    for line in [
        "Name: plain.txt".to_owned(),
        format!("In: {}", f.root.path.display()),
        "Kind: File".to_owned(),
        "(5 bytes)".to_owned(),
        "Space used on disk: ".to_owned(),
        "Modified: ".to_owned(),
        "Accessed: ".to_owned(),
        "Details changed: ".to_owned(),
        "Created: ".to_owned(),
        format!("({})", metadata.uid()),
        "Names for it on this disk: 1".to_owned(),
        format!("inode {} on device {}", metadata.ino(), metadata.dev()),
    ] {
        assert!(message.contains(&line), "{line} in {message}");
    }
    assert!(f.app.file_permissions_editable());

    // Applying access reads the facts again and keeps the dialog.
    f.settle_controls();
    assert!(f.app.press_key(Key::Space));
    assert!(f.app.press_key(Key::Enter));
    f.answer();
    assert!(f.app.file_permissions().unwrap().applied);
    f.answer();
    assert!(f.app.properties_dialog_open());
    let mode = std::fs::metadata(f.root.join("plain.txt")).unwrap().mode();
    assert_eq!(mode & 0o777, 0o240);
    assert!(f.app.press_key(Key::Escape));
    assert!(f.app.dialog.is_none() && f.app.properties.is_none());
    assert!(f.app.file_permissions().is_none());
}

#[test]
fn account_numbers_stand_alone_where_no_name_is_known() {
    assert_eq!(account(Some("friend"), 1000), "friend (1000)");
    assert_eq!(account(None, 1000), "1000");
}

#[test]
fn a_folder_says_at_once_what_it_is_and_then_what_it_holds() {
    let mut f = Fixture::new("properties-folder");
    f.open(&["folder"]);
    let requests = f.app.take_requests();
    let mut events = run_worker_requests(requests);
    let counted = events
        .iter()
        .position(|event| {
            matches!(
                event,
                crate::worker::Event::Properties(Found::Counted { .. })
            )
        })
        .expect("a total");
    let total = events.remove(counted);
    for event in events {
        f.app.worker_event(event);
    }
    assert!(f.message().contains("Size: being counted…"));
    assert!(!f.message().contains("Space used on disk"));
    let placed = layout::compute(&f.app).dialog.unwrap().frame.buttons;
    let inspection = f.app.properties.as_ref().unwrap().inspection;
    for (total, said) in [
        (
            Total {
                bytes: 2_000_000,
                items: 40,
                remembered: true,
                ..Total::default()
            },
            "about 2.0 MB in 40 items, counting again…",
        ),
        (
            Total {
                bytes: 1000,
                items: 1,
                ..Total::default()
            },
            "in 1 item, still counting…",
        ),
        (
            Total {
                bytes: 1000,
                items: 2,
                done: true,
                ..Total::default()
            },
            "in 2 items; some of it could not be read",
        ),
    ] {
        assert!(f.app.properties_found(Found::Counted { inspection, total }));
        assert!(f.message().contains(said), "{said} in {}", f.message());
    }
    assert!(f.app.worker_event(total));
    assert!(
        f.message().contains("(8 bytes) in 3 items"),
        "{}",
        f.message()
    );
    assert_eq!(
        layout::compute(&f.app).dialog.unwrap().frame.buttons,
        placed
    );

    // An answer for a dialog that is gone changes nothing.
    f.app.cancel_dialog();
    assert!(!f.app.properties_found(Found::Counted {
        inspection,
        total: Total::default()
    }));
}

#[test]
fn several_entries_are_counted_together_without_access_boxes() {
    let mut f = Fixture::new("properties-several");
    f.open(&["folder", "plain.txt", "way"]);
    f.answer();
    let dialog = f.app.dialog.as_ref().unwrap();
    assert_eq!(dialog.title, "Properties of 3 items");
    assert_eq!(dialog.buttons(), ["Close", "Refresh"]);
    let message = f.message();
    for line in [
        "Files: 1",
        "Folders: 1",
        "Links and others: 1",
        "in 6 items",
    ] {
        assert!(message.contains(line), "{line} in {message}");
    }
    assert!(layout::compute(&f.app)
        .dialog
        .unwrap()
        .permissions
        .is_none());
    assert!(f.app.file_permissions().is_none());
    f.root.write("folder/more", b"1");
    assert!(f.app.press_key(Key::F5));
    f.answer();
    assert!(f.message().contains("in 7 items"));
    assert!(
        f.app.press_key(Key::Enter),
        "Enter closes what is only read"
    );
    assert!(f.app.dialog.is_none() && f.app.properties.is_none());
}

#[test]
fn a_link_leads_to_its_target_and_offers_no_access() {
    let mut f = Fixture::new("properties-link");
    f.open(&["way"]);
    assert_eq!(
        f.app.dialog.as_ref().unwrap().buttons(),
        ["Close", "Open target folder"]
    );
    let alternative = f.app.dialog.as_ref().unwrap().alternative_index().unwrap();
    assert!(!f
        .app
        .permission_control_enabled(Target::DialogButton(alternative)));
    f.answer();
    assert!(f.message().contains("Points to: folder/a"));
    assert!(f.message().contains("What it points to: File, "));
    f.settle_controls();
    let seen = inspect::inventory(&f.app, 128);
    let id = format!(
        "dialog-{}-open-target",
        f.app.dialog.as_ref().unwrap().identity()
    );
    assert!(control_node(&seen, &id).interaction.enabled);
    let button = layout::compute(&f.app).dialog.unwrap().frame.buttons[alternative];
    f.app.click_rect(button, 1);
    f.app.finish_fixture_listing();
    assert_eq!(
        f.app.directory,
        std::fs::canonicalize(f.root.join("folder")).unwrap()
    );
    assert_eq!(f.app.selected_names(), ["a"]);

    let mut f = Fixture::new("properties-dangling");
    std::fs::remove_file(f.root.join("folder/a")).unwrap();
    f.open(&["way"]);
    f.answer();
    f.settle_controls();
    assert!(f.message().contains("What it points to is missing"));
    assert!(!f
        .app
        .permission_control_enabled(Target::DialogButton(alternative)));
}

#[test]
fn an_answer_that_turns_out_to_do_something_else_needs_a_new_press() {
    let mut f = Fixture::new("properties-renamed-answer");
    let now = std::time::Instant::now();
    f.app.set_control_clock_for_test(now);
    // Asked from outside the list, so nothing said beforehand that it is a link.
    f.app.clear_selection();
    assert!(f
        .app
        .show_properties_for_file_manager(4, vec![f.root.join("way")]));
    assert_eq!(
        f.app.dialog.as_ref().unwrap().buttons(),
        ["Close", "Refresh", "Apply"]
    );
    f.answer();
    assert_eq!(
        f.app.dialog.as_ref().unwrap().buttons(),
        ["Close", "Open target folder"]
    );
    assert!(!f.app.dialog_control_enabled(Target::DialogButton(1)));
    f.settle_controls();
    assert!(f.app.dialog_control_enabled(Target::DialogButton(1)));
    assert_eq!(f.app.file_manager_properties(), Some(4));
}

#[test]
fn looking_at_properties_waits_for_no_file_operation_and_yields_to_its_question() {
    let mut f = Fixture::new("properties-beside-work");
    f.choose(&["plain.txt"]);
    f.app.ask(Request::CopyMany {
        from: vec![f.root.join("plain.txt")],
        into: f.root.join("folder"),
    });
    f.app.take_requests();
    assert!(f.app.foreground_pending());
    f.open(&["plain.txt"]);
    let requests = f.app.take_requests();
    assert!(requests.iter().all(|request| matches!(
        request,
        Request::InspectProperties(_) | Request::InspectFilePermissions { .. }
    )));
    for event in run_worker_requests(requests) {
        f.app.worker_event(event);
    }
    assert!(f.message().contains("Kind: File"));
    assert!(!f.app.file_permissions_editable(), "until the copy is done");
    f.app
        .ask_archive_password(f.root.join("a.zip"), f.root.join("a"), false);
    assert!(f.app.properties.is_none());
    assert!(matches!(
        f.app.dialog.as_ref().unwrap().kind,
        DialogKind::ArchivePassphrase { .. }
    ));
}

#[test]
fn a_press_on_the_facts_is_left_for_selecting_their_text() {
    let mut f = Fixture::new("properties-copy");
    f.open(&["plain.txt"]);
    f.answer();
    f.settle_controls();
    let placed = layout::compute(&f.app).dialog.unwrap();
    let (line, said) = placed
        .frame
        .lines
        .iter()
        .find(|(_, said)| said.starts_with("Name:"))
        .unwrap();
    assert_eq!(said, "Name: plain.txt");
    f.app.hover_rect(*line);
    assert!(!f.app.press(), "nothing took the press");
    assert!(f.app.properties_dialog_open());
    for area in placed.permissions.unwrap().facts {
        f.app.hover_rect(area);
        assert!(!f.app.press());
    }
}

#[test]
fn german_properties_keep_names_and_follow_the_language() {
    let mut f = Fixture::new("properties-german");
    f.open(&["plain.txt"]);
    f.answer();
    regional::with_preferences(&german_preferences(), || {
        f.app.appearance_changed();
        assert_eq!(
            f.app.dialog.as_ref().unwrap().title,
            "Eigenschaften von plain.txt"
        );
        assert!(f.message().contains("Art: Datei"));
        assert!(f.message().contains("Besitzer: "));
        assert_eq!(
            f.app.dialog.as_ref().unwrap().buttons(),
            ["Schließen", "Aktualisieren", "Übernehmen"]
        );
    });
}

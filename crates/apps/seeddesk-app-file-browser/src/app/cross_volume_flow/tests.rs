use super::*;
use crate::app::{FileOperation, Key, Outcome, PendingWork};
use crate::test_helpers::{german_preferences, seeded_app, Directory};
use crate::worker::Event;

struct Window {
    dir: Directory,
    app: App,
}

impl Window {
    #[track_caller]
    fn new() -> Self {
        let (dir, app) = seeded_app("cross-volume-ui", &[], &[("original.txt", b"original")]);
        Self { dir, app }
    }

    #[track_caller]
    fn admit(&mut self) -> u64 {
        self.app.ask(Request::Move {
            from: self.dir.join("original.txt"),
            into: self.dir.join("another-drive"),
        });
        self.app.take_file_op().identity
    }

    fn question(&mut self, identity: u64) -> bool {
        self.app.worker_event(Event::FileOperation {
            identity,
            event: Box::new(Event::CrossVolumeNeedsConsent {
                from: vec![self.dir.join("original.txt")],
                into: self.dir.join("another-drive"),
            }),
        })
    }
}

#[test]
fn a_cross_volume_question_requires_its_current_admitted_owner() {
    let mut window = Window::new();
    let owner = window.admit();
    assert!(!window.question(owner + 1));
    assert!(window.app.dialog.is_none());
    assert!(matches!(window.app.pending_work, Some(PendingWork::File(found)) if found == owner));
    assert!(window.question(owner));
    assert!(window.app.pending_work.is_none());
    assert_eq!(
        window.app.foreground_work_state(),
        Some((owner, WorkState::NeedsInput))
    );
    assert!(matches!(
        window.app.dialog.as_ref().unwrap().kind,
        DialogKind::ConfirmCrossVolume { .. }
    ));
    assert!(window.app.take_requests().is_empty());
    assert_eq!(
        std::fs::read(window.dir.join("original.txt")).unwrap(),
        b"original"
    );
}

#[test]
fn an_unowned_question_never_opens_the_copy_and_trash_dialog() {
    let mut window = Window::new();
    assert!(!window.app.worker_event(Event::CrossVolumeNeedsConsent {
        from: vec![window.dir.join("original.txt")],
        into: window.dir.join("another-drive"),
    }));
    assert!(window.app.dialog.is_none());
    assert!(window.app.take_requests().is_empty());
}

#[test]
fn escape_keeps_originals_and_starts_no_mutation() {
    let mut window = Window::new();
    let owner = window.admit();
    assert!(window.question(owner));
    assert!(window.app.press_key(Key::Escape));
    assert!(window.app.dialog.is_none());
    assert!(!window.app.file_operation_pending());
    assert!(window.app.take_requests().is_empty());
    assert!(window.app.notice.text().contains("originals were kept"));
    assert_eq!(
        std::fs::read(window.dir.join("original.txt")).unwrap(),
        b"original"
    );
}

#[test]
fn confirmation_uses_the_captured_paths_and_a_new_operation_identity() {
    let mut window = Window::new();
    let owner = window.admit();
    assert!(window.question(owner));
    window.app.directory = window.dir.join("later-navigation");
    window.app.confirm_dialog();
    let requests = window.app.take_requests();
    assert_eq!(requests.len(), 1);
    let Request::FileOperation(operation) = &requests[0] else {
        panic!("confirmed transfer must be admitted");
    };
    assert_ne!(operation.identity, owner);
    assert_eq!(
        *operation.request,
        Request::CrossVolumeMove {
            from: vec![window.dir.join("original.txt")],
            into: window.dir.join("another-drive"),
        }
    );
    assert!(window.app.transfer_active);
    assert!(!window
        .app
        .file_operation_event(owner, Event::Done(Outcome::default())));
    assert_eq!(window.app.pending_file_identity(), Some(operation.identity));
}

#[test]
fn the_copy_and_trash_question_and_its_wait_follow_the_language() {
    let mut window = Window::new();
    let owner = window.admit();
    crate::regional::with_preferences(&german_preferences(), || {
        assert!(window.question(owner));
        let dialog = window.app.dialog.as_ref().unwrap();
        assert_eq!(dialog.title, "Zuerst kopieren und dann verschieben?");
        assert_eq!(dialog.confirm, "Kopieren und in den Papierkorb verschieben");
        assert!(
            dialog
                .message
                .starts_with("Diese Orte liegen auf verschiedenen Dateisystemen."),
            "{}",
            dialog.message
        );
        assert!(
            dialog.message.contains("Ausgewählte Einträge:\n"),
            "{}",
            dialog.message
        );
        assert!(
            dialog.message.contains("original.txt"),
            "{}",
            dialog.message
        );
        window.app.confirm_dialog();
        assert_eq!(
            window.app.busy.as_deref(),
            Some("1 Eintrag wird kopiert, geprüft und verschoben…")
        );
    });
}

#[test]
fn stopping_the_approved_transfer_raises_the_cancellation_its_worker_reads() {
    let mut window = Window::new();
    let owner = window.admit();
    window.question(owner);
    window.app.confirm_dialog();
    window.app.take_requests();
    assert!(window.app.cancel_file_operation());
    let (_, cancelled) = window.app.file_cancellation.as_ref().unwrap();
    assert!(cancelled.load(std::sync::atomic::Ordering::Relaxed));
    assert!(window.app.take_requests().is_empty());
    assert!(window.app.file_operation_pending());
}

#[test]
fn approved_cross_volume_work_is_a_finite_cancellable_operation() {
    let operation = FileOperation::new(Request::CrossVolumeMove {
        from: vec![PathBuf::from("/source/file")],
        into: PathBuf::from("/destination"),
    });
    assert!(operation.copies());
}

#[test]
fn raw_names_cannot_impersonate_another_location_in_the_question() {
    use std::os::unix::ffi::OsStringExt;
    let path = PathBuf::from(std::ffi::OsString::from_vec(
        b"/folder/\xff\nTrash: impostor\\x00".to_vec(),
    ));
    assert_eq!(path_words(&path), "/folder/\\xff\\nTrash: impostor\\\\x00");
    assert_eq!(path_words(Path::new("/Büro/letter")), "/Büro/letter");
    assert_eq!(path_words(Path::new("/a\u{202e}b")), "/a\\u{202e}b");
    // Invisible characters are named too, so two locations that look alike
    // read differently.
    assert_eq!(path_words(Path::new("/a\u{200b}b")), "/a\\u{200b}b");
    assert_eq!(path_words(Path::new("/a\u{2066}b")), "/a\\u{2066}b");
}

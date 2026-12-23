use super::*;
use crate::test_helpers::{control, plain, seeded_app, Directory};
use crate::worker::Event;
use std::time::Duration;

struct Window {
    _directory: Directory,
    app: App,
    owner: u64,
    now: std::time::Instant,
}

fn side(path: &str, kind: Kind, size: u64) -> Side {
    Side {
        path: path.into(),
        kind,
        size: (kind == Kind::File).then_some(size),
        modified: Some(1_700_000_000),
    }
}

fn conflict(kind: Kind, replacement: Replacement) -> Conflict {
    Conflict {
        operation: Operation::Copy,
        source: side("/from/photo.jpg", kind, 2_400_000),
        existing: side("/into/photo.jpg", kind, 1_200_000),
        can_merge: kind == Kind::Directory,
        replacement,
        more: true,
    }
}

impl Window {
    #[track_caller]
    fn copying() -> Self {
        let (directory, mut app) = seeded_app("conflict-ui", &[], &[("photo.jpg", b"old")]);
        let now = std::time::Instant::now();
        app.set_control_clock_for_test(now);
        app.set_busy_owned(ui::key("Copying"));
        app.ask(Request::CopyMany {
            from: vec![directory.join("photo.jpg")],
            into: directory.join("elsewhere"),
        });
        let owner = app.take_file_op().identity;
        Self {
            _directory: directory,
            app,
            owner,
            now,
        }
    }

    fn meet(&mut self, conflict: Conflict) -> Receiver<Option<Answer>> {
        let (question, answer) = Question::new(conflict);
        assert!(self.app.worker_event(Event::FileOperation {
            identity: self.owner,
            event: Box::new(Event::Conflict(Box::new(question))),
        }));
        answer
    }

    fn dialog(&self) -> &Dialog {
        self.app.dialog.as_ref().expect("the question is open")
    }

    fn pass(&mut self, time: Duration) {
        self.now += time;
        self.app.expire_status_controls(self.now);
    }

    fn click_button(&mut self, label: &str) {
        let index = self
            .dialog()
            .buttons()
            .iter()
            .position(|button| *button == label)
            .unwrap_or_else(|| panic!("{label} is offered"));
        let area = self.app.layout_now().dialog.unwrap().frame.buttons[index];
        self.app.click_rect(area, 1);
    }
}

#[test]
fn the_question_names_both_items_and_the_keys_start_where_nothing_is_lost() {
    let mut window = Window::copying();
    let answer = window.meet(conflict(Kind::File, Replacement::ToTrash));
    let dialog = window.dialog();
    assert_eq!(dialog.title, "photo.jpg is already here");
    for words in [
        "To be copied:",
        "File · 2.4 MB · changed",
        "/from/photo.jpg",
        "Already there:",
        "File · 1.2 MB · changed",
        "/into/photo.jpg",
        "moves what is already there to Trash",
    ] {
        assert!(
            dialog.message.contains(words),
            "{words}: {}",
            dialog.message
        );
    }
    assert_eq!(
        dialog.buttons(),
        ["Stop", "Skip", "Keep Both", "Replace"],
        "two files have nothing to merge"
    );
    assert_eq!(dialog.key_stop(), Some(DialogStop::Choice(Choice::Skip)));
    assert_eq!(
        window.app.foreground_work_state(),
        Some((window.owner, WorkState::NeedsInput))
    );
    assert_eq!(window.app.busy.as_deref(), Some("Waiting for your answer…"));
    assert!(window.app.press_key(Key::Enter));
    assert_eq!(
        answer.try_recv(),
        Ok(Some(Answer {
            choice: Choice::Skip,
            all: false
        }))
    );
    assert!(window.app.dialog.is_none());
    assert_eq!(window.app.busy.as_deref(), Some("Copying"));
    assert!(window.app.file_operation_pending(), "the copy goes on");
}

#[test]
fn tab_arrows_and_space_reach_every_answer_and_the_box() {
    let mut window = Window::copying();
    let answer = window.meet(conflict(Kind::Directory, Replacement::ToTrash));
    assert_eq!(
        window.dialog().buttons(),
        ["Stop", "Skip", "Keep Both", "Merge", "Replace"]
    );
    let mut walked = Vec::new();
    for _ in 0..6 {
        walked.push(window.dialog().key_stop().unwrap());
        assert!(window.app.press_key(Key::Tab));
    }
    use DialogStop::{Cancel, Checkbox, Choice as Stop};
    assert_eq!(
        walked,
        [
            Stop(Choice::Skip),
            Stop(Choice::KeepBoth),
            Stop(Choice::Merge),
            Stop(Choice::Replace),
            Checkbox,
            Cancel,
        ]
    );
    for _ in 0..9 {
        window.app.press_key(Key::Left);
    }
    assert_eq!(window.dialog().key_stop(), Some(Cancel));
    for _ in 0..9 {
        window.app.press_key(Key::Right);
    }
    assert_eq!(window.dialog().key_stop(), Some(Stop(Choice::Replace)));
    window.app.press_key(Key::Tab);
    window.app.press_char(plain(), " ");
    assert!(window.dialog().apply_all);
    window.app.press_key(Key::Right);
    window.app.press_key(Key::Tab);
    window.app.press_key(Key::Tab);
    assert_eq!(window.dialog().key_stop(), Some(Stop(Choice::KeepBoth)));
    window.app.press_key(Key::Right);
    window.app.press_key(Key::Enter);
    assert_eq!(
        answer.try_recv(),
        Ok(Some(Answer {
            choice: Choice::Merge,
            all: true
        }))
    );
}

#[test]
fn without_trash_replace_is_explained_and_cannot_be_pressed_or_walked_to() {
    let mut window = Window::copying();
    let mut asked = conflict(Kind::File, Replacement::NoTrash);
    asked.more = false;
    let answer = window.meet(asked);
    assert!(window.dialog().message.contains("keeps no Trash"));
    assert!(
        window.dialog().apply_all_label().is_none(),
        "nothing follows"
    );
    window.pass(Duration::from_secs(1));
    window.click_button("Replace");
    assert!(answer.try_recv().is_err() && window.app.dialog.is_some());
    for _ in 0..9 {
        window.app.press_key(Key::Right);
    }
    assert_eq!(
        window.dialog().key_stop(),
        Some(DialogStop::Choice(Choice::KeepBoth))
    );
    window.click_button("Keep Both");
    assert_eq!(answer.try_recv().unwrap().unwrap().choice, Choice::KeepBoth);
}

#[test]
fn a_press_meant_for_the_question_before_answers_nothing() {
    let mut window = Window::copying();
    let first = window.meet(conflict(Kind::File, Replacement::ToTrash));
    window.pass(Duration::from_millis(600));
    window.click_button("Replace");
    assert!(first.try_recv().is_ok());
    let second = window.meet(conflict(Kind::File, Replacement::ToTrash));
    window.click_button("Replace");
    assert!(second.try_recv().is_err(), "too soon to be about this one");
    window.pass(Duration::from_millis(600));
    window.click_button("Replace");
    assert_eq!(second.try_recv().unwrap().unwrap().choice, Choice::Replace);
}

#[test]
fn escape_stop_and_closing_all_end_the_operation_and_hold_nothing() {
    type Leave = fn(&mut Window);
    let ways: [Leave; 4] = [
        |window| {
            window.app.press_key(Key::Escape);
        },
        |window| {
            window.pass(Duration::from_secs(1));
            window.click_button("Stop");
        },
        |window| assert!(!window.app.request_file_close()),
        |window| assert!(window.app.cancel_file_operation()),
    ];
    for leave in ways {
        let mut window = Window::copying();
        let answer = window.meet(conflict(Kind::File, Replacement::ToTrash));
        leave(&mut window);
        assert_eq!(answer.try_recv(), Ok(None));
        assert!(window.app.dialog.is_none());
        assert!(
            window.app.file_operation_pending(),
            "until the worker says so"
        );
        // A question that was already on its way is not put any more.
        let late = window.meet(conflict(Kind::File, Replacement::ToTrash));
        assert_eq!(late.try_recv(), Ok(None));
        assert!(window.app.dialog.is_none());
    }
    let mut window = Window::copying();
    let answer = window.meet(conflict(Kind::File, Replacement::ToTrash));
    drop(window);
    assert!(
        answer.recv().is_err(),
        "a window that is gone holds no worker"
    );
}

#[test]
fn a_question_waits_for_the_dialog_the_person_is_in_and_comes_after_it() {
    let mut window = Window::copying();
    window.app.dialog = Some(Dialog::close_only(
        DialogKind::Notice,
        ui::key("Could not open this file"),
        "something else",
    ));
    let answer = window.meet(conflict(Kind::File, Replacement::ToTrash));
    assert!(window.dialog().conflict().is_none());
    window.app.press_key(Key::Escape);
    assert!(window.dialog().conflict().is_some());
    // What fails to open meanwhile is said after the question, which keeps its place.
    window
        .app
        .worker_event(Event::TerminalOpened(Err("no terminal".into())));
    assert!(window.dialog().conflict().is_some());
    window.app.press_key(Key::Enter);
    assert!(answer.try_recv().is_ok());
    assert_eq!(window.dialog().message, "no terminal");
}

#[test]
fn opening_goes_on_beside_a_copy_and_changing_files_does_not() {
    let mut window = Window::copying();
    window.app.select_named("photo.jpg");
    let commands = window.app.command_table();
    let enabled = |action: ContextMenuAction| commands.get(action as u32).unwrap().enabled;
    for action in [
        ContextMenuAction::Open,
        ContextMenuAction::OpenWith,
        ContextMenuAction::OpenTerminal,
        ContextMenuAction::CopyPath,
    ] {
        assert!(enabled(action), "{action:?}");
    }
    for action in [
        ContextMenuAction::NewFolder,
        ContextMenuAction::Rename,
        ContextMenuAction::Trash,
        ContextMenuAction::PermanentDelete,
    ] {
        assert!(!enabled(action), "{action:?}");
    }
    window.app.press_key(Key::Enter);
    let path = window
        .app
        .take_request_matching("an opening", |request| match request {
            Request::Open { path, .. } => Some(path.clone()),
            _ => None,
        });
    assert!(path.ends_with("photo.jpg"));
    assert_eq!(window.app.busy.as_deref(), Some("Copying"));
    // Its answer leaves the copy's line and its ownership alone.
    window.app.worker_event(Event::Done(Outcome::localized(
        ui::key("Opened pictures in Notepad."),
        false,
        None,
        None,
    )));
    assert_eq!(window.app.busy.as_deref(), Some("Copying"));
    assert!(window.app.file_operation_pending());
    window.app.press_char(control(), "n");
    assert!(window.app.dialog.is_none(), "no second change of files");
    window.app.worker_event(Event::Done(Outcome::localized(
        ui::key("Could not open the picture comparison."),
        true,
        None,
        None,
    )));
    assert!(window.dialog().message.contains("picture comparison"));
}

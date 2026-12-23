//! The question about a taken name, as it stands in File Explorer's own window and in the one that
//! answers another program's file question.
use crate::shell::test::TestWindow;
use crate::{shell, Browser, Event, Explorer, Request};
use seeddesk_app_file_browser::app::{Clip, Question};
use seeddesk_app_file_browser::conflict::{
    Answer, Choice, Conflict, Kind, Operation, Replacement, Side,
};
use seeddesk_app_file_browser::keys::Key;
use seeddesk_app_file_browser::layout;
use seeddesk_app_file_browser::test_support::Directory;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

struct Bench {
    window: TestWindow<Explorer>,
    requests: Receiver<Request>,
    _original_commands: Sender<Request>,
    folder: Directory,
}

impl Bench {
    fn open(answering: bool) -> Self {
        let folder = Directory::new("conflict-window");
        folder.write("holiday.jpg", "old");
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(crate::TITLE, 900, 640),
            |desk, window| {
                if !answering {
                    let path = folder.path.clone();
                    return Explorer::fixture_open(desk, window, path.clone(), path)
                        .expect("a window");
                }
                let mut answering = crate::chooser_window::answering_for_test(&folder.path);
                crate::finish_fixture_listing(&mut answering.chooser.browser);
                answering.resized(900, 640);
                Explorer::start(desk, window, Browser::Answering(Box::new(answering)))
                    .expect("a window")
            },
        );
        window.focus(true).advance(Duration::from_secs(1));
        let (commands, requests) = channel();
        let original =
            window.with(|explorer, _| std::mem::replace(&mut explorer.commands, commands));
        Self {
            window,
            requests,
            _original_commands: original,
            folder,
        }
    }

    /// Paste a file called like the one here, and let the worker meet it.
    fn meet(&mut self, conflict: Conflict) -> Receiver<Option<Answer>> {
        let clip = Clip {
            paths: vec![conflict.source.path.clone()],
            cut: conflict.operation == Operation::Move,
        };
        let id = self.window.window();
        self.window.with(|explorer, desk| {
            let control = seeddesk_ui::TextFieldModifiers {
                control: true,
                ..seeddesk_ui::TextFieldModifiers::default()
            };
            let (_, asked) = explorer.app.window_key(Key::Character, control, Some("v"));
            assert!(asked.is_some());
            assert!(explorer.app.paste_files_from_window(clip));
            desk.redraw(id);
        });
        self.window.turn();
        assert!(self
            .requests
            .try_iter()
            .any(|request| matches!(request, Request::FileOperation(_))));
        self.ask(conflict)
    }

    fn ask(&mut self, conflict: Conflict) -> Receiver<Option<Answer>> {
        let (identity, _) = self
            .window
            .app()
            .app
            .foreground_work_state()
            .expect("the paste runs");
        let (question, answer) = Question::new(conflict);
        self.window.with(|explorer, desk| {
            explorer.worker_event(
                desk,
                Event::FileOperation {
                    identity,
                    event: Box::new(Event::Conflict(Box::new(question))),
                },
            );
        });
        self.window.turn();
        answer
    }

    fn press(&mut self, label: &str) {
        let app = &self.window.app().app;
        let index = app
            .dialog
            .as_ref()
            .expect("the question stands")
            .buttons()
            .iter()
            .position(|button| *button == label)
            .expect("the answer is offered");
        let area = layout::compute(app).dialog.unwrap().frame.buttons[index];
        self.window.click_in(area);
    }

    fn conflict(&self, kind: Kind, replacement: Replacement) -> Conflict {
        let side = |path: &Path, size| Side {
            path: path.to_owned(),
            kind,
            size: (kind == Kind::File).then_some(size),
            modified: Some(1_780_000_000),
        };
        Conflict {
            operation: Operation::Copy,
            source: side(Path::new("/media/camera/holiday.jpg"), 4_210_000),
            existing: side(&self.folder.join("holiday.jpg"), 1_870_000),
            can_merge: kind == Kind::Directory,
            replacement,
            more: true,
        }
    }
}

#[test]
fn both_windows_ask_and_take_the_answer_from_the_pointer_after_a_moment() {
    for answering in [false, true] {
        let mut bench = Bench::open(answering);
        let answer = bench.meet(bench.conflict(Kind::File, Replacement::ToTrash));
        for words in [
            "holiday.jpg is already here",
            "Keep Both",
            "Replace",
            "Skip",
            "Stop",
        ] {
            assert!(
                bench
                    .window
                    .shown_lines()
                    .iter()
                    .any(|(line, _)| line == words),
                "{words} is drawn"
            );
        }
        bench.press("Replace");
        assert!(answer.try_recv().is_err(), "it has only just appeared");
        bench.window.advance(Duration::from_millis(600));
        let checkbox = layout::compute(&bench.window.app().app)
            .dialog
            .unwrap()
            .checkbox_union();
        bench.window.click_in(checkbox);
        bench.press("Replace");
        assert_eq!(
            answer.try_recv(),
            Ok(Some(Answer {
                choice: Choice::Replace,
                all: true
            }))
        );
        assert!(bench.window.app().app.dialog.is_none());
    }
}

#[test]
fn folders_offer_to_merge_and_enter_or_escape_lose_nothing() {
    for answering in [false, true] {
        let mut bench = Bench::open(answering);
        let first = bench.meet(bench.conflict(Kind::Directory, Replacement::ToTrash));
        assert!(bench
            .window
            .shown_lines()
            .iter()
            .any(|(line, _)| line == "Merge"));
        bench.window.press_key(Key::Enter);
        assert_eq!(first.try_recv().unwrap().unwrap().choice, Choice::Skip);
        let second = bench.ask(bench.conflict(Kind::File, Replacement::NoTrash));
        bench.window.press_key(Key::Escape);
        assert_eq!(second.try_recv(), Ok(None));
        assert!(bench.window.is_open(bench.window.window()));
        assert!(bench.window.app().app.dialog.is_none());
    }
}

#[test]
fn the_question_fits_a_small_window_and_reads_with_high_contrast_and_in_german() {
    use seeddesk_app_file_browser::regional;
    use seeddesk_ui::appearance;
    let before = appearance::current();
    let mut contrast = before.clone();
    contrast.preferences.high_contrast = true;
    let german = regional::Preferences {
        language: regional::Language::German,
        ..regional::Preferences::default()
    };
    regional::with_preferences(&german, || {
        let mut bench = Bench::open(false);
        bench.window.change_appearance(contrast);
        bench.window.resize(620, 420);
        let _answer = bench.meet(bench.conflict(Kind::Directory, Replacement::ToTrash));
        let app = &bench.window.app().app;
        let placed = layout::compute(app).dialog.unwrap();
        assert_eq!(placed.frame.buttons.len(), 5);
        let window = app.area();
        for (index, area) in placed.frame.buttons.iter().enumerate() {
            assert_eq!(area.intersect(window), *area, "answer {index}");
            for other in &placed.frame.buttons[index + 1..] {
                assert!(area.intersect(*other).is_empty());
            }
        }
        assert!(!placed.checkbox.is_empty());
        assert!(placed
            .checkbox
            .intersect(placed.frame.buttons[4])
            .is_empty());
        assert!(bench
            .window
            .shown_lines()
            .iter()
            .any(|(line, _)| line == "Zusammenführen"));
    });
    appearance::adopt(before);
}

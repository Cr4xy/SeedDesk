//! App calls through the real shell: declared functions see only checked
//! arguments, answers are checked against their declarations, a picture
//! travels as PNG bytes, a postponed answer arrives later, and commands run
//! only while enabled.

use seeddesk_app_ui::stall::{ApplicationId, SeedDeskComponent};
use serde_json::json;

use super::test::TestWindow;
use super::{Application, Desk, Frame, NoFields, Window, WindowId};
use crate::app_calls::{Answer, Call, Function, Outcome, Pending, Request, Type};
use crate::commands::{Command, Table};
use crate::icon::{CommandIcon, Common};

const PROBE: SeedDeskComponent =
    SeedDeskComponent::Application(ApplicationId::declared("app-call-probe"));

#[derive(Default)]
struct Editor {
    brightness: f64,
    imported: Vec<(String, String)>,
    /// A file `peek` left behind, still open, to see it closes with the call.
    left: Option<Call>,
    later: Option<Pending>,
    ran: Vec<u32>,
    saved: bool,
}

impl Application for Editor {
    type Fields<'a> = NoFields;

    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        frame.pixels().fill(0x20);
    }

    fn commands(&self, _: WindowId) -> Table<u32> {
        Table::new([
            Command::new(1, "Save", Common::Command(CommandIcon::Check)).enabled(!self.saved),
            Command::new(2, "Dark mode", Common::Command(CommandIcon::Help)).checked(true),
        ])
    }

    fn command(&mut self, _: &mut Desk<Self>, _: WindowId, action: u32) -> bool {
        self.ran.push(action);
        if action == 1 {
            self.saved = true;
        }
        true
    }

    fn functions(&self, _: WindowId) -> Vec<Function> {
        vec![
            Function::new("set_brightness", "Make the picture lighter or darker.")
                .parameter(
                    "amount",
                    "From -1, darkest, to 1, lightest.",
                    Type::number(Some(-1.0), Some(1.0)),
                )
                .returns(Type::number(None, None)),
            Function::new("render_frame", "Draw one frame.")
                .parameter("width", "Pixels across.", Type::integer(Some(1), Some(64)))
                .returns(Type::Picture),
            Function::new("compile", "Compile the program; answers when it finishes.")
                .returns(Type::text(200)),
            Function::new("wrong", "Answers with something it did not declare.")
                .returns(Type::Boolean),
            Function::new("discard", "Throw away every edit.").destructive(),
            Function::new("import_audio", "Bring a sound into the library.")
                .parameter("sound", "The sound.", Type::file(&["audio/*"], 64))
                .optional("cover", "Its picture.", Type::file(&["image/png"], 64))
                .optional("title", "What to call it.", Type::text(64)),
            Function::new("peek", "Look at a sound without taking it.").parameter(
                "sound",
                "The sound.",
                Type::file(&["audio/*"], 64),
            ),
        ]
    }

    fn call_function(&mut self, _: &mut Desk<Self>, _: WindowId, call: &Call) -> Answer {
        match call.name() {
            "set_brightness" => {
                self.brightness = call.number("amount").expect("a checked argument");
                Answer::value(self.brightness).with_message("Brightness changed.")
            }
            "render_frame" => {
                let width = call.integer("width").expect("a checked argument") as u32;
                Answer::picture(width, 2, &vec![255; width as usize * 2 * 4])
            }
            "compile" => {
                self.later = Some(call.pending());
                Answer::later()
            }
            "wrong" => Answer::value("yes"),
            "import_audio" => {
                use std::io::Read;
                for parameter in ["sound", "cover"] {
                    if let Some(mut file) = call.file(parameter) {
                        let mut contents = String::new();
                        file.file.read_to_string(&mut contents).unwrap();
                        assert!(call.file(parameter).is_none(), "a file is taken once");
                        self.imported.push((file.name, contents));
                    }
                }
                Answer::done()
            }
            "peek" => {
                self.left = Some(call.clone());
                Answer::done()
            }
            _ => Answer::unknown(call),
        }
    }
}

fn open() -> TestWindow<Editor> {
    TestWindow::open(PROBE, Window::new("Editor", 120, 80), |_, _| {
        Editor::default()
    })
}

fn function(name: &str, arguments: serde_json::Value) -> Request {
    Request::Function {
        function: name.into(),
        arguments: arguments.as_object().unwrap().clone(),
    }
}

#[test]
fn a_window_describes_its_commands_and_functions_with_current_state() {
    let mut window = open();
    let answer = window.app_call(&Request::Describe).unwrap();
    assert_eq!(answer.reply.outcome, Outcome::Done);
    let description = answer.reply.description.unwrap();
    description.validate().unwrap();
    let save = description
        .commands
        .iter()
        .find(|command| command.name == "Save")
        .unwrap();
    assert!(save.enabled && !save.checked);
    assert!(description
        .commands
        .iter()
        .any(|command| command.name == "Dark mode" && command.checked));
    assert_eq!(description.functions.len(), 7);
    assert!(description.function("discard").unwrap().destructive);
}

#[test]
fn functions_see_only_checked_arguments_and_answer_what_they_declare() {
    let mut window = open();
    let changed = window
        .app_call(&function("set_brightness", json!({"amount": -0.25})))
        .unwrap()
        .reply;
    assert_eq!(changed.outcome, Outcome::Done);
    assert_eq!(changed.value, json!(-0.25));
    assert_eq!(changed.message, "Brightness changed.");

    for wrong in [
        json!({"amount": -2}),
        json!({}),
        json!({"amount": 0, "x": 1}),
    ] {
        let refused = window
            .app_call(&function("set_brightness", wrong))
            .unwrap()
            .reply;
        assert_eq!(refused.outcome, Outcome::Refused);
    }
    assert_eq!(window.app_mut().brightness, -0.25, "a refused call ran");

    let mismatched = window
        .app_call(&function("wrong", json!({})))
        .unwrap()
        .reply;
    assert_eq!(mismatched.outcome, Outcome::Failed);
    assert!(mismatched
        .message
        .contains("does not match its declaration"));
    let missing = window
        .app_call(&function("no_such_thing", json!({})))
        .unwrap()
        .reply;
    assert_eq!(missing.outcome, Outcome::Refused);
}

#[test]
fn a_picture_returns_as_a_png_of_the_size_it_declares() {
    let mut window = open();
    let answer = window
        .app_call(&function("render_frame", json!({"width": 3})))
        .unwrap();
    assert_eq!(answer.reply.outcome, Outcome::Done);
    let picture = answer.reply.picture.unwrap();
    assert_eq!((picture.width, picture.height), (3, 2));
    let png = answer.picture.unwrap();
    assert_eq!(seeddesk_ui::app_calls::png_dimensions(&png), Some((3, 2)));
}

#[test]
fn a_postponed_function_answers_later_exactly_once() {
    let mut window = open();
    assert!(window.app_call(&function("compile", json!({}))).is_none());
    assert!(window.answered_call().is_none());
    let pending = window.app_mut().later.take().unwrap();
    window.with(|_, desk| desk.answer(pending, Answer::value("2 warnings")));
    let answer = window.answered_call().unwrap();
    assert_eq!(answer.reply.value, json!("2 warnings"));
    assert!(window.answered_call().is_none());
}

#[test]
fn commands_run_only_while_enabled_and_never_twice() {
    let mut window = open();
    let ran = window
        .app_call(&Request::Command { command: 1 })
        .unwrap()
        .reply;
    assert_eq!(ran.outcome, Outcome::Done);
    assert_eq!(ran.message, "Ran Save.");
    let again = window
        .app_call(&Request::Command { command: 1 })
        .unwrap()
        .reply;
    assert_eq!(again.outcome, Outcome::Refused);
    assert!(again.message.contains("not available"));
    assert_eq!(window.app_mut().ran, vec![1]);
}

fn passed(contents: &str) -> std::fs::File {
    use std::io::{Seek, Write};
    let mut file = std::fs::File::from(
        rustix::fs::memfd_create("app-call-file", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.write_all(contents.as_bytes()).unwrap();
    file.rewind().unwrap();
    file
}

#[test]
fn a_function_takes_each_file_passed_to_its_file_parameters() {
    let mut window = open();
    let answer = window
        .app_call_with_files(
            &function(
                "import_audio",
                json!({"sound": 1, "cover": 0, "title": "Rain"}),
            ),
            vec![
                (passed("pixels"), "cover.png", 6),
                (passed("drops"), "rain.ogg", 5),
            ],
        )
        .unwrap();
    assert_eq!(
        answer.reply.outcome,
        Outcome::Done,
        "{}",
        answer.reply.message
    );
    assert_eq!(
        window.app_mut().imported,
        [
            ("rain.ogg".to_owned(), "drops".to_owned()),
            ("cover.png".to_owned(), "pixels".to_owned())
        ]
    );
}

type RefusedCase<'a> = (
    serde_json::Value,
    Vec<(std::fs::File, &'a str, u64)>,
    &'a str,
);

#[test]
fn files_that_do_not_match_the_declaration_refuse_the_call_before_it_runs() {
    let mut window = open();
    let sound = || passed("drops");
    let cases: Vec<RefusedCase<'_>> = vec![
        (
            json!({"sound": 0}),
            vec![(passed("x"), "clip.mp4", 1)],
            "video/mp4",
        ),
        (
            json!({"sound": 0}),
            vec![(passed(&"x".repeat(65)), "long.ogg", 65)],
            "at most 64",
        ),
        (
            json!({"sound": 0}),
            vec![(sound(), "rain.ogg", 4)],
            "did not arrive",
        ),
        (json!({"sound": 0}), Vec::new(), "no file arrived"),
        (
            json!({"sound": "/home/rain.ogg"}),
            vec![(sound(), "rain.ogg", 5)],
            "no file arrived",
        ),
        (
            json!({}),
            vec![(sound(), "rain.ogg", 5)],
            "needs the argument sound",
        ),
    ];
    for (arguments, files, expected) in cases {
        let answer = window
            .app_call_with_files(&function("import_audio", arguments.clone()), files)
            .unwrap();
        assert_eq!(answer.reply.outcome, Outcome::Refused, "{arguments}");
        assert!(
            answer.reply.message.contains(expected),
            "{arguments}: {}",
            answer.reply.message
        );
    }
    assert!(window.app_mut().imported.is_empty());

    let answer = window
        .app_call_with_files(&Request::Describe, vec![(sound(), "rain.ogg", 5)])
        .unwrap();
    assert_eq!(answer.reply.outcome, Outcome::Refused);
}

#[test]
fn a_file_the_function_does_not_take_closes_with_the_call() {
    let mut window = open();
    let file = passed("drops");
    let answer = window
        .app_call_with_files(
            &function("peek", json!({"sound": 0})),
            vec![(file, "rain.ogg", 5)],
        )
        .unwrap();
    assert_eq!(answer.reply.outcome, Outcome::Done);
    let kept = window.app_mut().left.take().expect("peek kept its call");
    let held = std::sync::Arc::clone(&kept.files);
    assert_eq!(
        held.lock().unwrap().len(),
        1,
        "the untaken file is still held"
    );
    drop(kept);
    assert_eq!(
        std::sync::Arc::strong_count(&held),
        1,
        "nothing but this test holds the call's files now"
    );
    drop(held);
}

#[derive(Default)]
struct Talkative {
    later: Option<Pending>,
}

impl Application for Talkative {
    type Fields<'a> = NoFields;

    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        frame.pixels().fill(0x20);
    }

    fn functions(&self, _: WindowId) -> Vec<Function> {
        vec![
            Function::new("explain", "Say everything that is wrong.").returns(Type::Boolean),
            Function::new("fail", "Fail at length.").returns(Type::Boolean),
            Function::new("explain_later", "Say it after a while.").returns(Type::Boolean),
        ]
    }

    fn call_function(&mut self, _: &mut Desk<Self>, _: WindowId, call: &Call) -> Answer {
        match call.name() {
            "explain" => Answer::value(true).with_message(long_message()),
            "fail" => Answer::failed(long_message()).rest_from("problems"),
            "explain_later" => {
                self.later = Some(call.pending());
                Answer::later()
            }
            _ => Answer::unknown(call),
        }
    }
}

fn long_message() -> String {
    "é1".repeat(1_500)
}

#[test]
fn an_overlong_message_is_cut_at_a_character_and_says_how_much_more_there_was() {
    use seeddesk_ui::app_calls::MAX_MESSAGE_CHARS;
    let mut window = TestWindow::open(PROBE, Window::new("Talkative", 120, 80), |_, _| {
        Talkative::default()
    });
    let explained = window
        .app_call(&function("explain", json!({})))
        .unwrap()
        .reply;
    assert_eq!(explained.outcome, Outcome::Done);
    assert_eq!(explained.value, json!(true));
    assert_eq!(explained.message.chars().count(), MAX_MESSAGE_CHARS);
    let note = "more characters; call the window's diagnostics function for all of them)";
    assert!(explained.message.ends_with(note), "{}", explained.message);
    let (kept, rest) = explained.message.split_once("… (").unwrap();
    assert!(long_message().starts_with(kept));
    let more: usize = rest.split(' ').next().unwrap().parse().unwrap();
    assert_eq!(kept.chars().count() + more, 3_000);

    let failed = window.app_call(&function("fail", json!({}))).unwrap().reply;
    assert_eq!(failed.outcome, Outcome::Failed);
    assert_eq!(failed.message.chars().count(), MAX_MESSAGE_CHARS);
    assert!(failed
        .message
        .ends_with("more characters; call `problems` for all of them)"));

    assert!(window
        .app_call(&function("explain_later", json!({})))
        .is_none());
    let pending = window.app_mut().later.take().unwrap();
    window.with(|_, desk| {
        desk.answer(
            pending,
            Answer::value(false)
                .with_message(long_message())
                .rest_from("problems"),
        );
    });
    let later = window.answered_call().unwrap().reply;
    assert_eq!(later.outcome, Outcome::Done);
    assert_eq!(later.value, json!(false));
    assert_eq!(later.message.chars().count(), MAX_MESSAGE_CHARS);
}

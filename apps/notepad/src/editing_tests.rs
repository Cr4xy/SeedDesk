//! Keys and commands that edit or move through the text, driven through the app and a real window.
use crate::app::snapshot::{Item, Request, Text};
use crate::app::{App, Command, Key, ScratchStore};
use crate::document::{Cursor, Document, LineEnding, Motion};
use crate::test_support::{comparing_app, named, open_window, shifted, shortcut, type_text};
use crate::Notepad;
use seeddesk_app_window::shell::test::{TestWindow, CTRL, SHIFT};
use seeddesk_app_window::shell::Keysym;
use seeddesk_ui::composition::{Context, Purpose, Target, Transaction, Update};

fn app_with(name: &str, text: &str, cursors: Vec<Cursor>) -> (App, ScratchStore) {
    let (mut app, scratch) = App::scratch(name);
    app.tabs[0].document = Document::new(text, LineEnding::Lf);
    app.tabs[0].document.set_cursors(cursors);
    (app, scratch)
}

fn text(app: &App) -> &str {
    app.tabs[app.active].document.text()
}

fn cursors(app: &App) -> Vec<Cursor> {
    app.tabs[app.active].document.cursors()
}

fn at(offsets: &[usize]) -> Vec<Cursor> {
    offsets.iter().copied().map(Cursor::at).collect()
}

#[test]
fn indent_commands_act_on_the_line_of_every_bare_caret() {
    let (mut app, _scratch) = app_with("indent-bare", "a\nbb\nc", at(&[3, 0]));
    app.run_command(Command::IndentLines);
    assert!(!app.authoring_pending(), "a few lines change at once");
    assert_eq!(text(&app), "\ta\n\tbb\nc");
    assert_eq!(cursors(&app), at(&[5, 1]), "each caret keeps its place");
    assert_eq!(app.text_tool_words().as_deref(), Some("Indented 2 lines"));
    app.run_command(Command::UnindentLines);
    assert_eq!(text(&app), "a\nbb\nc");
    assert_eq!(cursors(&app), at(&[3, 0]));
    app.run_command(Command::Undo);
    assert_eq!(text(&app), "\ta\n\tbb\nc", "each command is one step");
    app.run_command(Command::Undo);
    assert_eq!(text(&app), "a\nbb\nc");
    assert!(!app.command_enabled(Command::Undo));
}

#[test]
fn indent_commands_reach_empty_lines_and_lines_shared_by_carets_once() {
    let (mut app, _scratch) = app_with("indent-empty", "", at(&[0]));
    app.run_command(Command::IndentLines);
    assert_eq!((text(&app), cursors(&app)), ("\t", at(&[1])));

    let mixed = vec![Cursor::at(1), Cursor::at(2), Cursor::selecting(4, 7)];
    let (mut app, _scratch) = app_with("indent-shared", "abc\nde\nf\n", mixed);
    app.run_command(Command::IndentLines);
    assert_eq!(
        text(&app),
        "\tabc\n\tde\nf\n",
        "a selection ending at a line's start leaves that line alone"
    );
    assert_eq!(
        cursors(&app),
        vec![Cursor::at(2), Cursor::at(3), Cursor::selecting(6, 9)]
    );
}

#[test]
fn tab_types_a_tab_until_a_selection_spans_lines() {
    let (mut app, _scratch) = app_with("tab-caret", "ab", at(&[1]));
    app.key(&named(Key::Tab));
    assert_eq!(text(&app), "a\tb");

    let (mut app, _scratch) = app_with("tab-one-line", "abc\nd", vec![Cursor::selecting(1, 2)]);
    app.key(&named(Key::Tab));
    assert_eq!(text(&app), "a\tc\nd", "a selection in one line is replaced");

    let (mut app, _scratch) = app_with("tab-lines", "ab\ncd\ne", vec![Cursor::selecting(4, 1)]);
    app.key(&named(Key::Tab));
    app.key(&named(Key::Tab));
    assert_eq!(text(&app), "\t\tab\n\t\tcd\ne");
    assert_eq!(cursors(&app), vec![Cursor::selecting(8, 3)]);
    app.key(&shifted(Key::Tab));
    assert_eq!(text(&app), "\tab\n\tcd\ne");
    app.run_command(Command::Undo);
    app.run_command(Command::Undo);
    app.run_command(Command::Undo);
    assert_eq!(text(&app), "ab\ncd\ne");
    assert_eq!(cursors(&app), vec![Cursor::selecting(4, 1)]);

    let mixed = vec![Cursor::selecting(0, 4), Cursor::at(6)];
    let (mut app, _scratch) = app_with("tab-mixed", "ab\ncd\ne", mixed);
    app.key(&named(Key::Tab));
    assert_eq!(
        text(&app),
        "\tab\n\tcd\n\te",
        "one selection over lines indents at every caret"
    );
}

#[test]
fn shift_tab_always_unindents() {
    let (mut app, _scratch) = app_with("untab-caret", "\t\tab\n      c", at(&[4, 12]));
    app.key(&shifted(Key::Tab));
    assert_eq!(text(&app), "\tab\n  c");
    assert_eq!(cursors(&app), at(&[3, 7]));

    let (mut app, _scratch) = app_with("untab-one-line", "\tabc", vec![Cursor::selecting(2, 3)]);
    app.key(&shifted(Key::Tab));
    assert_eq!(text(&app), "abc");
    assert_eq!(cursors(&app), vec![Cursor::selecting(1, 2)]);
    app.run_command(Command::Undo);
    let revision = app.tabs[0].document.revision();
    app.run_command(Command::Redo);
    app.key(&shifted(Key::Tab));
    assert_eq!(text(&app), "abc", "nothing is left to take away");
    assert_eq!(app.tabs[0].document.revision(), revision + 1);
    assert!(app.command_enabled(Command::Undo));
    app.run_command(Command::Undo);
    assert_eq!(text(&app), "\tabc", "and it left no empty step behind");
}

#[test]
fn a_large_selection_is_indented_by_the_worker_with_the_same_result() {
    let source = "some words\n".repeat(8 * 1024);
    let all = vec![Cursor::selecting(0, source.len())];
    let (mut app, _scratch) = app_with("tab-large", &source, all.clone());
    app.key(&named(Key::Tab));
    assert!(app.authoring_pending());
    assert_eq!(text(&app), source);
    app.key(&shifted(Key::Tab));
    app.tick(std::time::Instant::now());
    assert!(!app.authoring_pending());
    assert_eq!(
        text(&app),
        "\tsome words\n".repeat(8 * 1024),
        "a press while the worker is busy changes nothing"
    );
    app.run_command(Command::Undo);
    assert_eq!(text(&app), source);
    assert_eq!(cursors(&app), all);
}

#[test]
fn tab_leaves_the_text_alone_while_a_field_has_the_keys() {
    let lines = vec![Cursor::selecting(0, 4)];
    let (mut app, _scratch) = app_with("tab-find", "\tab\n\tcd", lines);
    for key in [shifted(Key::Tab), named(Key::Tab)] {
        app.open_find();
        assert!(app.typing_in_find());
        app.key(&key);
        assert!(!app.typing_in_find(), "the box hands the typing back");
    }
    app.run_command(Command::Rename);
    assert!(app.modal.is_some());
    app.key(&shifted(Key::Tab));
    app.key(&named(Key::Tab));
    assert_eq!(text(&app), "\tab\n\tcd");
    assert!(!app.command_enabled(Command::Undo));
}

#[test]
fn the_window_routes_bracket_shortcuts_and_the_back_tab_key() {
    let (app, _scratch) = app_with("indent-keys", "ab\ncd", at(&[1]));
    let mut window = open_window(app);
    window.focus(true);
    window.chord(CTRL, Keysym::bracketright);
    assert_eq!(text(&window.app().app), "\tab\ncd");
    window.chord(CTRL, Keysym::bracketright);
    assert_eq!(text(&window.app().app), "\t\tab\ncd", "it repeats at once");
    window.chord(CTRL, Keysym::bracketleft);
    assert_eq!(text(&window.app().app), "\tab\ncd");
    window.chord(SHIFT, Keysym::ISO_Left_Tab);
    assert_eq!(text(&window.app().app), "ab\ncd");
    window.key(Keysym::Tab);
    assert_eq!(text(&window.app().app), "a\tb\ncd");
}

#[test]
fn no_two_commands_answer_to_the_same_shortcut() {
    let (app, _scratch) = App::scratch("shortcut-collisions");
    let table = app.command_table();
    for (index, entry) in table.commands.iter().enumerate() {
        for shortcut in &entry.shortcuts {
            for other in &table.commands[index + 1..] {
                assert!(
                    !other.shortcuts.contains(shortcut),
                    "{} is both {} and {}",
                    shortcut.label(),
                    entry.name,
                    other.name
                );
            }
        }
    }
    for (letter, command) in [(']', Command::IndentLines), ('[', Command::UnindentLines)] {
        let entry = table.matching_press(&shortcut(letter)).unwrap();
        assert_eq!(entry.action, command);
    }
}

#[test]
fn one_pasted_character_never_joins_the_typing_around_it() {
    let (mut app, _scratch) = app_with("paste-one", "", at(&[0]));
    type_text(&mut app, "ab");
    app.paste_for_test("X");
    type_text(&mut app, "cd");
    assert_eq!(text(&app), "abXcd");
    for left in ["abX", "ab", ""] {
        app.run_command(Command::Undo);
        assert_eq!(text(&app), left);
    }
}

#[test]
fn pasting_at_several_carets_keeps_every_blank_line() {
    for (paste, expected) in [
        ("x\ny\n", "xa\nyb"),
        ("x\n\n", "xa\nb"),
        ("\n\n", "a\nb"),
        ("x\r\n\r\n", "xa\nb"),
        ("x\ny\n\n", "x\ny\n\na\nx\ny\n\nb"),
    ] {
        let (mut app, _scratch) = app_with("paste-blank", "a\nb", at(&[0, 2]));
        app.paste_for_test(paste);
        assert_eq!(text(&app), expected, "{paste:?}");
    }
}

#[test]
fn a_composed_line_break_is_stored_as_the_document_keeps_it() {
    let mut document = Document::new("a\r\nb", LineEnding::CrLf);
    document.set_cursors(at(&[1, 3]));
    let context = Context {
        target: Target {
            identity: 1,
            revision: 0,
        },
        purpose: Purpose::Normal,
        sensitive: false,
        cursor_rectangle: Default::default(),
        surrounding: None,
    };
    let transaction = Transaction {
        target: context.target,
        serial: 1,
        update: Update {
            commit: Some("é\r\nz\rt".into()),
            ..Update::default()
        },
    };
    document.apply_composition(&context, &transaction).unwrap();
    assert_eq!(document.text(), "aé\nz\rt\nbé\nz\rt");
    assert_eq!(document.cursors(), at(&[7, 15]));
    assert_eq!(document.file_text(), "aé\r\nz\rt\r\nbé\r\nz\rt");
    assert!(document.undo());
    assert_eq!(document.text(), "a\nb");
}

const BIDI: &str = "abc אבג def\nשלום 12 x\nend";

/// The carets `keysym` visits, starting from `start`, in the text `caret` reads.
fn visits(
    window: &mut TestWindow<Notepad>,
    keysym: Keysym,
    presses: usize,
    caret: fn(&App) -> usize,
) -> Vec<usize> {
    (0..presses)
        .map(|_| {
            window.key(keysym);
            caret(&window.app().app)
        })
        .collect()
}

fn draft_caret(app: &App) -> usize {
    app.tabs[app.active].document.caret()
}

fn reference_caret(app: &App) -> usize {
    let comparison = app.tabs[app.active].comparison.as_ref();
    comparison.expect("a comparison").left.caret()
}

fn editable(source: &str, start: usize) -> (TestWindow<Notepad>, ScratchStore) {
    let (app, scratch) = app_with("visual-editable", source, at(&[start]));
    let mut window = open_window(app);
    window.focus(true);
    (window, scratch)
}

/// `source` as captured text in a temporary window, which nothing can be typed into.
fn captured(source: &str, start: usize) -> TestWindow<Notepad> {
    let mut app = App::start(crate::store::Store::unkept()).unwrap();
    app.open_item(Item::Text(Text {
        name: "words.txt".into(),
        subtitle: "/work/words.txt".into(),
        text: source.into(),
        line: None,
    }))
    .unwrap();
    assert!(app.viewer() && app.tabs[0].snapshot.is_some());
    app.tabs[0].document.set_cursors(at(&[start]));
    let mut window = open_window(app);
    window.focus(true);
    window
}

#[test]
fn arrows_in_captured_text_move_as_they_do_in_an_editable_one() {
    let long = "אבג abc ".repeat(60);
    for source in [BIDI, long.as_str()] {
        for (keysym, start) in [
            (Keysym::Right, 0),
            (Keysym::Left, source.len()),
            (Keysym::Down, 0),
            (Keysym::Up, source.len()),
        ] {
            let (mut window, _scratch) = editable(source, start);
            let expected = visits(&mut window, keysym, 24, draft_caret);
            if matches!(keysym, Keysym::Right | Keysym::Left) {
                let mut logical = Document::new(source, LineEnding::Lf);
                logical.place_caret(start, false);
                let motion = if keysym == Keysym::Right {
                    Motion::Right
                } else {
                    Motion::Left
                };
                let logical: Vec<_> = (0..24)
                    .map(|_| {
                        logical.move_caret(motion, false);
                        logical.caret()
                    })
                    .collect();
                assert_ne!(expected, logical, "the text tells the two orders apart");
            }
            let mut window = captured(source, start);
            assert_eq!(
                visits(&mut window, keysym, 24, draft_caret),
                expected,
                "{keysym:?}"
            );
            window.key(Keysym::Delete).key(Keysym::BackSpace);
            window.chord(SHIFT, Keysym::ISO_Left_Tab).type_text("no");
            assert_eq!(text(&window.app().app), source, "it stays read only");
        }
    }
}

#[test]
fn arrows_in_the_reference_move_as_they_do_in_an_editable_text() {
    for keysym in [Keysym::Right, Keysym::Down] {
        let (mut window, _scratch) = editable(BIDI, 0);
        let expected = visits(&mut window, keysym, 24, draft_caret);

        // The other side lacks the second line and has one more, so both show empty rows.
        let (app, _scratch, _path) = comparing_app(
            "visual-reference",
            "words.txt",
            BIDI,
            "abc אבג def\nend\nmore",
        );
        let mut window = open_window(app);
        window.focus(true).key(Keysym::F6);
        assert!(window.app().app.reference_has_focus());
        let draft = text(&window.app().app).to_owned();
        let draft_at = draft_caret(&window.app().app);
        assert_eq!(visits(&mut window, keysym, 24, reference_caret), expected);
        assert_eq!(draft_caret(&window.app().app), draft_at);
        window.chord(SHIFT, Keysym::Up);
        assert!(window.app().app.reference_selected_text().is_some());
        window.type_text("no").key(Keysym::Tab);
        let app = &window.app().app;
        let reference = &app.tabs[app.active].comparison.as_ref().unwrap().left;
        assert_eq!(reference.text(), BIDI);
        assert_eq!(text(app), draft);
    }
}

#[test]
fn arrows_step_over_the_empty_rows_of_a_comparison() {
    let mut app = App::start(crate::store::Store::unkept()).unwrap();
    app.open_item(Item::Comparison(Request {
        path: "example.rs".into(),
        against: "Against main".into(),
        diff: "@@ -1,5 +1,2 @@\n a\n-b\n-c\n d\n-e\n".into(),
    }))
    .unwrap();
    let source = text(&app).to_owned();
    assert!(source.ends_with("a\nd"), "{source:?}");
    let first = source.len() - 3;
    app.tabs[0].document.set_cursors(at(&[first]));
    let mut window = open_window(app);
    window.focus(true);
    for (keysym, offset) in [
        (Keysym::Down, 2),
        (Keysym::Up, 0),
        (Keysym::Right, 1),
        (Keysym::Right, 2),
        (Keysym::Left, 1),
        (Keysym::Page_Down, 3),
        (Keysym::Down, 3),
    ] {
        window.key(keysym);
        assert_eq!(draft_caret(&window.app().app), first + offset, "{keysym:?}");
    }
}

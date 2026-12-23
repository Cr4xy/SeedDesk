//! Going to a line, reopening tabs, line and several-caret commands, zoom, and the menus of the
//! text and of the tabs, driven through a real window.
use super::*;
use crate::app::context_menu::ContextMenu;
use crate::test_support::{
    comparing_app, open_file, open_viewer, open_window, open_window_sized, opened_app,
    with_language,
};
use crate::Notepad;
use seeddesk_app_services::regional::Language;
use seeddesk_app_window::shell::test::{TestWindow, ALT, CTRL, CTRL_SHIFT, SHIFT};
use seeddesk_app_window::shell::{Application, Keysym, Modifiers, BTN_RIGHT};

const CTRL_ALT: Modifiers = Modifiers { alt: true, ..CTRL };

fn numbered(count: usize) -> String {
    (1..=count)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn focused(app: App) -> TestWindow<Notepad> {
    let mut window = open_window(app);
    window.focus(true);
    window
}

fn app(window: &TestWindow<Notepad>) -> &App {
    &window.app().app
}

fn front(window: &TestWindow<Notepad>) -> &Tab {
    app(window).active_tab().expect("a tab in front")
}

fn text(window: &TestWindow<Notepad>) -> &str {
    front(window).document.text()
}

/// The caret as the readout counts it: its line and column from one.
fn place(window: &TestWindow<Notepad>) -> (usize, usize) {
    let document = front(window).searched();
    (
        document.position_of(document.caret()).line + 1,
        document.caret_column() + 1,
    )
}

fn titles(window: &TestWindow<Notepad>) -> Vec<String> {
    app(window)
        .tabs
        .iter()
        .map(|tab| tab.record.title())
        .collect()
}

fn status(window: &TestWindow<Notepad>) -> String {
    app(window).status_words().text
}

fn caret_shown(window: &TestWindow<Notepad>) -> bool {
    let app = app(window);
    let row = front(window).row_of(front(window).document.caret());
    (app.scroll_row.offset()..app.scroll_row.offset() + app.viewport_rows).contains(&row)
}

/// Let what a key asked the file reader for arrive, and the window take it in.
fn arrive(window: &mut TestWindow<Notepad>) {
    window.app_mut().app.finish_open_for_test();
    window.turn();
}

fn right_click(window: &mut TestWindow<Notepad>, x: f64, y: f64) {
    window.move_to(x, y).press(BTN_RIGHT).release(BTN_RIGHT);
}

/// The middle of a character cell of the editor, in a window at scale one.
fn cell(window: &TestWindow<Notepad>, row: i32, column: i32) -> (f64, f64) {
    let layout = &window.app().layout;
    (
        f64::from(layout.text.x + column * layout.advance) + f64::from(layout.advance) * 0.4,
        f64::from(layout.text.y + row * layout.line_height + layout.line_height / 2),
    )
}

fn tab_at(window: &TestWindow<Notepad>, index: usize) -> (f64, f64) {
    window.app().layout.tabs.slots[index].label.middle()
}

fn menu(window: &TestWindow<Notepad>) -> &ContextMenu {
    app(window).context_menu.as_ref().expect("an open menu")
}

/// Every choice of the open menu, with whether it can be made; a rule is an empty label.
fn choices(window: &TestWindow<Notepad>) -> Vec<(&str, bool)> {
    menu(window)
        .rows
        .iter()
        .map(|row| {
            row.item()
                .map_or(("", false), |item| (item.label.as_str(), item.enabled))
        })
        .collect()
}

fn offered(window: &TestWindow<Notepad>, label: &str) -> bool {
    choices(window)
        .into_iter()
        .find(|(choice, _)| *choice == label)
        .unwrap_or_else(|| panic!("{label} is on the menu"))
        .1
}

fn choose(window: &mut TestWindow<Notepad>, label: &str) {
    let at = choices(window)
        .iter()
        .position(|(choice, _)| *choice == label)
        .unwrap_or_else(|| panic!("{label} is on the menu"));
    let area = window
        .app()
        .layout
        .menu
        .as_ref()
        .expect("a placed menu")
        .rows[at];
    window.click_in(area);
}

#[test]
fn go_to_line_moves_the_caret_and_shows_the_line() {
    let (app_, _scratch, _) = opened_app("go-to-line", "long.txt", numbered(400));
    let mut window = focused(app_);
    window.chord(CTRL, Keysym::l);
    assert!(
        matches!(&app(&window).modal, Some(Modal::Name(prompt)) if prompt.title == "Go to line")
    );
    window.type_text("250").key(Keysym::Return);
    assert!(app(&window).modal.is_none());
    assert_eq!(place(&window), (250, 1));
    assert!(caret_shown(&window));
    let top = app(&window).scroll_row.offset();
    assert!(
        top > 200 && top < 249,
        "lines before it are shown too: {top}"
    );

    window
        .chord(CTRL, Keysym::l)
        .type_text("252:6")
        .key(Keysym::Return);
    assert_eq!(place(&window), (252, 6));
    assert_eq!(
        app(&window).scroll_row.offset(),
        top,
        "it was on the window"
    );

    // Past the end is the end, of the text and of a line.
    window
        .chord(CTRL, Keysym::l)
        .type_text("9999:99")
        .key(Keysym::Return);
    assert_eq!(place(&window), (400, 9));
    assert!(caret_shown(&window));
    assert_eq!(text(&window), numbered(400));
    assert!(!front(&window).document.is_modified());
}

#[test]
fn go_to_line_says_what_it_cannot_read_and_keeps_the_panel_open() {
    let (app_, _scratch, _) = opened_app("go-to-nowhere", "long.txt", numbered(30));
    let mut window = focused(app_);
    window
        .chord(CTRL, Keysym::l)
        .type_text("0")
        .key(Keysym::Return);
    let complaint = |window: &TestWindow<Notepad>| match &app(window).modal {
        Some(Modal::Name(prompt)) => prompt.complaint.clone(),
        _ => panic!("the panel stays"),
    };
    let said = complaint(&window).expect("a complaint");
    assert!(said.contains("1 or more"), "{said}");
    assert_eq!(place(&window), (1, 1));

    // The panel keeps its own words when the language changes under it.
    with_language(Language::German, || {
        window.with(|notepad, desk| notepad.appearance_changed(desk, true));
        let Some(Modal::Name(prompt)) = &app(&window).modal else {
            panic!("the panel stays");
        };
        assert_eq!(prompt.title, "Gehe zu Zeile");
        assert!(prompt.detail.contains("bis 30"), "{}", prompt.detail);
        assert_eq!(prompt.accept_label(), "Los");
        assert!(prompt.complaint.as_ref().unwrap().contains("ab 1"));
    });
    with_language(Language::English, || {
        window.with(|notepad, desk| notepad.appearance_changed(desk, true));
    });
    window
        .key(Keysym::BackSpace)
        .type_text("x")
        .key(Keysym::Return);
    assert!(complaint(&window).is_some());
    window.key(Keysym::Escape);
    assert!(app(&window).modal.is_none());
    assert_eq!(place(&window), (1, 1));
}

#[test]
fn pressing_the_caret_readout_asks_for_a_line_also_in_a_viewer() {
    let mut window = open_viewer(None);
    window
        .app
        .open_item(snapshot::Item::Text(snapshot::Text {
            name: "words.txt".into(),
            subtitle: "/work/words.txt".into(),
            text: numbered(300),
            line: None,
        }))
        .unwrap();
    window.focus(true);
    let readout = window.app().layout.caret_readout;
    let (x, y) = readout.middle();
    let said = window.inspect(x, y).expect("the readout answers");
    let node = said["nodes"].as_array().unwrap().last().unwrap();
    assert_eq!(node["role"], "button");
    assert!(node["label"].as_str().unwrap().contains("Go to line"));
    window.hover(readout);
    assert_eq!(
        app(&window).hovered_button_state(),
        Some(ButtonState::Hovered)
    );
    window.click_in(readout);
    window.type_text("120").key(Keysym::Return);
    assert_eq!(place(&window), (120, 1));
    assert!(caret_shown(&window));
    assert!(app(&window).caret_readout().starts_with("Ln 120, Col 1"));
}

#[test]
fn go_to_line_works_on_the_side_of_a_comparison_that_has_the_keyboard() {
    let (app_, _scratch, _) = comparing_app(
        "go-to-reference",
        "c.txt",
        &numbered(200),
        &numbered(200).replace("line 5\n", ""),
    );
    let mut window = focused(app_);
    let draft = front(&window).document.caret();
    window.key(Keysym::F6);
    window
        .chord(CTRL, Keysym::l)
        .type_text("150:3")
        .key(Keysym::Return);
    assert!(app(&window).reference_has_focus());
    assert_eq!(place(&window), (150, 3));
    assert!(app(&window).caret_readout().starts_with("Ln 150, Col 3"));
    assert_eq!(front(&window).document.caret(), draft);
    let top = app(&window).scroll_row.offset();
    assert!((top..top + app(&window).viewport_rows).contains(&149));
}

#[test]
fn go_to_line_scrolls_a_rendered_page_to_the_line() {
    let source: String = (1..=200).map(|n| format!("Paragraph {n}\n\n")).collect();
    let (app_, _scratch, _) = opened_app("go-to-rendered", "page.md", source);
    let mut window = focused(app_);
    window.app_mut().app.run_command(Command::RenderMarkdown);
    window.turn();
    window
        .chord(CTRL, Keysym::l)
        .type_text("201")
        .key(Keysym::Return);
    let tab = front(&window);
    assert!(tab.rendering());
    let line = tab.page().unwrap().line_at_y(tab.markdown_scroll.pixels());
    assert!((line - 200.0).abs() < 2.0, "{line}");
}

#[test]
fn a_closed_file_comes_back_with_its_caret_and_its_view() {
    let (mut app_, scratch, path) = opened_app("reopen-file", "one.txt", numbered(300));
    open_file(&mut app_, &scratch, "two.txt", "two");
    app_.select_tab(1);
    let mut window = focused(app_);
    window
        .chord(CTRL, Keysym::l)
        .type_text("200:4")
        .key(Keysym::Return);
    let top = app(&window).scroll_row.offset();
    window.chord(CTRL, Keysym::w);
    assert_eq!(titles(&window), ["Untitled", "two.txt"]);

    window.chord(CTRL_SHIFT, Keysym::T);
    arrive(&mut window);
    assert!(
        matches!(&front(&window).record.backing, Backing::File { path: open } if *open == path)
    );
    assert_eq!(place(&window), (200, 4));
    assert_eq!(app(&window).scroll_row.offset(), top);
    assert!(!app(&window).command_enabled(Command::ReopenClosedTab));
    let count = app(&window).tabs.len();
    window.chord(CTRL_SHIFT, Keysym::T);
    assert_eq!(app(&window).tabs.len(), count, "nothing is left to reopen");
}

#[test]
fn closed_tabs_come_back_latest_first_and_open_ones_are_passed_over() {
    let (mut app_, scratch, first) = opened_app("reopen-order", "a.txt", "a");
    let second = open_file(&mut app_, &scratch, "b.txt", "b");
    let third = open_file(&mut app_, &scratch, "c.txt", "c");
    let mut window = focused(app_);
    for path in [&first, &second, &third] {
        let app = &mut window.app_mut().app;
        let index = app
            .tabs
            .iter()
            .position(
                |tab| matches!(&tab.record.backing, Backing::File { path: open } if open == path),
            )
            .unwrap();
        app.close_tab(index);
    }
    // The second file is opened again some other way, and the third is gone from the disk.
    window.app_mut().app.open_path(&second);
    arrive(&mut window);
    std::fs::remove_file(&third).unwrap();
    window.chord(CTRL_SHIFT, Keysym::T);
    arrive(&mut window);
    assert!(
        app(&window).status_words().is_trouble(),
        "{}",
        status(&window)
    );
    assert_eq!(titles(&window), ["Untitled", "b.txt"]);
    window.chord(CTRL_SHIFT, Keysym::T);
    arrive(&mut window);
    assert_eq!(titles(&window), ["Untitled", "b.txt", "a.txt"]);
}

#[test]
fn a_closed_saved_note_comes_back_and_scratch_and_deleted_notes_do_not() {
    let (app_, _scratch) = App::scratch("reopen-note");
    let mut window = focused(app_);
    window
        .type_text("first line")
        .key(Keysym::Return)
        .type_text("second");
    window.chord(CTRL, Keysym::s);
    let id = front(&window).record.id.clone();
    assert!(front(&window).record.backing.survives_close());
    window.key(Keysym::Up);
    let caret = front(&window).document.caret();
    window.chord(CTRL, Keysym::w);
    // The blank note that took its place is closed too, and is not worth remembering.
    let blank = front(&window).record.id.clone();
    window.chord(CTRL, Keysym::w);
    assert!(app(&window).tabs.iter().all(|tab| tab.record.id != blank));

    window.chord(CTRL_SHIFT, Keysym::T);
    window.turn();
    assert_eq!(front(&window).record.id, id);
    assert_eq!(text(&window), "first line\nsecond");
    assert_eq!(front(&window).document.caret(), caret);

    // Deleted after it was closed, it is nowhere to come back from.
    let mut record = front(&window).record.clone();
    window.chord(CTRL, Keysym::w);
    (record.open, record.modified) = (false, false);
    assert!(app(&window).command_enabled(Command::ReopenClosedTab));
    let app_ = &mut window.app_mut().app;
    assert!(app_.request_local_note_deletion(&record));
    app_.poll_local_note_deletion();
    assert!(app_.confirm_local_note_deletion());
    app_.poll_local_note_deletion();
    assert!(!app(&window).command_enabled(Command::ReopenClosedTab));
}

#[test]
fn a_window_remembers_ten_closed_tabs_and_a_viewer_none() {
    let (mut app_, scratch) = App::scratch("reopen-bound");
    for n in 0..12 {
        open_file(&mut app_, &scratch, &format!("{n}.txt"), "x");
        app_.close_tab(app_.active);
    }
    for n in (2..12).rev() {
        app_.run_command(Command::ReopenClosedTab);
        app_.finish_open_for_test();
        assert_eq!(app_.active_tab().unwrap().record.name(), format!("{n}.txt"));
    }
    assert!(!app_.command_enabled(Command::ReopenClosedTab));

    let mut window = open_viewer(None);
    window.app.open_path(&scratch.path("0.txt"));
    arrive(&mut window);
    window.app.close_tab(0);
    assert!(window.app.closed_tabs.is_empty());
    assert!(window
        .app
        .command_table()
        .get(Command::ReopenClosedTab)
        .is_none());
}

#[test]
fn line_commands_run_from_their_keys_and_undo_in_one_step() {
    let (app_, _scratch, _) = opened_app("line-keys", "code.rs", "let a;\n    let b;\nlet c;");
    let mut window = focused(app_);
    let before = text(&window).to_owned();
    for (held, key, after) in [
        (CTRL_SHIFT, Keysym::D, "let a;\nlet a;\n    let b;\nlet c;"),
        (CTRL_SHIFT, Keysym::K, "    let b;\nlet c;"),
        (CTRL, Keysym::slash, "// let a;\n    let b;\nlet c;"),
        (CTRL, Keysym::numbersign, "// let a;\n    let b;\nlet c;"),
        (ALT, Keysym::Down, "    let b;\nlet a;\nlet c;"),
    ] {
        window.chord(held, key);
        assert_eq!(text(&window), after, "{key:?}");
        window.chord(CTRL, Keysym::z);
        assert_eq!(text(&window), before, "{key:?}");
        assert!(!front(&window).document.can_undo());
        window.chord(CTRL, Keysym::Home);
    }
    // Pressed twice, the comment is gone again.
    window.chord(CTRL, Keysym::a);
    window.chord(CTRL, Keysym::slash);
    assert_eq!(text(&window), "// let a;\n//     let b;\n// let c;");
    window.chord(CTRL, Keysym::slash);
    assert_eq!(text(&window), before);
}

#[test]
fn comments_follow_the_kind_of_file() {
    for (name, after) in [
        ("a.py", "# x"),
        ("a.yml", "# x"),
        ("a.toml", "# x"),
        ("Makefile", "# x"),
        ("a.lua", "-- x"),
        ("a.js", "// x"),
        ("a.c", "// x"),
        ("a.wgsl", "// x"),
        // These have no comment that ends with its line.
        ("a.txt", "x"),
        ("a.json", "x"),
        ("a.md", "x"),
        ("a.html", "x"),
        ("a.diff", "x"),
    ] {
        let (app_, _scratch, _) = opened_app("comment-kinds", name, "x");
        let mut window = focused(app_);
        window.chord(CTRL, Keysym::slash);
        assert_eq!(text(&window), after, "{name}");
        if after == "x" {
            assert!(status(&window).contains("no line comments"), "{name}");
        } else {
            window.chord(CTRL, Keysym::slash);
            assert_eq!(text(&window), "x", "{name}");
        }
    }
}

#[test]
fn several_carets_come_from_the_keys_and_stay_on_the_window() {
    let source = format!("cat\n{}\ncat", numbered(200));
    let (app_, _scratch, _) = opened_app("next-occurrence", "cats.txt", source);
    let mut window = focused(app_);
    window.chord(CTRL, Keysym::d);
    assert_eq!(front(&window).document.selected_text(), Some("cat"));
    window.chord(CTRL, Keysym::d);
    assert_eq!(front(&window).document.cursor_count(), 2);
    assert_eq!(place(&window), (202, 4));
    assert!(caret_shown(&window), "the new one is scrolled to");
    window.chord(CTRL, Keysym::d);
    assert_eq!(front(&window).document.cursor_count(), 2);
    assert!(status(&window).contains("selected already"));
    window.type_text("ox");
    assert!(text(&window).starts_with("ox\n") && text(&window).ends_with("\nox"));

    window.chord(CTRL, Keysym::Home);
    window.chord(CTRL_ALT, Keysym::Down);
    window.chord(CTRL_ALT, Keysym::Down);
    assert_eq!(front(&window).document.cursor_count(), 3);
    assert_eq!(place(&window), (3, 1));
    window.type_text("-");
    assert!(text(&window).starts_with("-ox\n-line 1\n-line 2\nline 3\n"));
    window.chord(CTRL, Keysym::End);
    window.chord(CTRL_ALT, Keysym::Up);
    assert_eq!(front(&window).document.cursor_count(), 2);
    assert_eq!(place(&window), (201, 3));
}

#[test]
fn line_commands_leave_read_only_text_alone_and_say_why() {
    let mut window = open_viewer(None);
    window
        .app
        .open_item(snapshot::Item::Text(snapshot::Text {
            name: "main.rs".into(),
            subtitle: "/work/main.rs".into(),
            text: "one\ntwo".into(),
            line: None,
        }))
        .unwrap();
    window.focus(true);
    for (held, key) in [
        (CTRL_SHIFT, Keysym::D),
        (CTRL_SHIFT, Keysym::K),
        (CTRL, Keysym::slash),
        (CTRL, Keysym::d),
        (CTRL_ALT, Keysym::Down),
        (ALT, Keysym::Down),
    ] {
        window.chord(held, key);
        assert_eq!(text(&window), "one\ntwo", "{key:?}");
        assert_eq!(front(&window).document.cursor_count(), 1, "{key:?}");
    }
    let table = window.app.command_table();
    for command in [
        Command::SelectNextOccurrence,
        Command::AddCaretAbove,
        Command::AddCaretBelow,
        Command::DuplicateLines,
        Command::DeleteLines,
        Command::ToggleLineComment,
        Command::MoveLinesUp,
        Command::MoveLinesDown,
        Command::ReopenClosedTab,
    ] {
        assert!(!command.allowed_in_viewer() && table.get(command).is_none());
    }
    for command in [Command::GoToLine, Command::ZoomIn, Command::CopyPath] {
        assert!(command.allowed_in_viewer() && table.get(command).is_some());
    }

    // In an ordinary window the search box keeps line commands off the text behind it.
    let (app_, _scratch, _) = opened_app("lines-behind-find", "a.rs", "one\ntwo");
    let mut window = focused(app_);
    window.chord(CTRL, Keysym::f).type_text("o");
    window.chord(CTRL_SHIFT, Keysym::K).chord(ALT, Keysym::Down);
    assert_eq!(text(&window), "one\ntwo");
}

#[test]
fn no_two_commands_share_a_key_and_f2_renames() {
    let (mut app_, scratch) = App::scratch("shortcut-table");
    let distinct = |table: seeddesk_app_documents::commands::Table<u32>| {
        let mut entries = table.commands;
        entries.extend(seeddesk_app_documents::commands::window_entries().commands);
        for (at, entry) in entries.iter().enumerate() {
            for other in &entries[at + 1..] {
                for shortcut in &entry.shortcuts {
                    assert!(
                        !other.shortcuts.contains(shortcut),
                        "{} and {} share {}",
                        entry.name,
                        other.name,
                        shortcut.label()
                    );
                }
            }
        }
    };
    distinct(app_.window_commands());
    let keys = |app: &App, command| {
        app.command_table()
            .get(command)
            .unwrap()
            .shortcuts
            .iter()
            .map(|shortcut| shortcut.label())
            .collect::<Vec<_>>()
    };
    for (command, shortcuts) in [
        (Command::NewTab, vec!["Ctrl+T"]),
        (Command::ReopenClosedTab, vec!["Ctrl+Shift+T"]),
        (Command::Rename, vec!["F2"]),
        (Command::MoveLinesUp, vec!["Alt+Up"]),
        (Command::MoveLinesDown, vec!["Alt+Down"]),
        (Command::AddCaretAbove, vec!["Ctrl+Alt+Up"]),
        (Command::GoToLine, vec!["Ctrl+L"]),
        (Command::ZoomIn, vec!["Ctrl+Plus", "Ctrl+Shift+Plus"]),
        (Command::ResetZoom, vec!["Ctrl+0", "Ctrl+Shift+0"]),
    ] {
        assert_eq!(keys(&app_, command), shortcuts, "{command:?}");
    }
    open_file(&mut app_, &scratch, "a.md", "# a");
    distinct(app_.window_commands());

    let mut window = focused(app_);
    window.app_mut().app.select_tab(0);
    window.key(Keysym::F2);
    assert!(matches!(
        &app(&window).modal,
        Some(Modal::Name(prompt)) if matches!(prompt.ask, Ask::Name)
    ));
}

#[test]
fn zoom_keys_change_the_text_the_gutter_and_the_wrapping_and_nothing_else() {
    let (app_, _scratch, _) = opened_app("zoom-keys", "long.txt", numbered(120));
    let mut window = focused(app_);
    let usual = window.app().layout.clone();
    for _ in 0..4 {
        window.chord(CTRL, Keysym::plus);
    }
    let larger = window.app().layout.clone();
    assert!(larger.editor_size > usual.editor_size);
    assert!(larger.line_height > usual.line_height && larger.advance > usual.advance);
    assert!(larger.gutter.width > usual.gutter.width);
    assert!(larger.visible_rows() < usual.visible_rows());
    assert_eq!(app(&window).viewport_rows, larger.visible_rows());
    assert_eq!(larger.toolbar, usual.toolbar);
    assert_eq!(larger.caret_readout, usual.caret_readout);
    assert_eq!(text(&window), numbered(120), "no key typed anything");

    window.chord(CTRL, Keysym::minus);
    assert!(window.app().layout.editor_size < larger.editor_size);
    window.chord(CTRL, Keysym::_0);
    assert_eq!(window.app().layout.editor_size, usual.editor_size);
    assert!(!app(&window).command_enabled(Command::ResetZoom));
    window.chord(CTRL, Keysym::equal);
    assert!(window.app().layout.editor_size > usual.editor_size);

    // Both ends hold.
    for _ in 0..40 {
        window.chord(CTRL, Keysym::plus);
    }
    assert_eq!(app(&window).editor_text_size(), 64);
    assert!(!app(&window).command_enabled(Command::ZoomIn));
    for _ in 0..40 {
        window.chord(CTRL, Keysym::minus);
    }
    assert_eq!(app(&window).editor_text_size(), 8);
    assert!(!app(&window).command_enabled(Command::ZoomOut));
}

#[test]
fn zooming_keeps_the_caret_or_the_top_of_wrapped_text_on_the_window() {
    let source = (0..80)
        .map(|n| format!("{n} {}", "word ".repeat(60)))
        .collect::<Vec<_>>()
        .join("\n");
    let (mut app_, _scratch, _) = opened_app("zoom-wrap", "wrapped.txt", source);
    if !app_.wrap {
        app_.toggle_wrap();
    }
    let mut window = focused(app_);
    window
        .chord(CTRL, Keysym::l)
        .type_text("40")
        .key(Keysym::Return);
    let rows = front(&window).row_count();
    for _ in 0..5 {
        window.chord(CTRL, Keysym::plus);
        assert!(caret_shown(&window));
    }
    assert!(front(&window).row_count() > rows, "lines break sooner");
    assert_eq!(
        app(&window).viewport_columns,
        window.app().layout.visible_columns()
    );

    // Scrolled away from the caret, the text at the top stays there.
    let top_line =
        |window: &TestWindow<Notepad>| front(window).row(app(window).scroll_row.offset()).line;
    let (x, y) = window.app().layout.text.middle();
    window.move_to(x, y).wheel(20, false);
    assert!(!caret_shown(&window));
    let line = top_line(&window);
    window.hold(CTRL).wheel(2, false);
    assert_eq!(top_line(&window), line);
    window.hold(Modifiers::default());
}

#[test]
fn the_wheel_with_control_zooms_over_the_text_and_over_a_rendered_page() {
    let (app_, _scratch, _) =
        opened_app("zoom-wheel", "page.md", "# Title\n\nWords\n\n".repeat(60));
    let mut window = focused(app_);
    let usual = app(&window).editor_text_size();
    let (x, y) = window.app().layout.text.middle();
    window.move_to(x, y).hold(CTRL).wheel(-1, false);
    assert!(app(&window).editor_text_size() > usual);
    assert_eq!(app(&window).scroll_row.offset(), 0, "it does not scroll");
    window.wheel(1, false);
    assert_eq!(app(&window).editor_text_size(), usual);
    // A touchpad zooms by how far it has gone altogether.
    window.swipe(-8.0, false);
    assert_eq!(app(&window).editor_text_size(), usual);
    window.swipe(-8.0, false);
    assert!(app(&window).editor_text_size() > usual);
    window.hold(Modifiers::default());
    window.chord(CTRL, Keysym::_0);

    window.app_mut().app.run_command(Command::RenderMarkdown);
    window.turn();
    let height = front(&window).page().unwrap().height;
    window.hold(CTRL).wheel(-3, false);
    assert!(front(&window).page().unwrap().height > height);
    let (x, y) = window.app().layout.tabs.area.middle();
    let size = app(&window).editor_text_size();
    window.move_to(x, y).wheel(-1, false);
    assert_eq!(app(&window).editor_text_size(), size, "tabs do not zoom");
}

#[test]
fn a_right_click_keeps_the_selection_it_lands_in_and_moves_the_caret_elsewhere() {
    let (app_, _scratch, _) = opened_app("menu-selection", "a.txt", "one two\nthree four");
    let mut window = focused(app_);
    window.app_mut().app.tabs[1].document.select_range(0..3);
    let (x, y) = cell(&window, 0, 1);
    right_click(&mut window, x, y);
    assert_eq!(front(&window).document.selected_text(), Some("one"));
    assert_eq!(
        choices(&window),
        [
            ("Cut", true),
            ("Copy", true),
            ("Paste", true),
            ("Select all", true),
            ("", false),
            ("Find…", true),
            ("Replace in selection…", true),
            ("Check English spelling in the selection", true),
        ]
    );
    choose(&mut window, "Copy");
    assert_eq!(window.copied_text().as_deref(), Some("one"));
    assert!(app(&window).context_menu.is_none());

    let (x, y) = cell(&window, 1, 2);
    right_click(&mut window, x, y);
    assert_eq!(front(&window).document.selected_text(), None);
    assert_eq!(place(&window), (2, 3));
    assert!(!offered(&window, "Cut") && !offered(&window, "Copy"));
    assert!(offered(&window, "Paste") && offered(&window, "Replace in this file…"));
    // A greyed choice does nothing and leaves the menu there.
    choose(&mut window, "Cut");
    assert!(app(&window).context_menu.is_some());
    choose(&mut window, "Select all");
    assert_eq!(
        front(&window).document.selected_text(),
        Some("one two\nthree four")
    );
}

#[test]
fn pasting_from_the_menu_goes_to_the_text_also_from_the_search_box() {
    let (app_, _scratch, _) = opened_app("menu-paste", "a.txt", "one");
    let mut window = focused(app_);
    window.put_text_on_clipboard("zero ");
    window.chord(CTRL, Keysym::f);
    assert!(app(&window).typing_in_find());
    let (x, y) = cell(&window, 0, 0);
    right_click(&mut window, x, y);
    choose(&mut window, "Paste");
    window.settle_transfers();
    assert_eq!(text(&window), "zero one");
    assert_eq!(app(&window).find.query(), "");
}

#[test]
fn the_keyboard_opens_walks_and_closes_the_text_menu() {
    let (app_, _scratch, _) = opened_app("menu-keys", "a.txt", "one two");
    let mut window = focused(app_);
    let lit = |window: &TestWindow<Notepad>| {
        let menu = menu(window);
        menu.lit
            .and_then(|lit| menu.rows[lit].item())
            .map(|item| item.label.clone())
    };
    for (held, key) in [(Modifiers::default(), Keysym::Menu), (SHIFT, Keysym::F10)] {
        window.chord(held, key);
        // Nothing is selected, so the first choice there is is Paste.
        assert_eq!(lit(&window).as_deref(), Some("Paste"), "{key:?}");
        window.key(Keysym::End);
        assert_eq!(
            lit(&window).as_deref(),
            Some("Check English spelling in this file")
        );
        window.key(Keysym::Down);
        assert_eq!(lit(&window).as_deref(), Some("Paste"), "it comes round");
        window.key(Keysym::Up).key(Keysym::Home).key(Keysym::Down);
        assert_eq!(lit(&window).as_deref(), Some("Select all"));
        window.type_text("x");
        window.key(Keysym::Escape);
        assert!(app(&window).context_menu.is_none());
        assert_eq!(text(&window), "one two", "no key reached the text");
    }
    window
        .key(Keysym::Menu)
        .key(Keysym::Down)
        .key(Keysym::Return);
    assert_eq!(front(&window).document.selected_text(), Some("one two"));
    window
        .key(Keysym::Menu)
        .key(Keysym::Home)
        .key(Keysym::space);
    assert_eq!(
        window.copied_text().as_deref(),
        Some("one two"),
        "Space cuts"
    );
    assert_eq!(text(&window), "");
}

#[test]
fn a_menu_goes_away_with_a_press_beside_it_the_focus_a_panel_or_its_tab() {
    let (app_, _scratch, _) = opened_app("menu-dismiss", "a.txt", "one two");
    let mut window = focused(app_);
    let caret = front(&window).document.caret();
    let open = |window: &mut TestWindow<Notepad>| {
        window.key(Keysym::Menu);
        assert!(app(window).context_menu.is_some());
    };
    open(&mut window);
    let (x, y) = cell(&window, 0, 60);
    window.click(x, y);
    assert!(app(&window).context_menu.is_none());
    assert_eq!(
        front(&window).document.caret(),
        caret,
        "the press does only that"
    );

    // A right click beside it opens what stands there instead.
    open(&mut window);
    let (x, y) = tab_at(&window, 1);
    right_click(&mut window, x, y);
    assert!(menu(&window).name.contains("a.txt"));

    window.focus(false);
    assert!(app(&window).context_menu.is_none());
    window.focus(true);
    open(&mut window);
    window.app_mut().app.run_command(Command::GoToLine);
    window.turn();
    assert!(app(&window).context_menu.is_none());
    window.key(Keysym::Escape);
    open(&mut window);
    window.app_mut().app.select_tab(0);
    window.turn();
    assert!(app(&window).context_menu.is_none());
}

#[test]
fn links_are_opened_and_copied_from_the_text_and_a_rendered_page() {
    let source = "[Site](https://example.org/a)\n\nhttps://example.org/b here\n";
    let (app_, _scratch, _) = opened_app("menu-links", "page.md", source);
    let mut window = focused(app_);
    let (x, y) = cell(&window, 2, 4);
    right_click(&mut window, x, y);
    assert!(offered(&window, "Open link"));
    choose(&mut window, "Copy link");
    assert_eq!(
        window.copied_text().as_deref(),
        Some("https://example.org/b")
    );
    // The Menu key finds the link the caret stands in.
    window.key(Keysym::Menu);
    assert!(offered(&window, "Open link"));
    window.key(Keysym::Escape);
    let (x, y) = cell(&window, 2, 24);
    right_click(&mut window, x, y);
    assert!(choices(&window)
        .iter()
        .all(|(label, _)| *label != "Open link"));
    window.key(Keysym::Escape);

    window.app_mut().app.run_command(Command::RenderMarkdown);
    window.turn();
    window.app_mut().app.tabs[1].page_selection = Some((0, 4));
    let page = window.app().layout.page.unwrap();
    let margin = f64::from(view::PAGE_MARGIN);
    let (x, y) = (
        f64::from(page.x) + margin + 6.0,
        f64::from(page.y) + margin + 12.0,
    );
    right_click(&mut window, x, y);
    assert_eq!(
        front(&window).page_selected_text(),
        Some("Site"),
        "it is kept"
    );
    assert!(offered(&window, "Copy") && !offered(&window, "Paste") && !offered(&window, "Cut"));
    choose(&mut window, "Copy link");
    assert_eq!(
        window.copied_text().as_deref(),
        Some("https://example.org/a")
    );
    right_click(&mut window, x, y);
    let index = menu(&window)
        .rows
        .iter()
        .position(|row| row.item().is_some_and(|item| item.label == "Open link"))
        .unwrap();
    let app_ = &mut window.app_mut().app;
    app_.choose_from_menu(index);
    assert_eq!(
        app_.effects,
        [Effect::OpenLink("https://example.org/a".into())]
    );
    app_.effects.clear();
}

#[test]
fn the_reference_side_has_a_menu_that_copies_from_it() {
    let (app_, _scratch, _) =
        comparing_app("menu-reference", "c.txt", "old text\nsame", "new\nsame");
    let mut window = focused(app_);
    window.app_mut().app.select_reference(0..3);
    window.app_mut().app.focus_draft();
    let panes = window.app().layout.comparison.unwrap();
    right_click(
        &mut window,
        f64::from(panes.left_text.x + 40),
        f64::from(panes.left_text.y + 8),
    );
    assert!(app(&window).reference_has_focus());
    assert!(!offered(&window, "Cut") && !offered(&window, "Paste"));
    choose(&mut window, "Copy");
    assert_eq!(window.copied_text().as_deref(), Some("old"));
}

#[test]
fn a_tab_s_menu_acts_on_that_tab_whatever_is_in_front() {
    let (mut app_, scratch, _) = opened_app("tab-menu", "a.txt", "a");
    let second = open_file(&mut app_, &scratch, "b.txt", "b");
    open_file(&mut app_, &scratch, "c.txt", "c");
    open_file(&mut app_, &scratch, "d.txt", "d");
    let mut window = focused(app_);
    let (x, y) = tab_at(&window, 2);
    right_click(&mut window, x, y);
    assert_eq!(menu(&window).name, "Menu for the tab b.txt");
    assert_eq!(
        choices(&window),
        [
            ("Close tab", true),
            ("Close other tabs", true),
            ("Close tabs to the right", true),
            ("", false),
            ("Save as…", true),
            ("Copy path", true),
        ]
    );
    choose(&mut window, "Copy path");
    assert_eq!(window.copied_text(), Some(second.display().to_string()));
    assert_eq!(front(&window).record.title(), "d.txt", "it stays in front");

    // The tabs move while the menu stands; the choice still means the tab it was opened on.
    let (x, y) = tab_at(&window, 2);
    right_click(&mut window, x, y);
    let moved = window.app_mut().app.tabs.remove(0);
    window.app_mut().app.tabs.push(moved);
    window.app_mut().app.active -= 1;
    window.app_mut().app.sync_tabs(true);
    choose(&mut window, "Close tab");
    assert_eq!(titles(&window), ["a.txt", "c.txt", "d.txt", "Untitled"]);

    let (x, y) = tab_at(&window, 1);
    right_click(&mut window, x, y);
    choose(&mut window, "Close tabs to the right");
    assert_eq!(titles(&window), ["a.txt", "c.txt"]);
    let (x, y) = tab_at(&window, 1);
    right_click(&mut window, x, y);
    assert!(!offered(&window, "Close tabs to the right"));
    choose(&mut window, "Close other tabs");
    assert_eq!(titles(&window), ["c.txt"]);
    let (x, y) = tab_at(&window, 0);
    right_click(&mut window, x, y);
    assert!(!offered(&window, "Close other tabs"));
}

#[test]
fn a_note_s_tab_offers_its_name_and_a_viewer_s_tab_only_what_reads() {
    let (mut app_, scratch) = App::scratch("note-tab-menu");
    open_file(&mut app_, &scratch, "a.txt", "a");
    let mut window = focused(app_);
    let (x, y) = tab_at(&window, 0);
    right_click(&mut window, x, y);
    let labels: Vec<_> = choices(&window)
        .into_iter()
        .map(|(label, _)| label)
        .collect();
    assert_eq!(labels[4..], ["Rename…", "Save as…", "Copy text"]);
    choose(&mut window, "Copy text");
    assert_eq!(window.copied_text().as_deref(), Some("Untitled"));
    right_click(&mut window, x, y);
    choose(&mut window, "Rename…");
    assert_eq!(
        app(&window).active,
        0,
        "the tab being named comes to the front"
    );
    let Some(Modal::Name(prompt)) = &app(&window).modal else {
        panic!("the panel asks for a name");
    };
    assert_eq!(prompt.target, app(&window).tabs[0].record.id);

    let mut window = open_viewer(None);
    window.app.open_path(&scratch.path("a.txt"));
    arrive(&mut window);
    window.focus(true);
    let (x, y) = tab_at(&window, 0);
    right_click(&mut window, x, y);
    let labels: Vec<_> = choices(&window)
        .into_iter()
        .map(|(label, _)| label)
        .collect();
    assert_eq!(
        labels,
        [
            "Close tab",
            "Close other tabs",
            "Close tabs to the right",
            "",
            "Copy path"
        ]
    );
}

#[test]
fn closing_other_tabs_asks_about_each_unsaved_one_and_stops_at_cancel() {
    let (mut app_, scratch, _) = opened_app("close-others", "keep.txt", "keep");
    for name in ["a.txt", "b.txt", "c.txt"] {
        open_file(&mut app_, &scratch, name, "x");
    }
    for index in [3, 4] {
        app_.select_tab(index);
        app_.tabs[index].document.insert("unsaved ");
    }
    let mut window = focused(app_);
    let close_others = |window: &mut TestWindow<Notepad>| {
        let at = titles(window)
            .iter()
            .position(|title| title == "keep.txt")
            .unwrap();
        let (x, y) = tab_at(window, at);
        right_click(window, x, y);
        choose(window, "Close other tabs");
        window.turn();
    };
    let asked_about = |window: &TestWindow<Notepad>| match &app(window).modal {
        Some(Modal::Confirm(confirm)) => {
            let app = app(window);
            app.tabs[app.tab_index(&confirm.target).unwrap()]
                .record
                .title()
        }
        _ => panic!("a question"),
    };
    close_others(&mut window);
    assert_eq!(
        titles(&window),
        ["keep.txt", "b.txt", "c.txt"],
        "those before the first question are closed"
    );
    assert_eq!(asked_about(&window), "b.txt");
    window.key(Keysym::Escape);
    window.turn();
    assert!(app(&window).modal.is_none(), "Cancel keeps the rest");
    assert_eq!(titles(&window), ["keep.txt", "b.txt", "c.txt"]);

    close_others(&mut window);
    for (title, left) in [("b.txt", 2), ("c.txt", 1)] {
        assert_eq!(asked_about(&window), title);
        let Some(Modal::Confirm(confirm)) = &app(&window).modal else {
            unreachable!()
        };
        let target = confirm.target.clone();
        let app_ = &mut window.app_mut().app;
        app_.modal = None;
        app_.answer(Unsaved::Discard, &target);
        window.turn();
        assert_eq!(app(&window).tabs.len(), left);
    }
    assert!(app(&window).modal.is_none());
    assert_eq!(titles(&window), ["keep.txt"]);
}

#[test]
fn a_tab_that_must_ask_waits_for_the_question_already_open() {
    let (mut app_, scratch, _) = opened_app("one-question", "a.txt", "a");
    open_file(&mut app_, &scratch, "b.txt", "b");
    for index in [1, 2] {
        app_.tabs[index].document.insert("unsaved ");
    }
    let ids: Vec<_> = app_.tabs.iter().map(|tab| tab.record.id.clone()).collect();
    app_.close_tab(2);
    let asked = |app: &App| match &app.modal {
        Some(Modal::Confirm(confirm)) => confirm.target.clone(),
        _ => panic!("a question"),
    };
    // What held the first tab back, such as a save, ends without having saved it.
    app_.closing_tabs.insert(ids[1].clone());
    app_.finish_pending_tab_closes();
    assert_eq!(asked(&app_), ids[2], "the open question is not replaced");
    app_.modal = None;
    app_.finish_pending_tab_closes();
    assert_eq!(asked(&app_), ids[1], "and then this one is asked about");
    assert_eq!(app_.tabs.len(), 3);
}

#[test]
fn saving_and_closing_another_tab_leaves_the_view_of_the_one_in_front() {
    let (mut app_, scratch, _) = opened_app("close-saving", "keep.txt", numbered(300));
    let other = open_file(&mut app_, &scratch, "other.txt", "x");
    app_.close_tab(0);
    app_.tabs[1].document.insert("saved ");
    app_.select_tab(0);
    let mut window = focused(app_);
    let (x, y) = window.app().layout.text.middle();
    window.move_to(x, y).wheel(30, false);
    let top = app(&window).scroll_row.offset();
    assert!(top > 50);
    let (x, y) = tab_at(&window, 0);
    right_click(&mut window, x, y);
    choose(&mut window, "Close other tabs");
    window.key(Keysym::Return);
    window.app_mut().app.finish_saves_for_test();
    window.turn();
    assert_eq!(titles(&window), ["keep.txt"]);
    assert_eq!(std::fs::read_to_string(other).unwrap(), "saved x");
    assert_eq!(app(&window).scroll_row.offset(), top);
}

#[test]
fn a_key_held_past_a_menu_or_a_panel_it_closed_types_nothing() {
    let (app_, _scratch, _) = opened_app("held-enter", "a.txt", numbered(20));
    let mut window = focused(app_);
    let enter = |window: &mut TestWindow<Notepad>, repeated| {
        let event = seeddesk_app_window::shell::KeyEvent {
            time: 1,
            raw_code: Keysym::Return.raw(),
            keysym: Keysym::Return,
            utf8: Some("\r".into()),
        };
        window.seat_key(&event, Modifiers::default(), 0, true, repeated);
    };
    window.key(Keysym::Menu).key(Keysym::Down);
    for repeated in [false, true, true] {
        enter(&mut window, repeated);
    }
    assert_eq!(text(&window), numbered(20));
    assert_eq!(
        front(&window).document.selected_text().map(str::len),
        Some(numbered(20).len())
    );
    window.chord(CTRL, Keysym::l).type_text("4");
    for repeated in [false, true, true] {
        enter(&mut window, repeated);
    }
    assert_eq!(place(&window), (4, 1));
    assert_eq!(text(&window), numbered(20));
    // Pressed anew it breaks lines, for as long as it is held.
    for repeated in [false, true] {
        enter(&mut window, repeated);
    }
    assert_eq!(place(&window), (6, 1));
}

#[test]
fn right_clicks_on_the_window_s_own_words_still_offer_copy_text() {
    let (app_, _scratch, _) = opened_app("menu-chrome", "a.txt", "one");
    let mut window = focused(app_);
    let layout = window.app().layout.clone();
    for area in [layout.status.area, layout.toolbar] {
        let (x, y) = area.middle();
        right_click(&mut window, x, y);
        assert!(app(&window).context_menu.is_none(), "{area:?}");
        window.key(Keysym::Escape);
    }
    // The readout is a button now, and its words are copied as a button's are.
    let (x, y) = layout.caret_readout.middle();
    right_click(&mut window, x, y);
    assert!(app(&window).context_menu.is_none() && app(&window).modal.is_none());
    window.key(Keysym::Return);
    assert_eq!(window.copied_text().as_deref(), Some("Ln 1, Col 1 · LF"));

    window.app_mut().app.run_command(Command::GoToLine);
    window.turn();
    let modal = window.app().layout.modal.as_ref().unwrap().panel;
    let (x, y) = modal.middle();
    right_click(&mut window, x, y);
    assert!(app(&window).context_menu.is_none());
}

#[test]
fn point_at_and_the_inventory_name_the_open_menu_s_choices() {
    let (app_, _scratch, _) = opened_app("menu-inspect", "a.txt", "one two");
    let mut window = focused(app_);
    window.key(Keysym::Menu);
    let placed = window.app().layout.menu.clone().unwrap();
    let (rows, lit) = {
        let menu = menu(&window);
        let labels: Vec<_> = menu
            .rows
            .iter()
            .map(|row| row.item().map(|item| (item.label.clone(), item.enabled)))
            .collect();
        (labels, menu.lit.unwrap())
    };
    let inventory = crate::inspect::inventory(app(&window), &window.app().layout, 1024);
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.role == "menu" && node.label == "Menu for the text"));
    assert!(
        inventory.nodes.iter().all(|node| node.role != "tab"),
        "only the menu can be pressed while it stands"
    );
    for (index, (row, area)) in rows.iter().zip(&placed.rows).enumerate() {
        let Some((label, enabled)) = row else {
            continue;
        };
        let (x, y) = area.middle();
        let payload = crate::inspect::payload(app(&window), &window.app().layout, x, y).unwrap();
        let node = payload.nodes.last().unwrap();
        assert_eq!((node.role, &node.label), ("menu-item", label));
        assert!(!node.sources.is_empty());
        let node = inventory
            .nodes
            .iter()
            .find(|node| node.role == "menu-item" && node.label == *label)
            .unwrap_or_else(|| panic!("{label} is in the inventory"));
        assert_eq!(node.interaction.enabled, *enabled, "{label}");
        assert_eq!(node.interaction.supports_press, *enabled, "{label}");
        assert_eq!(node.interaction.focused, Some(index == lit), "{label}");
        // The shell asks the menu first, over whatever it covers.
        let said = window.inspect(x, y).expect("the menu answers");
        assert_eq!(
            said["nodes"].as_array().unwrap().last().unwrap()["label"],
            label.as_str()
        );
    }
}

#[test]
fn a_menu_taller_than_the_window_scrolls_and_stays_inside_it() {
    let (app_, _scratch, _) = opened_app("menu-small", "a.txt", "https://example.org/a");
    let mut window = open_window_sized(app_, 420, 200);
    window.focus(true);
    let (x, y) = cell(&window, 0, 3);
    right_click(&mut window, x, y);
    let placed = window.app().layout.menu.clone().unwrap();
    assert!(placed.panel.y >= 0 && placed.panel.bottom() <= 200);
    assert!(placed.panel.x >= 0 && placed.panel.right() <= 420);
    assert!(placed.bar.is_shown());
    let last = placed.rows.len() - 1;
    assert!(placed.rows[last].is_empty(), "the last choice is below");
    window.key(Keysym::End);
    assert!(!window.app().layout.menu.as_ref().unwrap().rows[last].is_empty());
    let (x, y) = placed.panel.middle();
    window.move_to(x, y).wheel(-20, false);
    assert!(window.app().layout.menu.as_ref().unwrap().rows[last].is_empty());
    choose(&mut window, "Cut");
    assert!(
        app(&window).context_menu.is_some(),
        "nothing is selected to cut"
    );
}

#[test]
fn menus_stand_at_the_pointer_on_a_dense_screen() {
    let (app_, _scratch, _) = opened_app("menu-dense", "a.txt", "one two");
    let mut window = focused(app_);
    window.set_scale(2);
    let text = window.app().layout.text;
    let (x, y) = (
        f64::from(text.x) / 2.0 + 60.0,
        f64::from(text.y) / 2.0 + 60.0,
    );
    right_click(&mut window, x, y);
    let placed = window.app().layout.menu.clone().unwrap();
    assert!((f64::from(placed.panel.x) - x).abs() < 4.0);
    assert!((f64::from(placed.panel.y) - y).abs() < 4.0);
    choose(&mut window, "Find…");
    assert!(app(&window).find.is_open());
}

#[test]
fn every_choice_is_written_out_whole_in_english_and_german() {
    for language in [Language::English, Language::German] {
        with_language(language, || {
            let (app_, _scratch, _) = opened_app("menu-words", "a.txt", "https://example.org/a");
            let mut window = focused(app_);
            window.chord(CTRL, Keysym::a);
            let (x, y) = cell(&window, 0, 3);
            let tab = tab_at(&window, 1);
            for (x, y) in [(x, y), tab] {
                right_click(&mut window, x, y);
                let style = crate::app::context_menu::style();
                let placed = window.app().layout.menu.clone().unwrap();
                for (row, area) in menu(&window).rows.iter().zip(&placed.rows) {
                    let Some(item) = row.item() else {
                        continue;
                    };
                    let needed = window
                        .app()
                        .fonts
                        .text
                        .measure(&item.label, style.text_size);
                    assert!(needed <= area.width - 2 * style.inset, "{}", item.label);
                }
                window.key(Keysym::Escape);
            }
        });
    }
}

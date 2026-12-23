//! The spelling review as a person walks through it: word after word, in the editor and in the
//! panel.
use super::*;
use crate::spelling::ReviewState;
use crate::spelling_panel::{Answer, Part};
use crate::test_support::{open_window_sized, opened_app, with_language, AppearanceGuard};
use crate::Notepad;
use seeddesk_app_services::regional::Language;
use seeddesk_app_window::shell::test::{TestWindow, CTRL};
use seeddesk_app_window::shell::{Application, Keysym};
use seeddesk_ui::appearance::{self, TextSize};
use std::collections::BTreeSet;

fn text(app: &App) -> &str {
    app.active_tab().unwrap().document.text()
}

fn selected(app: &App) -> Option<Range<usize>> {
    app.active_tab().unwrap().document.selection()
}

/// The unknown word the review stands at.
#[track_caller]
fn word(app: &App) -> &str {
    let ReviewState::Issue(issue) = app.spelling_state() else {
        panic!("an unknown word, not {:?}", app.spelling_state());
    };
    issue.word()
}

fn finish(window: &mut TestWindow<Notepad>) {
    window.with(|notepad, desk| {
        notepad.app.finish_spelling_for_test();
        notepad.remeasure();
        desk.redraw(notepad.window);
    });
    window.turn();
}

#[track_caller]
fn review(window: &mut TestWindow<Notepad>, command: Command) {
    window.with(|notepad, desk| {
        assert!(notepad.command(desk, notepad.window, command as u32));
    });
    finish(window);
}

#[track_caller]
fn reviewing(contents: &str) -> (TestWindow<Notepad>, ScratchStore) {
    let (app, scratch, _) = opened_app("spelling-review", "a.txt", contents);
    let mut window = open_window_sized(app, 960, 680);
    window.focus(true);
    review(&mut window, Command::CheckSpellingFile);
    (window, scratch)
}

#[track_caller]
fn button(window: &TestWindow<Notepad>, answer: Answer) -> Rect {
    let placed = window.app().layout.spelling.as_ref().unwrap();
    let index = placed
        .answers
        .iter()
        .position(|shown| *shown == answer)
        .unwrap();
    placed.device.buttons[index]
}

#[track_caller]
fn press(window: &mut TestWindow<Notepad>, answer: Answer) {
    let area = button(window, answer);
    window.click_in(area);
    finish(window);
}

#[track_caller]
fn replace_with(window: &mut TestWindow<Notepad>, replacement: &str) {
    window.chord(CTRL, Keysym::a).type_text(replacement);
    press(window, Answer::Apply);
}

fn boxed(window: &TestWindow<Notepad>) -> &str {
    window.app().app.spelling_panel.replacement.text()
}

#[test]
fn a_review_goes_from_fix_to_fix_and_each_is_one_undo() {
    let original = "I don’t recieve wrng post. Wrng thecat it’s teh end";
    let (mut window, _scratch) = reviewing(original);
    assert_eq!(word(&window.app().app), "recieve");
    assert_eq!(boxed(&window), "receive", "the likeliest fix stands ready");
    window.key(Keysym::Return);
    finish(&mut window);

    assert_eq!(word(&window.app().app), "wrng");
    press(&mut window, Answer::Ignore);
    assert_eq!(
        word(&window.app().app),
        "thecat",
        "Wrng is the ignored spelling too, also after a fix"
    );
    replace_with(&mut window, "the cat");
    assert_eq!(word(&window.app().app), "teh");
    assert_eq!(boxed(&window), "the");
    press(&mut window, Answer::Apply);

    let app = &window.app().app;
    let after = "I don’t receive wrng post. Wrng the cat it’s the end";
    assert_eq!(text(app), after);
    assert!(!app.spelling_panel_open());
    assert!(window.app().layout.spelling.is_none());
    assert_eq!(app.status_words().text, "English spelling review complete");

    for step in [
        "I don’t receive wrng post. Wrng the cat it’s teh end",
        "I don’t receive wrng post. Wrng thecat it’s teh end",
        original,
    ] {
        window.chord(CTRL, Keysym::z);
        assert_eq!(text(&window.app().app), step);
    }
    assert!(!window
        .app()
        .app
        .active_tab()
        .unwrap()
        .document
        .is_modified());
}

#[test]
fn a_selection_is_reviewed_to_its_moved_end_and_stays_selected() {
    let (app, _scratch, _) = opened_app("spelling-scope", "a.txt", "teh wellknown teh Teh teh");
    let mut window = open_window_sized(app, 960, 680);
    window.focus(true);
    window.with(|notepad, _| {
        let tab = notepad.app.active_tab_mut().unwrap();
        tab.document.select_range(4..21);
    });
    review(&mut window, Command::CheckSpellingSelection);
    assert_eq!(word(&window.app().app), "wellknown");
    replace_with(&mut window, "well-known and long");
    assert_eq!(word(&window.app().app), "teh");
    replace_with(&mut window, "a");
    assert_eq!(word(&window.app().app), "Teh");
    assert_eq!(boxed(&window), "The", "in the case of the word");
    press(&mut window, Answer::Apply);
    let app = &window.app().app;
    assert!(!app.spelling_panel_open(), "the last word is outside");
    assert_eq!(text(app), "teh well-known and long a The teh");
    let range = selected(app).expect("the reviewed part");
    assert_eq!(&text(app)[range], "well-known and long a The");
}

#[test]
fn the_word_is_selected_in_the_editor_and_shown_in_its_line() {
    let mut contents = "the end\n".repeat(400);
    contents.push_str("\tevery sentence has a mistaek in the middle of it\nthe end\n");
    let (mut window, _scratch) = reviewing(&contents);
    let app = &window.app().app;
    let at = contents.find("mistaek").unwrap();
    assert_eq!(selected(app), Some(at..at + 7));
    let row = app.active_tab().unwrap().row_of(at);
    let top = app.scroll_row.offset();
    assert!((top..top + window.app().layout.visible_rows()).contains(&row));
    let panel = window.app().layout.spelling.clone().unwrap();
    let (_, y) = crate::editor::caret_point(app, &window.app().layout, at);
    assert!(y < panel.device.panel.y, "and the panel leaves it in sight");
    assert!(!app.active_tab().unwrap().document.is_modified());

    let shown = window.shown_lines();
    let context = panel.form.unwrap().context;
    for piece in ["every sentence has a ", "mistaek", " in the middle of it"] {
        assert!(
            shown.iter().any(|(words, _)| words == piece),
            "{piece:?} in {shown:?}"
        );
    }
    let (x, y) = context.middle();
    let said = window.inspect(x, y).unwrap().to_string();
    assert!(said.contains("every sentence has a mistaek in the middle of it"));

    window.key(Keysym::Escape);
    let app = &window.app().app;
    assert!(!app.spelling_panel_open());
    assert_eq!(selected(app), Some(at..at + 7), "to go on with by hand");
    window.chord(CTRL, Keysym::z);
    assert_eq!(
        text(&window.app().app),
        contents,
        "there is nothing to undo"
    );
}

#[test]
fn suggestions_arrive_in_kept_room_and_are_pressed_like_buttons() {
    let (app, _scratch, _) = opened_app("spelling-chips", "a.txt", "wrng cat");
    let mut window = open_window_sized(app, 960, 680);
    window.focus(true);
    // Each answer is taken by itself, with nothing of the window's loop in between.
    let (looking, found, ready) = window.with(|notepad, desk| {
        let shown = |notepad: &mut Notepad| {
            notepad.remeasure();
            notepad.layout.spelling.clone().unwrap()
        };
        assert!(notepad.app.begin_spelling_review(false));
        let looking = shown(notepad);
        notepad.app.step_spelling_for_test();
        let found = shown(notepad);
        assert!(!notepad.app.spelling_panel.answer_enabled(Answer::Apply));
        let room = found.form.unwrap().suggestions;
        let (x, y) = room.middle();
        assert_eq!(
            notepad.app.spelling_panel.described(&found, x, y),
            Some(("Looking for suggestions…".to_owned(), room, false))
        );
        notepad.app.step_spelling_for_test();
        assert!(notepad.app.spelling_panel.answer_enabled(Answer::Apply));
        desk.redraw(notepad.window);
        (looking, found, shown(notepad))
    });
    assert!(found.suggestions.is_empty());
    let room = found.form.unwrap().suggestions;
    let apply = found.answers.len() - 1;
    assert_eq!(
        crate::spelling_panel::SpellingPanel::part_at(
            &looking,
            looking.device.buttons[apply].middle().0,
            looking.device.buttons[apply].middle().1
        ),
        Part::Panel,
        "nothing is asked yet, so nothing is answered"
    );
    for before in [&looking, &found] {
        assert_eq!(before.device.panel, ready.device.panel);
        assert_eq!(before.device.buttons, ready.device.buttons);
    }
    assert_eq!(ready.suggestions.len(), 8);
    for (index, area) in ready.suggestions.iter().enumerate() {
        assert_eq!(area.intersect(room), *area);
        for other in &ready.suggestions[..index] {
            assert!(area.intersect(*other).is_empty());
        }
    }
    window.turn();

    let second = ready.suggestions[1];
    let (x, y) = second.middle();
    let said = window.inspect(x, y).unwrap().to_string();
    let offered = boxed(&window).to_owned();
    let inventory = crate::inspect::inventory(&window.app().app, &window.app().layout, 1024);
    let buttons: Vec<_> = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "button" && node.interaction.interactive)
        .map(|node| node.label.clone())
        .collect();
    assert_eq!(
        buttons.len(),
        12,
        "eight words and four answers: {buttons:?}"
    );
    window.hover(second);
    assert_eq!(
        window.app().app.hovered_button_state(),
        Some(ButtonState::Hovered)
    );
    window.click_in(second);
    let taken = boxed(&window).to_owned();
    assert_ne!(taken, offered);
    assert!(buttons.contains(&taken) && said.contains(&taken), "{said}");
    assert_eq!(
        text(&window.app().app),
        "wrng cat",
        "only the box is filled"
    );

    window.key(Keysym::Up);
    assert_eq!(boxed(&window), offered);
    window.key(Keysym::Down);
    assert_eq!(boxed(&window), taken);
    press(&mut window, Answer::Apply);
    assert_eq!(text(&window.app().app), format!("{taken} cat"));
    assert!(!window.app().app.spelling_panel_open());
}

#[test]
fn apply_waits_for_a_replacement_that_changes_the_word() {
    let (mut window, _scratch) = reviewing("a wrng cat");
    for refused in ["wrng", " ", ""] {
        window.chord(CTRL, Keysym::a).key(Keysym::BackSpace);
        window.type_text(refused);
        assert_eq!(boxed(&window), refused);
        assert!(!window
            .app()
            .app
            .spelling_panel
            .answer_enabled(Answer::Apply));
        press(&mut window, Answer::Apply);
        window.key(Keysym::Return);
        finish(&mut window);
        assert_eq!(text(&window.app().app), "a wrng cat");
        assert_eq!(word(&window.app().app), "wrng");
    }
    let inventory = crate::inspect::inventory(&window.app().app, &window.app().layout, 1024);
    let apply = inventory
        .nodes
        .iter()
        .find(|node| node.label == "Apply")
        .unwrap();
    assert!(!apply.interaction.enabled);
}

#[test]
fn a_press_or_a_held_key_answers_one_word_only() {
    let (mut window, _scratch) = reviewing("teh recieve teh");
    window.key_down(Keysym::Return);
    finish(&mut window);
    assert_eq!(word(&window.app().app), "recieve");
    window.advance(std::time::Duration::from_secs(5));
    assert_eq!(
        text(&window.app().app),
        "the recieve teh",
        "Enter held down fixes no word the person has not seen"
    );
    window.key_up(Keysym::Return);

    // Pressed for one word, let go over the next.
    let next = button(&window, Answer::Next);
    window
        .hover(next)
        .press(seeddesk_app_window::shell::BTN_LEFT);
    window.key(Keysym::Return);
    finish(&mut window);
    assert_eq!(word(&window.app().app), "teh");
    window.release(seeddesk_app_window::shell::BTN_LEFT);
    finish(&mut window);
    assert_eq!(word(&window.app().app), "teh");
}

#[test]
fn a_review_wakes_the_window_for_each_answer() {
    let (mut app, _scratch, _) = opened_app("spelling-rings", "a.txt", "teh cat");
    app.spelling.threaded = true;
    let (rung, heard) = std::sync::mpsc::channel();
    app.wake.install(move || {
        let _ = rung.send(());
    });
    // Opening the file rang before there was anyone to hear it.
    while heard.try_recv().is_ok() {}
    assert!(app.begin_spelling_review(false));
    assert!(app.spelling.busy());
    assert_ne!(
        app.maintenance_wait(Instant::now()),
        Some(crate::TICK),
        "the review rings, so no beat looks for it"
    );
    heard.recv().expect("the word rang");
    app.tick(Instant::now());
    assert_eq!(word(&app), "teh");
    heard.recv().expect("its suggestions rang");
    app.tick(Instant::now());
    assert_eq!(app.spelling_panel.replacement.text(), "the");
    assert!(!app.spelling.busy());
}

#[test]
fn the_panel_fits_its_window_and_keeps_its_size_in_every_language() {
    let _appearance = AppearanceGuard::new();
    for language in [
        Language::English,
        Language::German,
        Language::French,
        Language::Russian,
        Language::Japanese,
    ] {
        with_language(language, || {
            for (width, height, size) in [
                (960, 680, TextSize::STANDARD),
                (960, 680, TextSize::LARGEST),
                (420, 680, TextSize::LARGEST),
                (420, 300, TextSize::LARGEST),
            ] {
                let contents = "a line that says teh word and then goes on for longer than the \
                                panel is wide, with recieve in it";
                let (app, _scratch, _) = opened_app("spelling-fits", "a.txt", contents);
                let mut window = open_window_sized(app, width, height);
                let mut look = appearance::current();
                look.preferences.text_size = size;
                window.change_appearance(look).focus(true);
                review(&mut window, Command::CheckSpellingFile);
                let first = window.app().layout.spelling.clone().unwrap();
                let frame = window.frame();
                seeddesk_app_media::frame_png::keep(&frame.pixels, frame.width, frame.height, 1);
                let panel = first.device.panel;
                let form = first.form.unwrap();
                let mut areas = vec![form.context, form.field];
                areas.extend(&first.suggestions);
                areas.extend(&first.device.buttons);
                areas.push(first.device.message);
                for (index, area) in areas.iter().enumerate() {
                    assert_eq!(area.intersect(panel), *area, "{width}x{height} {index}");
                    for other in &areas[..index] {
                        assert!(area.intersect(*other).is_empty());
                    }
                }
                if height == 680 {
                    assert_eq!(first.suggestions.len(), 8);
                }
                // Also where no row of them has room, the first is there and the keys reach the
                // others.
                assert_eq!(boxed(&window), "the");
                window.key(Keysym::Down);
                assert_eq!(boxed(&window), "tea");
                press(&mut window, Answer::Next);
                assert_eq!(word(&window.app().app), "recieve");
                let second = window.app().layout.spelling.clone().unwrap();
                assert_eq!(first.device.buttons, second.device.buttons);
                let rows: BTreeSet<_> = second.device.buttons.iter().map(|area| area.y).collect();
                assert!(width == 420 || rows.len() == 1);
            }
        });
    }
}

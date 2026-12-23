//! Find looking through a text away from the window's thread, and the row of the search bar that
//! replaces what it finds. A search under way is held by the test until it lets it answer.
use super::search::Pace;
use super::*;
use crate::document::KeptRange;
use crate::test_support::{
    comparing_app, ctrl_named, named, open_viewer, open_window, open_window_sized, opened_app,
    run_window_command, shifted, shortcut, type_text, with_language, AppearanceGuard,
};
use crate::{inspect, Notepad};
use seeddesk_app_services::regional::Language;
use seeddesk_app_widgets::find_bar::{Entry, Part, Toggle};
use seeddesk_app_window::shell::test::{TestWindow, CTRL, SHIFT};
use seeddesk_app_window::shell::{Application, Keysym, Modifiers};
use seeddesk_ui::appearance::{theme::ThemeName, TextSize};

const CTRL_ALT: Modifiers = Modifiers { alt: true, ..CTRL };

/// An app with `text` open whose searches answer when [`answer`] lets them.
fn held(name: &str, text: &str) -> (App, crate::test_support::ScratchStore) {
    let (mut app, scratch, _) = opened_app(name, "text.txt", text);
    app.search.pace = Pace::Held;
    (app, scratch)
}

fn answer(app: &mut App) {
    while app.step_search_for_test() {}
}

fn document(app: &mut App) -> &mut Document {
    &mut app.active_tab_mut().expect("a tab in front").document
}

fn chosen(app: &App) -> Option<Range<usize>> {
    app.active_tab()?.document.selection()
}

fn content(app: &App) -> &str {
    app.active_tab().expect("a tab in front").document.text()
}

#[test]
fn a_search_under_way_shows_nothing_old_and_answers_where_the_caret_is() {
    let (mut app, _scratch) = held("find-held", "one two one two one");
    document(&mut app).place_caret(5, false);
    app.key(&shortcut('f'));
    assert_eq!(app.search.started, 1, "nothing is looked for yet");
    answer(&mut app);
    type_text(&mut app, "one");
    assert!(app.find.matches().is_empty());
    assert_eq!(app.find.readout(), "Searching…");
    assert!(!app.find.nothing_found(), "nobody knows that yet");
    assert!(app.recording_waits());
    assert_eq!(chosen(&app), None);
    assert!(app.typing_in_find());

    answer(&mut app);
    assert_eq!(app.find.readout(), "2 of 3");
    assert_eq!(chosen(&app), Some(8..11));
    assert!(!app.recording_waits());

    // Asking the same again asks nobody.
    let started = app.search.started;
    app.relook();
    app.refresh_find();
    assert_eq!(app.search.started, started);
}

#[test]
fn only_the_newest_question_is_answered_and_one_search_runs_at_a_time() {
    let (mut app, _scratch) = held("find-superseded", "tea team steam tea");
    app.open_find();
    answer(&mut app);
    let started = app.search.started;
    type_text(&mut app, "tea");
    assert_eq!(app.search.started, started + 1, "one copy of the text");
    type_text(&mut app, "m");
    app.toggle_find(Toggle::WholeWord);
    assert_eq!(app.search.started, started + 1);

    // The first one was called off, so it answers nothing, and the newest question goes out.
    assert!(app.step_search_for_test());
    assert!(app.find.matches().is_empty());
    assert_eq!(app.find.readout(), "Searching…");
    assert_eq!(app.search.started, started + 2);
    assert!(app.step_search_for_test());
    assert_eq!(app.find.matches(), std::slice::from_ref(&(4..8)));
    assert_eq!(chosen(&app), Some(4..8));
    assert!(!app.step_search_for_test());

    // Back to a question that was called off before: it is asked afresh.
    app.toggle_find(Toggle::WholeWord);
    app.toggle_find(Toggle::WholeWord);
    app.toggle_find(Toggle::WholeWord);
    answer(&mut app);
    assert_eq!(app.find.matches().len(), 2);
}

#[test]
fn an_edit_under_a_search_drops_its_answer_and_leaves_the_caret_alone() {
    let (mut app, _scratch) = held("find-edited", "é one, é one");
    app.open_find();
    type_text(&mut app, "one");
    app.find.give_keys(false);
    document(&mut app).place_caret(0, false);
    type_text(&mut app, "x");
    assert_eq!(content(&app), "xé one, é one");
    answer(&mut app);
    assert_eq!(app.find.matches(), [4..7, 12..15]);
    assert_eq!(chosen(&app), None, "typing goes on where it was");
    assert_eq!(document(&mut app).caret(), 1);

    // So does a person who only moved on meanwhile.
    app.key(&shortcut('f'));
    app.find.field_mut().set("é one");
    app.refresh_find();
    document(&mut app).place_caret(8, false);
    answer(&mut app);
    assert_eq!(app.find.matches().len(), 2);
    assert_eq!(chosen(&app), None);
    assert_eq!(document(&mut app).caret(), 8);
}

#[test]
fn what_is_pressed_while_a_search_runs_ends_where_an_instant_one_would() {
    let enter = || named(Key::Enter);
    for (name, keys) in [
        ("once", vec![enter()]),
        ("twice", vec![enter(), enter()]),
        ("back", vec![shifted(Key::Enter)]),
        (
            "to-and-fro",
            vec![enter(), named(Key::Down), named(Key::Up)],
        ),
    ] {
        let run = |pace: Pace| {
            let category = format!("find-arrival-{name}-{pace:?}");
            let (mut app, scratch, _) = opened_app(&category, "text.txt", "a b a b a b a");
            app.search.pace = pace;
            app.open_find();
            type_text(&mut app, "a");
            for key in &keys {
                app.key(key);
            }
            answer(&mut app);
            drop(scratch);
            (chosen(&app), app.find.current_index())
        };
        let instant = run(Pace::AtOnce);
        assert!(instant.0.is_some());
        assert_eq!(run(Pace::Held), instant, "{name}");
    }
}

#[test]
fn a_closed_search_is_called_off_and_never_answers_the_next_one() {
    let (mut app, _scratch) = held("find-closed", "one two");
    app.open_find();
    type_text(&mut app, "one");
    app.key(&named(Key::Escape));
    assert!(!app.find.is_open() && !app.recording_waits());
    assert!(!app.step_search_for_test());
    assert_eq!(chosen(&app), None);
    app.open_find();
    app.find.field_mut().set("two");
    app.refresh_find();
    answer(&mut app);
    assert_eq!(app.find.matches(), std::slice::from_ref(&(4..7)));
}

#[test]
fn each_side_of_a_comparison_and_a_rendered_page_gets_its_own_answer() {
    let (mut app, _scratch, _) = comparing_app(
        "find-sides",
        "c.txt",
        "needle needle\n",
        "a needle\nneedle needle\n",
    );
    app.search.pace = Pace::Held;
    app.focus_draft();
    app.open_find();
    app.find.field_mut().set("needle");
    app.refresh_find();
    // The keyboard goes to the other side before the answer is there.
    app.run_command(Command::FocusReference);
    answer(&mut app);
    assert!(app.find_in_reference);
    assert_eq!(app.find.matches().len(), 2);
    app.focus_draft();
    assert!(app.find.matches().is_empty(), "those stood on the left");
    answer(&mut app);
    assert!(!app.find_in_reference);
    assert_eq!(app.find.matches().len(), 3);

    let (mut app, _scratch, _) = opened_app("find-page", "page.md", "# needle\n\n**nee**dle\n");
    app.search.pace = Pace::Held;
    app.open_find();
    app.find.field_mut().set("needle");
    app.refresh_find();
    app.run_command(Command::RenderMarkdown);
    crate::test_support::measured(&mut app);
    answer(&mut app);
    assert!(app.find_on_page);
    assert_eq!(app.find.matches().len(), 2, "the words, not the marks");
    app.run_command(Command::RenderMarkdown);
    answer(&mut app);
    assert!(!app.find_on_page);
    assert_eq!(app.find.matches().len(), 1);
}

#[test]
fn the_worker_wakes_the_window_with_the_answer_to_the_newest_question() {
    let text = "lorem ipsum ".repeat(40_000);
    let (mut app, _scratch, _) = opened_app("find-worker", "long.txt", &text);
    app.search.pace = Pace::Worker;
    let (rung, heard) = std::sync::mpsc::channel();
    let rung = std::sync::Mutex::new(rung);
    app.wake.install(move || {
        let _ = rung.lock().unwrap().send(());
    });
    app.open_find();
    type_text(&mut app, "ips");
    type_text(&mut app, "um");
    while app.search.waiting() {
        heard.recv().expect("the worker rings");
        app.poll_search();
    }
    assert_eq!(app.find.matches().len(), 40_000);
    assert_eq!(chosen(&app), Some(6..11));
    assert_eq!(app.find.current_index(), Some(0));
}

#[test]
fn a_text_command_rings_instead_of_being_looked_for() {
    let (mut app, _scratch, _) = opened_app("tools-ring", "text.txt", "b\na\n");
    let rings = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = rings.clone();
    app.wake.install(move || {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    app.disk_watch = None;
    app.last_poll = Some(Instant::now());
    let before = rings.load(std::sync::atomic::Ordering::SeqCst);
    app.run_command(Command::CountWordsInFile);
    assert!(app.authoring_pending());
    assert!(rings.load(std::sync::atomic::Ordering::SeqCst) > before);
    assert!(app
        .maintenance_wait(app.last_poll.unwrap())
        .is_none_or(|wait| wait > super::super::TICK));
}

fn focused(app: App) -> TestWindow<Notepad> {
    let mut window = open_window(app);
    window.focus(true);
    window
}

fn app(window: &TestWindow<Notepad>) -> &App {
    &window.app().app
}

fn text(window: &TestWindow<Notepad>) -> &str {
    content(app(window))
}

/// Where a part of the search bar stands, in the window's logical pixels.
fn part(window: &TestWindow<Notepad>, part: Part) -> Rect {
    let band = window.app().layout.find.expect("the search bar");
    band.bar
        .parts()
        .into_iter()
        .find(|(shown, _)| *shown == part)
        .unwrap_or_else(|| panic!("{part:?} shows"))
        .1
}

fn undo(window: &mut TestWindow<Notepad>) {
    window.with(|notepad, _| notepad.app.run_command(Command::Undo));
    window.turn();
}

#[test]
fn control_h_opens_the_row_with_nothing_to_find_and_enter_goes_from_match_to_match() {
    let (app_, _scratch, _) = opened_app("replace-row", "text.txt", "cat dog Cat dog cat");
    let mut window = focused(app_);
    window.chord(CTRL, Keysym::h);
    assert!(app(&window).find.replace_is_open());
    assert!(app(&window).modal.is_none(), "nothing stands over the text");
    assert_eq!(app(&window).find.typing(), Some(Entry::Query));
    window.type_text("cat");
    assert_eq!(app(&window).find.readout(), "1 of 3");

    window.key(Keysym::Tab).type_text("catcat");
    assert_eq!(app(&window).find.typing(), Some(Entry::Replacement));
    assert_eq!(app(&window).find.query(), "cat");
    window.key(Keysym::Return);
    assert_eq!(text(&window), "catcat dog Cat dog cat");
    assert_eq!(chosen(app(&window)), Some(11..14), "the next one");
    assert_eq!(app(&window).find.typing(), Some(Entry::Replacement));
    window.key(Keysym::Return);
    assert_eq!(text(&window), "catcat dog catcat dog cat");
    assert_eq!(chosen(app(&window)), Some(22..25));

    // Each is a step of its own, and the match it brings back is replaced again by Enter.
    undo(&mut window);
    assert_eq!(text(&window), "catcat dog Cat dog cat");
    assert_eq!(chosen(app(&window)), Some(11..14));
    undo(&mut window);
    assert_eq!(text(&window), "cat dog Cat dog cat");
    window.key(Keysym::Return);
    assert_eq!(text(&window), "catcat dog Cat dog cat");

    window.chord(SHIFT, Keysym::ISO_Left_Tab);
    assert_eq!(app(&window).find.typing(), Some(Entry::Query));
    window.chord(SHIFT, Keysym::ISO_Left_Tab);
    assert_eq!(app(&window).find.typing(), Some(Entry::Replacement));

    window.key(Keysym::Escape);
    assert!(!app(&window).find.is_open() && app(&window).text_has_keys());
    window.key(Keysym::End).type_text("!");
    assert_eq!(text(&window), "catcat dog Cat dog cat!");

    // Both boxes are as they were, and the keys go where there is something left to say.
    window.chord(CTRL, Keysym::h);
    assert_eq!(app(&window).find.replacement(), "catcat");
    assert_eq!(app(&window).find.query(), "cat");
    assert_eq!(app(&window).find.typing(), Some(Entry::Replacement));
    window.key(Keysym::Escape).chord(CTRL, Keysym::f);
    assert!(!app(&window).find.replace_is_open());
}

#[test]
fn the_row_starts_with_what_is_selected_but_not_with_the_match_it_shows() {
    let (mut app_, _scratch, _) = opened_app("replace-seed", "text.txt", "Dog cat dog");
    document(&mut app_).select_range(4..7);
    app_.run_command(Command::ReplaceInFile);
    assert_eq!(app_.find.query(), "cat");
    assert_eq!(app_.find.typing(), Some(Entry::Replacement));
    app_.find.field_mut().set("dog");
    app_.refresh_find();
    assert_eq!(chosen(&app_), Some(8..11));
    app_.find_step(Toward::Later);
    assert_eq!(chosen(&app_), Some(0..3));
    app_.run_command(Command::ReplaceInFile);
    assert_eq!(app_.find.query(), "dog", "not the Dog it stands on");
}

#[test]
fn a_match_out_of_sight_is_shown_before_it_is_replaced() {
    let (mut app_, _scratch, _) = opened_app("replace-unseen", "text.txt", "a b a b a");
    app_.run_command(Command::ReplaceInFile);
    app_.find.field_mut().set("a");
    app_.refresh_find();
    document(&mut app_).place_caret(3, false);
    app_.replace_one();
    assert_eq!(content(&app_), "a b a b a");
    assert_eq!(chosen(&app_), Some(4..5));
    app_.replace_one();
    assert_eq!(content(&app_), "a b  b a");
    // The last one leaves nothing, and the caret behind it.
    app_.replace_one();
    app_.replace_one();
    assert_eq!(content(&app_), " b  b ");
    assert!(app_.find.nothing_found());
    app_.replace_one();
    assert_eq!(content(&app_), " b  b ");
}

#[test]
fn replacing_while_a_search_runs_takes_the_matches_one_by_one_as_they_arrive() {
    let (mut app, _scratch) = held("replace-held", "cat cat cat");
    app.run_command(Command::ReplaceInFile);
    answer(&mut app);
    type_text(&mut app, "cat");
    app.key(&named(Key::Tab));
    type_text(&mut app, "x");
    app.key(&named(Key::Enter));
    app.key(&named(Key::Enter));
    assert_eq!(content(&app), "cat cat cat", "no match is known yet");
    answer(&mut app);
    assert_eq!(content(&app), "x x cat");
    assert_eq!(chosen(&app), Some(4..7));
    app.run_command(Command::Undo);
    assert_eq!(content(&app), "x cat cat", "one step each");
    answer(&mut app);
    assert_eq!(chosen(&app), Some(2..5));
}

#[test]
fn replace_all_is_one_step_and_the_bar_stays() {
    let (app_, _scratch, _) = opened_app("replace-all", "text.txt", "cat Cat\ncat");
    let mut window = focused(app_);
    window.chord(CTRL, Keysym::h).type_text("cat");
    window.key(Keysym::Tab).type_text("dog");
    window.click_in(part(&window, Part::ReplaceAll)).turn();
    assert_eq!(text(&window), "dog dog\ndog");
    assert!(app(&window).find.replace_is_open());
    assert_eq!(
        app(&window).text_tool_words().as_deref(),
        Some("Replaced 3 matches in this file")
    );
    assert!(app(&window).find.nothing_found());
    undo(&mut window);
    assert_eq!(text(&window), "cat Cat\ncat");
    assert_eq!(app(&window).find.matches().len(), 3);

    // From the keyboard, with the options Find has.
    window.click_in(part(&window, Part::MatchCase));
    window.chord(CTRL_ALT, Keysym::Return).turn();
    assert_eq!(text(&window), "dog Cat\ndog");
}

#[test]
fn replacing_in_a_selection_never_reaches_past_it() {
    let source = "cat cat\ncat cat\ncat cat\n";
    let (mut app_, _scratch, _) = opened_app("replace-selection", "text.txt", source);
    document(&mut app_).select_range(4..15);
    let mut window = focused(app_);
    assert!(run_window_command(
        &mut window,
        Command::ReplaceInSelection as u32
    ));
    window.turn();
    assert_eq!(app(&window).find.query(), "", "the selection is the place");
    window.type_text("cat").key(Keysym::Tab).type_text("tiger");
    assert_eq!(app(&window).find.matches(), [4..7, 8..11, 12..15]);
    assert_eq!(app(&window).find.checked(Part::ReplaceScope), Some(true));

    window.key(Keysym::Return);
    assert_eq!(text(&window), "cat tiger\ncat cat\ncat cat\n");
    assert_eq!(app(&window).find.matches().len(), 2);
    window.click_in(part(&window, Part::ReplaceAll)).turn();
    assert_eq!(text(&window), "cat tiger\ntiger tiger\ncat cat\n");
    assert_eq!(
        app(&window).text_tool_words().as_deref(),
        Some("Replaced 2 matches in the selection")
    );
    window.chord(CTRL_ALT, Keysym::Return).turn();
    assert_eq!(text(&window), "cat tiger\ntiger tiger\ncat cat\n");
    undo(&mut window);
    undo(&mut window);
    assert_eq!(text(&window), source);
    assert_eq!(app(&window).find.matches(), [4..7, 8..11, 12..15]);

    // Letting go of the limit finds the whole file again, and nothing is left to limit it to.
    window.click_in(part(&window, Part::ReplaceScope));
    assert_eq!(app(&window).find.matches().len(), 6);
    assert!(!app(&window).find.enabled(Part::ReplaceScope));

    // A selection made meanwhile can be kept to from the bar itself.
    window.with(|notepad, desk| {
        document(&mut notepad.app).select_range(0..8);
        desk.redraw(notepad.window);
    });
    window.turn();
    window.click_in(part(&window, Part::ReplaceScope));
    assert_eq!(app(&window).find.matches(), [0..3, 4..7]);
    window.key(Keysym::Escape);
    let kept = app(&window).active_tab().unwrap().document.kept_range();
    assert_eq!(kept, &KeptRange::Whole);
}

#[test]
fn a_selection_that_is_gone_is_never_taken_for_the_whole_file() {
    let (mut app_, _scratch, _) = opened_app("replace-lost", "text.txt", "cat cat cat");
    document(&mut app_).select_range(0..7);
    app_.run_command(Command::ReplaceInSelection);
    app_.find.field_mut().set("cat");
    app_.refresh_find();
    assert_eq!(app_.find.matches().len(), 2);
    document(&mut app_).select_range(0..11);
    app_.paste_for_test("");
    app_.find.give_keys(false);
    app_.paste_for_test("cat cat cat cat");
    app_.settle_replace();
    assert_eq!(document(&mut app_).kept_range(), &KeptRange::Lost);
    assert!(app_.find.matches().is_empty());
    assert!(!app_.find.enabled(Part::ReplaceAll));
    app_.replace_every_match();
    app_.tick(Instant::now());
    assert_eq!(content(&app_), "cat cat cat cat");
    // The bar still says it is limited, and lets go of that when asked.
    assert_eq!(app_.find.checked(Part::ReplaceScope), Some(true));
    app_.find_asked(Asked::Replacing(find_bar::Replacing::Scope));
    assert_eq!(app_.find.matches().len(), 4);

    // Another tab has no limit of its own.
    document(&mut app_).select_range(4..7);
    app_.run_command(Command::ReplaceInSelection);
    app_.new_local_tab();
    app_.settle_replace();
    assert_eq!(app_.find.checked(Part::ReplaceScope), Some(false));
}

#[test]
fn the_replace_box_edits_and_uses_the_clipboard_as_the_find_box_does() {
    let (app_, _scratch, _) = opened_app("replace-box", "text.txt", "cat");
    let mut window = focused(app_);
    window.chord(CTRL, Keysym::h).type_text("cat");
    window.click_in(part(&window, Part::Replacement));
    assert_eq!(app(&window).find.typing(), Some(Entry::Replacement));
    assert!(window.text_input_context().is_some());
    window.type_text("one two");
    window.chord(CTRL, Keysym::a).chord(CTRL, Keysym::x);
    assert_eq!(window.copied_text().as_deref(), Some("one two"));
    assert_eq!(app(&window).find.replacement(), "");
    window.chord(CTRL, Keysym::z);
    assert_eq!(app(&window).find.replacement(), "one two");
    window.key(Keysym::End);
    window.put_text_on_clipboard(" three\n");
    window.chord(CTRL, Keysym::v).settle_transfers();
    assert_eq!(app(&window).find.replacement(), "one two three");
    assert_eq!((app(&window).find.query(), text(&window)), ("cat", "cat"));

    // What was asked for one box never lands in the other.
    let app_ = &mut window.app_mut().app;
    let late = app_.paste_destination().unwrap();
    app_.key(&named(Key::Tab));
    app_.pasted(&late, "late");
    assert_eq!(app_.find.query(), "cat");
    assert!(!app_.find.replacement().contains("late"));
    app_.key(&ctrl_named(Key::Enter));
    assert_eq!(content(app_), "cat", "no line is broken behind the bar");
}

#[test]
fn nothing_is_replaced_in_a_text_that_cannot_be_changed() {
    let mut viewer = open_viewer(None);
    viewer.focus(true).chord(CTRL, Keysym::h);
    assert!(!app(&viewer).find.is_open());

    let ready = |app: &mut App| {
        app.settle_replace();
        app.find.enabled(Part::ReplaceOne) || app.find.enabled(Part::ReplaceAll)
    };
    let (mut page, _scratch, _) = opened_app("replace-page", "page.md", "cat cat");
    page.run_command(Command::ReplaceInFile);
    page.find.field_mut().set("cat");
    page.refresh_find();
    assert!(ready(&mut page));
    page.run_command(Command::RenderMarkdown);
    crate::test_support::measured(&mut page);
    assert!(page.find_on_page && page.find.matches().len() == 2);
    assert!(!ready(&mut page));
    page.replace_one();
    page.replace_every_match();
    page.tick(Instant::now());
    assert_eq!(content(&page), "cat cat");
    page.close_find();
    page.run_command(Command::ReplaceInFile);
    assert!(!page.find.is_open());

    let (mut sides, _scratch, _) = comparing_app("replace-side", "c.txt", "cat\n", "cat cat\n");
    sides.focus_draft();
    sides.run_command(Command::ReplaceInFile);
    sides.find.field_mut().set("cat");
    sides.refresh_find();
    assert!(ready(&mut sides));
    sides.run_command(Command::FocusReference);
    assert!(sides.find_in_reference && !ready(&mut sides));
    assert!(!sides.command_enabled(Command::ReplaceInFile));

    let (mut damaged, _scratch, _) = opened_app("replace-damaged", "text.txt", "cat");
    damaged.active_tab_mut().unwrap().content_state = ContentState::Damaged;
    assert!(!damaged.command_enabled(Command::ReplaceInFile));
    damaged.run_command(Command::ReplaceInFile);
    assert!(!damaged.find.is_open());
}

#[test]
fn a_press_on_a_button_that_was_off_does_nothing_once_it_is_on() {
    let (app_, _scratch) = held("replace-press", "cat cat");
    let mut window = focused(app_);
    window.chord(CTRL, Keysym::h).type_text("cat");
    let (x, y) = part(&window, Part::ReplaceAll).middle();
    window.move_to(x, y).press(BTN_LEFT);
    answer(&mut window.app_mut().app);
    window.turn();
    assert!(app(&window).find.enabled(Part::ReplaceAll));
    window.release(BTN_LEFT).turn();
    assert_eq!(text(&window), "cat cat");
    window.click(x, y).turn();
    assert_eq!(text(&window), " ");
}

#[test]
fn the_row_is_described_to_point_at_and_to_a_screen_reader() {
    let (app_, _scratch, _) = opened_app("replace-described", "text.txt", "cat cat");
    let mut window = focused(app_);
    window.screen_reader();
    window.chord(CTRL, Keysym::h).type_text("cat");
    window.key(Keysym::Tab);
    let revision = |window: &mut TestWindow<Notepad>| {
        let id = window.window();
        window.app().accessibility_controls_revision(id).unwrap()
    };
    let empty = revision(&mut window);
    let told = window.described();
    window.type_text("dog");
    assert_ne!(revision(&mut window), empty);
    assert!(window.described() > told, "a reader hears of it");

    for (what, role, label) in [
        (Part::Query, "text-field", "Find: cat"),
        (Part::Replacement, "text-field", "Replace with: dog"),
        (Part::ReplaceOne, "button", "Replace"),
        (Part::ReplaceAll, "button", "Replace all"),
        (Part::ReplaceScope, "checkbox", "In selection"),
    ] {
        let (x, y) = part(&window, what).middle();
        let said = window.inspect(x, y).expect("the bar answers");
        let node = said["nodes"].as_array().unwrap().last().unwrap();
        assert_eq!(
            (&node["role"], &node["label"]),
            (&role.into(), &label.into())
        );
        let notepad = window.app();
        let inventory = inspect::inventory(&notepad.app, &notepad.layout, 256);
        let node = inventory
            .nodes
            .iter()
            .find(|node| node.role == role && node.label == label)
            .unwrap_or_else(|| panic!("{label} is listed"));
        let state = node.interaction;
        if role == "text-field" {
            assert_eq!(state.focused, Some(what == Part::Replacement), "{label}");
        }
        if what == Part::ReplaceScope {
            assert_eq!(state.checked, Some(false));
        }
    }
    let names = app(&window).window_commands();
    for name in ["Replace", "Replace all", "Switch between Find and Replace"] {
        let entry = names.commands.iter().find(|entry| entry.name == name);
        assert!(entry.is_some_and(|entry| entry.enabled), "{name}");
    }
}

#[test]
fn the_row_stays_inside_a_narrow_window_with_the_largest_text_in_every_look() {
    let appearance = AppearanceGuard::new();
    for (theme, language) in [
        ("original", Language::English),
        ("paper", Language::English),
        ("paper", Language::German),
    ] {
        for (width, size) in [(960, TextSize::STANDARD), (420, TextSize::LARGEST)] {
            appearance.adopt_with(|next| {
                next.preferences.text_size = size;
                next.preferences.theme = ThemeName::new(theme).expect("a shipped theme");
            });
            with_language(language, || {
                let source = "A cat sat with another cat.\nThe cat slept.\nNo dog was there.\n";
                let name = format!("replace-look-{theme}-{width}-{language:?}");
                let (mut app_, _scratch, _) = opened_app(&name, "text.txt", source);
                document(&mut app_).select_range(0..42);
                let mut window = open_window_sized(app_, width, 680);
                window.focus(true);
                run_window_command(&mut window, Command::ReplaceInSelection as u32);
                window.turn();
                window.type_text("cat").key(Keysym::Tab).type_text("tiger");
                window.key(Keysym::Return);
                let layout = &window.app().layout;
                let band = layout.find.unwrap();
                let parts = band.bar.parts();
                assert_eq!(parts.len(), 11);
                for (part, area) in parts {
                    assert!(
                        area.x >= 0 && area.right() <= width && area.bottom() <= band.area.bottom(),
                        "{part:?} {area:?} at {width}"
                    );
                }
                assert!(layout.text.height > 250, "{:?}", layout.text);
                assert_eq!(app(&window).find.matches().len(), 2);
            });
        }
    }
}

#[test]
fn the_row_changes_its_words_with_the_language_and_keeps_what_is_typed() {
    let (app_, _scratch, _) = opened_app("replace-language", "a.txt", "cat cat");
    let mut window = focused(app_);
    window.chord(CTRL, Keysym::h).type_text("cat");
    window.key(Keysym::Tab).type_text("dog");
    with_language(Language::German, || {
        window.with(|notepad, desk| notepad.appearance_changed(desk, true));
        window.turn();
        for (what, label) in [
            (Part::Replacement, "Ersetzen durch: dog"),
            (Part::ReplaceAll, "Alle ersetzen"),
        ] {
            let (x, y) = part(&window, what).middle();
            let said = window.inspect(x, y).unwrap();
            let node = said["nodes"].as_array().unwrap().last().unwrap();
            assert_eq!(node["label"], label);
        }
    });
}

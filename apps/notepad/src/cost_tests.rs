//! What the window does again, and what it does not: each test counts work, or compares what was
//! kept with the same thing made afresh, and none of them measures time.
use super::*;
use crate::test_support::{
    comparing_app, drain_store, measure, named, open_app, open_window, opened_app, paint_frame,
    typed, ScratchStore,
};
use crate::Notepad;
use seeddesk_app_drawing::frames::Damage;
use seeddesk_app_window::shell::test::{Picture, TestWindow, CTRL};
use seeddesk_app_window::shell::{Application, Keysym};
use std::sync::mpsc;

/// Two dozen lines, each long enough for three rows or more of an ordinary window, which has room
/// for more than two dozen rows and fewer than all of them.
fn medium_lines() -> Vec<String> {
    let words = "the quick brown fox jumps over the lazy dog and writes about it ".repeat(5);
    (0..24).map(|line| format!("{line}: {words}")).collect()
}

fn lined_app(name: &str, text: &str) -> (App, ScratchStore) {
    let (mut app, scratch) = App::scratch(name);
    app.tabs[0].document = Document::new(text, LineEnding::Lf);
    app.tabs[0].measure();
    app.wrap = true;
    (app, scratch)
}

fn rows_of(app: &App) -> Vec<Row> {
    let tab = app.active_tab().unwrap();
    (0..tab.row_count()).map(|index| tab.row(index)).collect()
}

#[test]
fn a_medium_wrapped_document_is_broken_once_and_then_only_where_it_is_edited() {
    // With a character that is not ASCII in it, so these lines really are shaped.
    let text = medium_lines().join(" é\n");
    let (mut app, _scratch) = lined_app("medium-wrap", &text);
    let (first, mut fonts) = measure(&mut app, 960, 680, 1);
    let lines = app.tabs[0].document.line_count();
    assert!(lines <= first.visible_rows() && app.tabs[0].row_count() > first.visible_rows());
    assert!(first.vertical.is_some());
    // Once at the whole width, to find the scrollbar is needed, and once beside it.
    assert_eq!(app.tabs[0].rows.shaped_line_builds, 2 * lines);

    crate::editor::take_wrap_probes();
    for _ in 0..5 {
        let again = view::layout(&mut app, &mut fonts);
        assert_eq!(again.text, first.text);
    }
    assert_eq!(app.tabs[0].rows.shaped_line_builds, 2 * lines);
    assert_eq!(crate::editor::take_wrap_probes(), 0);

    for edits in 1..=3 {
        app.key(&typed("é"));
        view::layout(&mut app, &mut fonts);
        assert_eq!(
            app.tabs[0].rows.shaped_line_builds,
            2 * lines + 2 * edits,
            "only the edited line is broken again, at either width"
        );
    }

    // The rows kept are the rows a window opened on the same text finds.
    let text = app.tabs[0].document.text().to_owned();
    let (mut fresh, _scratch) = lined_app("medium-wrap-fresh", &text);
    measure(&mut fresh, 960, 680, 1);
    assert_eq!(rows_of(&app), rows_of(&fresh));
}

#[test]
fn the_scrollbar_of_a_wrapped_document_comes_and_goes_with_its_rows() {
    let lines = medium_lines();
    let (mut app, _scratch) = lined_app("medium-wrap-bar", "");
    let (_, mut fonts) = measure(&mut app, 960, 680, 1);
    let mut shown = HashSet::new();
    // Growing past the window and shrinking back, each step agrees with a window that never
    // showed anything else.
    for count in (1..=lines.len()).chain((1..lines.len()).rev()) {
        let text = lines[..count].join("\n");
        app.tabs[0].document.replace_all(&text, LineEnding::Lf);
        app.tabs[0].measure();
        let layout = view::layout(&mut app, &mut fonts);
        let (mut fresh, _scratch) = lined_app("medium-wrap-bar-fresh", &text);
        let (expected, _) = measure(&mut fresh, 960, 680, 1);
        assert_eq!(layout.text, expected.text, "{count} lines");
        assert_eq!(layout.vertical, expected.vertical, "{count} lines");
        assert_eq!(rows_of(&app), rows_of(&fresh), "{count} lines");
        shown.insert(layout.vertical.is_some());
    }
    assert_eq!(shown.len(), 2, "with the scrollbar and without it");
}

#[test]
fn an_edit_keeps_the_rows_laid_out_of_every_other_line() {
    let text = (0..20)
        .map(|line| format!("line {line}\twith é and a tab"))
        .collect::<Vec<_>>()
        .join("\n");
    let (mut app, _scratch) = lined_app("kept-rows", &text);
    app.wrap = false;
    let (layout, mut fonts) = measure(&mut app, 960, 680, 1);
    let shaped = |app: &App, layout: &Layout, row: usize| {
        crate::editor::row_text(app, layout, row).expect("a row of text")
    };
    let before: Vec<_> = (0..20).map(|row| shaped(&app, &layout, row)).collect();
    let builds = app.tabs[0].editor_cache.borrow().builds;

    // Typing on one line shapes that line alone.
    let at = app.tabs[0].document.line_end(7);
    app.tabs[0].document.place_caret(at, false);
    app.key(&typed("x"));
    let layout = view::layout(&mut app, &mut fonts);
    for (row, before) in before.iter().enumerate() {
        let now = shaped(&app, &layout, row);
        assert_eq!(
            std::sync::Arc::ptr_eq(&now.line, &before.line),
            row != 7,
            "line {row}"
        );
        assert_eq!(now.source_start(), app.tabs[0].document.line_start(row));
        assert_eq!(now.source_end(), app.tabs[0].document.line_end(row));
    }
    assert_eq!(app.tabs[0].editor_cache.borrow().builds, builds + 1);

    // A new line moves the ones below it down, and they come along.
    app.key(&named(Key::Enter));
    let layout = view::layout(&mut app, &mut fonts);
    for row in (0..20).filter(|row| *row != 7) {
        let moved = row + usize::from(row > 7);
        let now = shaped(&app, &layout, moved);
        assert!(
            std::sync::Arc::ptr_eq(&now.line, &before[row].line),
            "line {row}"
        );
        assert_eq!(now.source_start(), app.tabs[0].document.line_start(moved));
        assert_eq!(now.line_origin(), app.tabs[0].document.line_start(moved));
    }

    // What is drawn from them is what a window that kept nothing draws.
    let (_, kept) = paint_frame(&mut app, &mut fonts);
    app.tabs[0].editor_cache.get_mut().clear();
    let (_, fresh) = paint_frame(&mut app, &mut fonts);
    assert!(kept == fresh);
}

#[test]
fn a_row_whose_text_changed_is_never_taken_for_the_one_kept() {
    // Every line alike but for its spaces and tabs, which may take up the same room.
    let (mut app, _scratch) = lined_app("kept-rows-alike", "aaa\tb\naaa b\naaa\tb\naaa b");
    app.wrap = false;
    let (_, mut fonts) = measure(&mut app, 960, 680, 1);
    paint_frame(&mut app, &mut fonts);
    for (at, text) in [(3, ""), (0, "\n"), (2, "\t"), (9, " "), (0, "é")] {
        let document = &mut app.tabs[0].document;
        document.place_caret(at, false);
        if text.is_empty() {
            document.place_caret(at + 1, true);
            document.insert(" ");
        } else {
            document.insert(text);
        }
        app.tabs[0].measure();
        let (_, kept) = paint_frame(&mut app, &mut fonts);
        app.tabs[0].editor_cache.get_mut().clear();
        let (_, fresh) = paint_frame(&mut app, &mut fonts);
        assert!(kept == fresh, "after {text:?} at {at}");
    }
}

#[test]
fn the_words_changed_on_a_row_are_found_once_for_both_sides_and_every_frame() {
    let side = |word: &str| {
        (0..40)
            .map(|line| format!("line {line} says {word}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let (mut app, _scratch, _) =
        comparing_app("changed-words", "c.txt", &side("before"), &side("after"));
    let (layout, mut fonts) = measure(&mut app, 960, 680, 1);
    let found = |app: &App| {
        let view = app.active_tab().unwrap().comparison.as_ref().unwrap();
        view.parts_found.get()
    };
    let (_, first) = paint_frame(&mut app, &mut fonts);
    let shown = (layout.visible_rows() + 1).min(40);
    assert_eq!(found(&app), shown, "once a row, not once a side");
    let (_, second) = paint_frame(&mut app, &mut fonts);
    assert_eq!(found(&app), shown, "and not again for the next frame");
    assert!(first == second);

    // An edit makes other rows, whose words are found afresh.
    app.key(&typed("x"));
    paint_frame(&mut app, &mut fonts);
    assert!(found(&app) > shown);
}

#[test]
fn a_window_of_ordinary_rows_never_wakes_the_glyph_worker() {
    let (app, _scratch) = lined_app("quiet-worker", &"an ordinary line\n".repeat(60));
    let mut window = open_window(app);
    window.focus(true);
    window.wheel(3, false);
    window.type_text("typing");
    window.repaint();
    assert_eq!(window.app().fonts.paint_prunes(), 0);

    // A long row is the worker's, and it hears once the row has left the window.
    let long = "a".repeat(400);
    window.with(|notepad, _| {
        notepad.app.wrap = false;
        notepad.app.tabs[0]
            .document
            .replace_all(&long, LineEnding::Lf);
        notepad.app.after_edit();
    });
    window.repaint();
    assert_eq!(window.app().fonts.paint_prunes(), 0, "still shown");
    window.with(|notepad, _| {
        notepad.app.tabs[0].document.replace_all("", LineEnding::Lf);
        notepad.app.after_edit();
    });
    window.repaint();
    assert_eq!(window.app().fonts.paint_prunes(), 1);
    window.repaint();
    assert_eq!(window.app().fonts.paint_prunes(), 1);
}

#[test]
fn a_key_lays_the_window_out_once_and_an_idle_turn_not_at_all() {
    let (app, _scratch) = lined_app("layout-count", &"some words to move about in\n".repeat(80));
    let mut window = open_window(app);
    window.focus(true);
    window.turn();
    view::take_layouts();
    for _ in 0..4 {
        window.turn();
        window.repaint();
    }
    assert_eq!(view::take_layouts(), 0, "nothing changed");

    window.type_text("a");
    assert_eq!(view::take_layouts(), 1, "where the text stands now");
    window.key(Keysym::Right);
    assert_eq!(view::take_layouts(), 1);

    // Scrolling moves the caret's place in the window and the scrollbar.
    window.wheel(2, false);
    assert!(view::take_layouts() <= 2);
    window.turn();
    assert_eq!(view::take_layouts(), 0);
}

/// Whatever was skipped, the layout a window is left with is the one measuring it again gives.
#[test]
fn the_layout_kept_after_every_kind_of_input_is_the_one_made_afresh() {
    let text = medium_lines().join(" é\n");
    let (app, _scratch) = lined_app("layout-kept", &text);
    let mut window = open_window(app);
    window.focus(true);
    let check = |window: &mut TestWindow<Notepad>, what: &str| {
        let caret = window
            .text_input_context()
            .map(|context| context.cursor_rectangle);
        let kept = format!("{:?}", window.app().layout);
        window.with(|notepad, _| notepad.app.laid_out(false));
        window.turn();
        assert_eq!(kept, format!("{:?}", window.app().layout), "{what}");
        assert_eq!(
            caret,
            window
                .text_input_context()
                .map(|context| context.cursor_rectangle),
            "the caret after {what}"
        );
    };
    check(&mut window, "opening");
    for (what, key) in [
        ("down", Keysym::Down),
        ("end", Keysym::End),
        ("a page down", Keysym::Page_Down),
        ("enter", Keysym::Return),
        ("backspace", Keysym::BackSpace),
        ("a page up", Keysym::Page_Up),
    ] {
        window.key(key);
        check(&mut window, what);
    }
    window.type_text("more words than the line held before, so that it takes another row");
    check(&mut window, "typing");
    window.wheel(4, false);
    check(&mut window, "scrolling");
    window.chord(CTRL, Keysym::End);
    check(&mut window, "the end of the text");
    window.resize(700, 420);
    check(&mut window, "a resize");
    window.set_scale(2);
    check(&mut window, "another screen");
    window.chord(CTRL, Keysym::plus);
    check(&mut window, "zooming");
    window.chord(CTRL, Keysym::f);
    check(&mut window, "opening Find");
    window.type_text("fox");
    check(&mut window, "searching");
    window.key(Keysym::Escape);
    check(&mut window, "closing Find");
    window.text_input_preedit("にほん", 0, 3);
    let serial = window.text_input_serial();
    window.text_input_done(serial);
    check(&mut window, "composing");
    window.chord(CTRL, Keysym::t);
    check(&mut window, "another tab");
    window.chord(CTRL, Keysym::z);
    check(&mut window, "undo");
}

#[test]
fn the_toolbar_is_drawn_whoever_draws_it() {
    let (app, _scratch) = lined_app("toolbar", "text");
    let mut window = open_window(app);
    let toolbar = |window: &TestWindow<Notepad>, picture: &Picture| {
        let area = window.app().layout.tools[0].rect;
        picture.colours(area).len()
    };
    let shown = window.repaint();
    assert!(toolbar(&window, &shown) > 2, "the shell draws its buttons");
    // Under a panel the shell draws no toolbar, and the window's own stands there dimmed.
    window.with(|notepad, _| {
        let name = notepad.app.tabs[0].record.id.clone();
        notepad.app.open_confirm_modal(
            name,
            Question::new(
                "Title",
                "Words",
                vec![question::Choice::new(
                    Unsaved::Cancel,
                    "Cancel",
                    seeddesk_app_widgets::controls::Look::Plain,
                )],
                0,
            ),
            None,
            true,
        );
    });
    let covered = window.repaint();
    assert!(toolbar(&window, &covered) > 2, "and the window draws them");
}

#[test]
fn a_part_of_the_window_repainted_is_what_the_whole_shows_there() {
    let source = "fn main() {\n    let value = \"text\"; // é\n}\n".repeat(30);
    let (app, _scratch, _) = opened_app("partial", "partial.rs", &source);
    let mut window = open_window(app);
    window.focus(true);
    window.set_scale(2);
    let whole = window.repaint();
    let id = window.window();
    let text = window.app().layout.text;
    view::take_rows_painted();
    window.repaint();
    let every = view::take_rows_painted();
    for area in [
        Rect::new(120, 200, 90, 30),
        Rect::new(0, 0, 300, 40),
        Rect::new(400, 60, 37, 11),
        Rect::new(0, 660, 960, 20),
        Rect::new(930, 100, 30, 400),
    ] {
        window.with(|_, desk| desk.damage(id, Damage::Area(area)));
        window.turn();
        assert_eq!(window.repainted(), Damage::Area(area));
        assert!(window.frame() == whole, "{area:?}");
        let rows = view::take_rows_painted();
        let reached = Rect::new(area.x * 2, area.y * 2, area.width * 2, area.height * 2)
            .intersect(Rect::new(0, text.y, 1920, text.height));
        let line = window.app().layout.line_height;
        assert!(
            rows as i32 <= reached.height / line + 4,
            "{rows} rows for {area:?}"
        );
        assert!(rows < every);
    }
}

/// A partial repaint belongs to the last whole frame: the rows it leaves alone stay known.
#[test]
fn a_partial_repaint_forgets_nothing_of_the_rows_it_leaves_alone() {
    let source = format!("{}\n{}", "a".repeat(400), "b".repeat(400));
    let (mut app, _scratch) = lined_app("partial-kept", &source);
    app.wrap = false;
    let mut window = open_window(app);
    window.with(|notepad, _| notepad.fonts.finish_paint());
    window.repaint();
    let work = window.app().fonts.paint_work_counts();
    let id = window.window();
    let text = window.app().layout.text;
    window.with(|_, desk| {
        desk.damage(id, Damage::Area(Rect::new(text.x, text.y, 40, 4)));
    });
    window.turn();
    assert!(!window.app().fonts.paint_pending());
    window.repaint();
    assert!(!window.app().fonts.paint_pending());
    assert_eq!(window.app().fonts.paint_work_counts(), work);
}

/// What a screen reader is told of the window's controls now.
fn described(window: &mut TestWindow<Notepad>) -> (Option<u64>, String) {
    let id = window.window();
    let mut found = None;
    window.with(|notepad, desk| {
        let revision = notepad.accessibility_controls_revision(id);
        let answer = seeddesk_app_ui::inventory::semantic(|| notepad.inventory(desk, id, u32::MAX));
        found = Some((
            revision,
            serde_json::to_string(&answer).expect("a description"),
        ));
    });
    found.unwrap()
}

#[test]
fn the_pointer_over_a_control_repaints_it_and_tells_a_reader_nothing() {
    let (mut app, _scratch) = lined_app("hover", &"words\n".repeat(90));
    app.new_local_tab();
    app.select_tab(0);
    app.find.open(Some("words"));
    app.find.give_keys(false);
    app.tabs[0].disk_change = Some(DiskChange {
        kind: DiskKind::Changed,
        message: "The file changed on disk.".into(),
        reloadable: true,
        signature: None,
    });
    let mut window = open_window(app);
    window.focus(true).screen_reader();
    let layout = window.app().layout.clone();
    let (x, y) = layout.text.middle();
    window.move_to(x, y);
    // The shell's own toolbar answers the pointer over its buttons.
    let notice = layout.notice.as_ref().expect("a notice");
    let mut controls: Vec<(String, Rect)> = vec![
        ("a tab".into(), layout.tabs.slots[1].area),
        (
            "a tab's close button".into(),
            layout.tabs.slots[1].close.unwrap(),
        ),
        ("the new tab button".into(), layout.tabs.new_tab.unwrap()),
        ("the caret readout".into(), layout.caret_readout),
        ("the text".into(), layout.text),
        ("the scrollbar".into(), layout.vertical.unwrap().track),
    ];
    controls.extend(
        notice
            .buttons
            .iter()
            .map(|button| (button.label.to_owned(), button.rect)),
    );
    let band = layout.find.unwrap();
    controls.extend(
        band.bar
            .parts()
            .into_iter()
            .map(|(part, area)| (format!("{part:?} of Find"), band.device(area))),
    );
    let before = described(&mut window);
    assert!(before.0.is_some());
    let mut partial = 0;
    for (what, area) in controls {
        let (times, drawn) = (window.described(), window.painted());
        view::take_layouts();
        window.hover(area);
        if window.painted() > drawn {
            assert!(
                matches!(window.repainted(), Damage::Area(_)),
                "{what} repainted the window whole"
            );
            partial += 1;
        }
        assert_eq!(window.described(), times, "{what} was described");
        assert_eq!(view::take_layouts(), 0, "{what} moved nothing");
        assert!(described(&mut window) == before, "{what} changed a control");
        let shown = window.frame();
        assert!(
            shown == window.repaint(),
            "{what} looks as it does drawn whole"
        );
        window.move_to(x, y);
    }
    assert!(partial > 8, "only {partial} controls changed their look");
}

#[test]
fn typing_and_scrolling_leave_the_controls_revision_alone() {
    let (app, _scratch) = lined_app("revision-typing", &"some ordinary words\n".repeat(120));
    let mut window = open_window(app);
    window.focus(true).screen_reader();
    // The first key makes a clean note one with something to undo, which is a control's news.
    window.type_text("a");
    let before = described(&mut window);
    assert!(before.0.is_some());
    for (what, act) in [
        (
            "typing",
            (&|window: &mut TestWindow<Notepad>| {
                window.type_text("bcd");
            }) as &dyn Fn(&mut TestWindow<Notepad>),
        ),
        ("moving the caret", &|window| {
            window.key(Keysym::Down).key(Keysym::End);
        }),
        ("scrolling", &|window| {
            window.wheel(5, false);
        }),
        ("a new line", &|window| {
            window.key(Keysym::Return);
        }),
    ] {
        act(&mut window);
        let now = described(&mut window);
        assert_eq!(now.0, before.0, "{what}");
        assert_eq!(now.1, before.1, "{what} changed a described control");
    }
}

#[test]
fn every_change_of_the_controls_changes_their_revision() {
    let (app, _scratch) = lined_app("revision-controls", &"some ordinary words\n".repeat(120));
    let mut window = open_window(app);
    window.focus(true).screen_reader();
    let mut last = described(&mut window);
    let mut changed = |window: &mut TestWindow<Notepad>, what: &str| {
        let now = described(window);
        assert_ne!(now.1, last.1, "{what} is there to be described");
        assert!(
            now.0.is_none() || now.0 != last.0,
            "{what} left the revision as it was"
        );
        last = now;
    };
    window.chord(CTRL, Keysym::a);
    changed(&mut window, "something to copy");
    window.key(Keysym::Right);
    changed(&mut window, "nothing selected any more");
    window.chord(CTRL, Keysym::f);
    changed(&mut window, "Find");
    window.type_text("ordinary");
    changed(&mut window, "what Find looks for");
    window.key(Keysym::Escape);
    changed(&mut window, "Find put away");
    window.with(|notepad, _| {
        notepad.app.tabs[0].disk_change = Some(DiskChange {
            kind: DiskKind::Changed,
            message: "The file changed on disk.".into(),
            reloadable: true,
            signature: None,
        });
        notepad.app.redraw = true;
    });
    window.turn();
    changed(&mut window, "a notice");
    window.with(|notepad, _| {
        notepad.app.tabs[0].disk_change.as_mut().unwrap().message = "It is gone.".into();
        notepad.app.redraw = true;
    });
    window.turn();
    changed(&mut window, "what the notice says");
    window.with(|notepad, _| {
        notepad.app.tabs[0].disk_change = None;
        notepad.app.redraw = true;
    });
    window.turn();
    changed(&mut window, "the notice gone");
    window.chord(CTRL, Keysym::t);
    window.with(|notepad, _| drain_store(&mut notepad.app));
    window.turn();
    changed(&mut window, "another tab");
    window.chord(CTRL, Keysym::Tab);
    changed(&mut window, "the tab in front");
    window.with(|notepad, _| notepad.app.report_trouble("Something failed."));
    window.turn();
    changed(&mut window, "the status line");
    window.resize(700, 500);
    changed(&mut window, "the window's size");
    window.chord(CTRL, Keysym::l);
    changed(&mut window, "a panel");
    window.key(Keysym::Escape);
    changed(&mut window, "the panel put away");
    window.focus(false);
    changed(&mut window, "the keyboard gone");
}

#[test]
fn a_finished_save_and_a_finished_open_ring_the_window() {
    let (mut app, scratch) = App::scratch("rings");
    app.saves.manual = false;
    let (rung, heard) = mpsc::channel();
    app.wake.install(move || {
        let _ = rung.send(());
    });
    app.key(&typed("kept"));
    let path = scratch.path("saved.txt");
    app.write_file(0, &path);
    assert!(app.saves.busy());
    assert_ne!(
        app.maintenance_wait(Instant::now()),
        Some(crate::TICK),
        "a save rings, so no beat looks for it"
    );
    heard.recv().expect("the save rang");
    app.tick(Instant::now());
    assert!(!app.saves.busy(), "its answer was there when it rang");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "kept");

    let other = scratch.path("other.txt");
    seeddesk_atomic_file::write(&other, "other").unwrap();
    app.open_path(&other);
    assert!(app.local_open.is_some());
    heard.recv().expect("the read rang");
    app.tick(Instant::now());
    assert!(app.local_open.is_none());
    assert_eq!(app.tabs.last().unwrap().document.text(), "other");
}

/// Work that ends without an answer worth showing still takes its own words away.
#[test]
fn work_that_ends_quietly_still_draws_the_window_without_it() {
    let (mut app, _scratch, _) = opened_app("quiet-end", "file.txt", "some words");
    app.tick(Instant::now());
    app.redraw = false;
    app.tick(Instant::now());
    assert!(!app.redraw, "nothing is under way");

    app.show_differences();
    assert!(app.comparison_pending());
    // The text moved on, so the file that was read for it is compared with nothing.
    app.active_tab_mut().unwrap().document.insert("more ");
    app.redraw = false;
    app.tick(Instant::now());
    assert!(!app.comparison_pending() && app.active_tab().unwrap().comparison.is_none());
    assert!(app.redraw, "the window still said it was reading the file");
}

#[test]
fn saves_a_closed_window_leaves_are_finished_by_the_runs_own_workers() {
    let workers = seeddesk_app_storage::owned_work::RunWorkers::default();
    let (mut app, scratch) = App::scratch("save-cleanup");
    app.saves = crate::saves::Writes::new(Default::default(), Some(&workers));
    app.saves.manual = true;
    app.key(&typed("first"));
    let path = scratch.path("saved.txt");
    app.write_file(0, &path);
    app.key(&typed(" second"));
    app.write_file(0, &path);
    assert_eq!(workers.retained_for_test(), 0);
    drop(app);
    assert_eq!(workers.retained_for_test(), 1, "one worker for the file");
    // What the run waits for once its windows are gone.
    workers.finish();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first second");
}

/// A tab on a file of a server, as far as anything here can tell: a path that is not absolute
/// is always the remote worker's.
fn remote_tab(name: &str, text: &str) -> (App, ScratchStore, PathBuf) {
    let (mut app, scratch, path) = opened_app(name, "remote.txt", text);
    app.disk_watch = None;
    app.redraw = false;
    (app, scratch, path)
}

fn poll_remotely(app: &mut App, path: &Path, now: Instant) {
    app.poll_remote(app.active, path.to_owned(), now);
    assert!(app.remote.wait(Duration::from_secs(30)));
    app.remote_answers(now);
}

#[test]
fn an_unchanged_remote_file_is_not_read_again_and_draws_nothing() {
    let (mut app, _scratch, path) = remote_tab("remote-quiet", "the same");
    let now = Instant::now();
    poll_remotely(&mut app, &path, now);
    assert_eq!(app.remote_reads[&path], now, "read whole the first time");
    assert!(!app.redraw);

    // Its size and times speak for it, until they have done so for long enough.
    let soon = now + Duration::from_secs(5);
    poll_remotely(&mut app, &path, soon);
    assert_eq!(app.remote_reads[&path], now);
    assert!(!app.redraw);
    let later = now + REMOTE_FULL_READ;
    poll_remotely(&mut app, &path, later);
    assert_eq!(app.remote_reads[&path], later);
    assert!(!app.redraw);

    // A change is told of once.
    seeddesk_atomic_file::write(&path, "something else").unwrap();
    poll_remotely(&mut app, &path, later + DISK_POLL);
    assert!(std::mem::take(&mut app.redraw));
    assert!(app.active_tab().unwrap().disk_change.is_some());
    poll_remotely(&mut app, &path, later + 2 * DISK_POLL);
    poll_remotely(&mut app, &path, later + 2 * REMOTE_FULL_READ);
    assert!(!app.redraw, "the same change again is no news");
}

#[test]
fn a_remote_file_that_cannot_be_read_is_asked_for_less_and_less_often() {
    let (mut app, _scratch, path) = remote_tab("remote-backoff", "there");
    std::fs::remove_file(&path).unwrap();
    let mut now = Instant::now();
    let mut waits = Vec::new();
    for _ in 0..7 {
        poll_remotely(&mut app, &path, now);
        let failure = &app.disk_failures[&path];
        assert!(failure.temporary);
        let wait = failure.next_retry - now;
        assert_eq!(
            app.maintenance_wait(now).map(|due| due.min(wait)),
            Some(wait),
            "nothing wakes the window before that"
        );
        waits.push(wait.as_secs());
        now += wait;
    }
    assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30]);
    assert!(std::mem::take(&mut app.redraw), "the first failure is told");
    poll_remotely(&mut app, &path, now);
    assert!(!app.redraw, "and not again by the next");

    // While the server is being asked, the deadline that has passed wakes nothing.
    app.poll_remote(app.active, path.clone(), now);
    let past = now + Duration::from_secs(60);
    assert_ne!(app.maintenance_wait(past), Some(Duration::ZERO));
    assert!(app.remote.wait(Duration::from_secs(30)));
    app.remote_answers(past);

    seeddesk_atomic_file::write(&path, "there").unwrap();
    app.redraw = false;
    poll_remotely(&mut app, &path, past);
    assert!(app.disk_failures.is_empty());
    assert!(app.active_tab().unwrap().disk_change.is_none());
    assert!(app.redraw, "the notice went away");
}

#[test]
fn a_link_to_a_file_here_is_followed_instead_of_asked_for_every_second() {
    let (mut app, scratch) = App::scratch("followed-link");
    app.manual_probes = false;
    let (first, second) = (scratch.path("first.txt"), scratch.path("second.txt"));
    seeddesk_atomic_file::write(&first, "first").unwrap();
    seeddesk_atomic_file::write(&second, "second").unwrap();
    let link = scratch.path("link.txt");
    std::os::unix::fs::symlink(&first, &link).unwrap();
    app.open_path(&link);
    while app.tabs.len() == 1 {
        assert!(app.remote.wait(Duration::from_secs(30)));
        app.remote_answers(Instant::now());
    }
    let (rung, heard) = mpsc::channel();
    app.wake.install(move || {
        let _ = rung.send(());
    });
    let mut now = Instant::now();
    let target = |app: &App| {
        let followed = &app.disk_watch.as_ref().unwrap().followed[&link];
        followed.link.as_ref().map(|link| link.target.clone())
    };
    // The worker finds where the link leads; the window only hears of it.
    app.tick(now);
    now += DISK_POLL;
    app.tick(now);
    while target(&app).is_none() {
        heard.recv().expect("the look rang");
        app.tick(now);
    }
    let canonical = |path: &Path| std::fs::canonicalize(path).unwrap();
    assert_eq!(target(&app), Some(canonical(&first)));
    let settle = |app: &mut App, now: Instant| {
        while !app.disk_watch.as_ref().unwrap().follows(&link) {
            let watcher = app.disk_watcher().unwrap();
            wait_for_the_watcher(&watcher);
            app.tick(now);
        }
        while !app.disk_probes.is_empty() {
            heard.recv().expect("the look rang");
            app.tick(now);
        }
    };
    settle(&mut app, now);
    assert!(!app.remote.reading(&app.tabs[1].record.id));
    assert!(
        app.recent.wait().is_none(),
        "scratch windows must not start shared session recent-files workers"
    );
    assert!(
        app.maintenance_wait(now).unwrap() > DISK_POLL,
        "followed, so not looked at every second"
    );

    // A write to the file itself is heard of.
    seeddesk_atomic_file::write(&first, "first, changed").unwrap();
    while app.tabs[1].disk_change.is_none() {
        let watcher = app.disk_watcher().unwrap();
        wait_for_the_watcher(&watcher);
        app.tick(now);
        while !app.disk_probes.is_empty() {
            heard.recv().expect("the look rang");
            app.tick(now);
        }
    }

    // A link turned to another file is found out by looking at it now and then.
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&second, &link).unwrap();
    now += LINK_POLL;
    app.tick(now);
    while target(&app) != Some(canonical(&second)) {
        heard.recv().expect("the look rang");
        app.tick(now);
    }
    settle(&mut app, now);
}

/// Wait for the watcher to have something to say, as the window's loop does.
fn wait_for_the_watcher(watcher: &AsyncWatcher) {
    use seeddesk_app_window::shell::calloop::{generic::Generic, EventLoop, Interest, Mode};
    let mut waiting = EventLoop::<bool>::try_new().unwrap();
    waiting
        .handle()
        .insert_source(
            Generic::new(watcher.clone(), Interest::READ, Mode::Level),
            |_, _, ready| {
                *ready = true;
                Ok(seeddesk_app_window::shell::calloop::PostAction::Continue)
            },
        )
        .unwrap();
    let mut ready = false;
    while !ready {
        waiting.dispatch(None, &mut ready).unwrap();
    }
}

#[test]
fn only_a_link_to_this_machines_own_storage_is_followed_here() {
    let scratch = ScratchStore::new("link-targets");
    let (real, link) = (scratch.path("real.txt"), scratch.path("link.txt"));
    seeddesk_atomic_file::write(&real, "text").unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(
        crate::disk::local_target(&link),
        Some(std::fs::canonicalize(&real).unwrap())
    );
    // Through a folder that is a link, too.
    let folder = scratch.path("folder");
    std::os::unix::fs::symlink(&scratch.root, &folder).unwrap();
    assert!(crate::disk::local_target(&folder.join("real.txt")).is_some());
    // Nowhere, something that is no file, another kind of filesystem, and a server's own path.
    let dangling = scratch.path("dangling");
    std::os::unix::fs::symlink(scratch.path("missing"), &dangling).unwrap();
    assert_eq!(crate::disk::local_target(&dangling), None);
    assert_eq!(crate::disk::local_target(&folder), None);
    let elsewhere = scratch.path("elsewhere");
    std::os::unix::fs::symlink("/proc/version", &elsewhere).unwrap();
    assert_eq!(crate::disk::local_target(&elsewhere), None);
    assert_eq!(crate::disk::local_target(Path::new("relative.txt")), None);
}

/// The times everything in the store was written, by path.
fn written(root: &Path) -> std::collections::BTreeMap<PathBuf, (std::time::SystemTime, u64)> {
    let mut found = std::collections::BTreeMap::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            let metadata = entry.metadata().unwrap();
            if metadata.is_dir() {
                folders.push(entry.path());
            } else if entry
                .path()
                .extension()
                .is_some_and(|kind| kind == "txt" || kind == "json")
            {
                let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
                found.insert(entry.path(), (metadata.modified().unwrap(), inode));
            }
        }
    }
    found
}

#[test]
fn opening_notepad_on_unchanged_files_writes_nothing() {
    let (mut app, scratch, path) =
        opened_app("quiet-start", "file.txt", "line one\r\nline two\r\n");
    let files = ScratchStore::new("quiet-start-files");
    let other = files.path("other.txt");
    seeddesk_atomic_file::write(&other, "other").unwrap();
    app.open_path(&other);
    app.finish_open_for_test();
    app.finish();
    drop(app);
    // A first start may still settle what the last window left.
    let mut app = open_app(&scratch.root);
    app.finish();
    drop(app);

    let before = written(&scratch.root);
    assert!(before.len() > 2);
    let mut app = open_app(&scratch.root);
    assert_eq!(app.tabs.len(), 3);
    drain_store(&mut app);
    let after = written(&scratch.root);
    for (path, stamp) in &before {
        // The claim and the list of who holds what say that a window is open.
        if path
            .parent()
            .is_some_and(|folder| folder.ends_with("content"))
        {
            assert_eq!(after.get(path), Some(stamp), "{}", path.display());
        }
    }
    assert_eq!(app.store.submitted(), 0, "no record was written again");
    drop(app);

    // A file only touched has its record brought up to date, and its text left alone.
    let text = std::fs::read(&path).unwrap();
    seeddesk_atomic_file::write(&path, text).unwrap();
    let app = open_app(&scratch.root);
    assert_eq!(app.store.submitted(), 1);
}

#[test]
fn a_file_changed_while_notepad_was_closed_is_stored_with_its_record() {
    let (mut app, scratch, path) = opened_app("changed-closed", "file.txt", "the old text");
    let id = app.tabs[1].record.id.clone();
    app.finish();
    drop(app);
    seeddesk_atomic_file::write(&path, "the new text").unwrap();

    let mut app = open_app(&scratch.root);
    drain_store(&mut app);
    let index = app.tab_index(&id).expect("the file's tab");
    let tab = &app.tabs[index];
    assert_eq!(tab.document.text(), "the new text");
    assert!(tab.protecting.is_none() && !tab.document.is_modified());
    let signature = tab.record.disk;
    let stored = std::fs::read_to_string(scratch.content_path(&id)).unwrap();
    assert!(stored.contains("the new text"), "{stored}");
    app.finish();
    drop(app);

    // So once the file itself is gone, what comes back is what the record speaks of.
    std::fs::remove_file(&path).unwrap();
    let app = open_app(&scratch.root);
    let tab = &app.tabs[app.tab_index(&id).unwrap()];
    assert_eq!(tab.document.text(), "the new text");
    assert_eq!(tab.record.disk, signature);
}

//! Reviewing a comparison: stepping through its changes, searching either side of it, and what its
//! controls answer and say.
use super::*;
use crate::app::snapshot::{Item, Request};
use crate::test_support::{
    comparing_app, count_pixels, measure, named, open_window, open_window_sized, paint_measured,
    shortcut, type_text, typed, with_language,
};
use crate::{font::Fonts, Notepad};
use seeddesk_app_services::regional::Language;
use seeddesk_app_window::shell::test::{TestWindow, SHIFT};
use seeddesk_app_window::shell::Keysym;

/// Sixty numbered lines, changed as `change` says.
fn lines(change: impl Fn(usize) -> Vec<String>) -> String {
    (0..60).flat_map(change).collect::<Vec<_>>().join("\n")
}

/// Line 10 replaced (row 10), lines 20 to 22 gone (rows 20 to 22), and one line put in after line
/// 40 (row 41).
fn replaced_gone_and_added() -> (String, String) {
    let left = lines(|n| vec![format!("line {n}")]);
    let right = lines(|n| match n {
        10 => vec!["line ten".to_owned()],
        20..=22 => Vec::new(),
        40 => vec!["line 40".to_owned(), "came in".to_owned()],
        _ => vec![format!("line {n}")],
    });
    (left, right)
}

fn captured(diff: &str) -> App {
    let mut app = App::start(Store::unkept()).unwrap();
    app.open_item(Item::Comparison(Request {
        path: "example.txt".into(),
        against: "Against main".into(),
        diff: diff.into(),
    }))
    .unwrap();
    app
}

fn left(app: &App) -> &Document {
    &app.active_tab().unwrap().comparison.as_ref().unwrap().left
}

/// The line the caret of the side with the keyboard is on.
fn caret_line(app: &App) -> &str {
    let document = app.active_tab().unwrap().searched();
    document.line(document.position_of(document.caret()).line)
}

/// Press `F7`, with Shift to go back, and say where that led: the status line's words, the row at
/// the top of the window, and the caret's line.
fn step(window: &mut TestWindow<Notepad>, later: bool) -> (String, usize, String) {
    if later {
        window.key(Keysym::F7);
    } else {
        window.chord(SHIFT, Keysym::F7);
    }
    let app = &window.app().app;
    (
        app.status_words().text,
        app.scroll_row.offset(),
        caret_line(app).to_owned(),
    )
}

fn at(words: &str, top: usize, line: &str) -> (String, usize, String) {
    (words.to_owned(), top, line.to_owned())
}

#[test]
fn f7_steps_through_the_changes_of_an_editable_comparison_both_ways() {
    let (before, after) = replaced_gone_and_added();
    let (app, _scratch, _) = comparing_app("change-steps", "c.txt", &before, &after);
    let mut window = open_window(app);
    window.focus(true);
    assert_eq!(caret_line(&window.app().app), "line ten", "opened there");

    // The lines that are gone have none on the right, so the caret stands on the one above them,
    // and the next step still leaves from them.
    let first = at("Change 1 of 3", 7, "line ten");
    let second = at("Change 2 of 3", 17, "line 19");
    let third = at("Change 3 of 3", 38, "came in");
    for expected in [&second, &third, &first, &second] {
        assert_eq!(&step(&mut window, true), expected);
    }
    for expected in [&first, &third, &second, &first] {
        assert_eq!(&step(&mut window, false), expected);
    }

    // From between two changes the step goes to the nearest one on either side.
    let tab = window.app_mut().app.active_tab_mut().unwrap();
    let start = tab.document.line_start(30);
    tab.document.place_caret(start, false);
    assert_eq!(step(&mut window, false), second);
    let tab = window.app_mut().app.active_tab_mut().unwrap();
    tab.document.place_caret(start, false);
    assert_eq!(step(&mut window, true), third);

    // An edit changes what there is to step through.
    let tab = window.app_mut().app.active_tab_mut().unwrap();
    let added = tab.document.text().find("came in\n").unwrap();
    tab.document.select_range(added..added + "came in\n".len());
    window.key(Keysym::Delete);
    assert_eq!(
        step(&mut window, true),
        at("Change 1 of 2", 7, "line ten"),
        "no change follows, so it comes round"
    );
}

#[test]
fn f7_in_the_reference_steps_its_own_caret() {
    let (before, after) = replaced_gone_and_added();
    let (app, _scratch, _) = comparing_app("change-steps-left", "c.txt", &before, &after);
    let mut window = open_window(app);
    window.focus(true).key(Keysym::F6);
    let draft = window.app().app.active_tab().unwrap().document.caret();
    for expected in [
        at("Change 1 of 3", 7, "line 10"),
        at("Change 2 of 3", 17, "line 20"),
        // The line that came in has none on the left; the one below it is as near as any.
        at("Change 3 of 3", 38, "line 41"),
        at("Change 1 of 3", 7, "line 10"),
    ] {
        assert_eq!(step(&mut window, true), expected);
    }
    for expected in [
        at("Change 3 of 3", 38, "line 41"),
        at("Change 2 of 3", 17, "line 20"),
    ] {
        assert_eq!(step(&mut window, false), expected);
    }
    let app = &window.app().app;
    assert!(app.reference_has_focus());
    assert_eq!(app.active_tab().unwrap().document.caret(), draft);
}

#[test]
fn a_captured_comparison_is_stepped_through_in_a_read_only_window() {
    let mut window = open_window(captured(
        "@@ -1,4 +1,4 @@\n a\n-old\n+new\n b\n c\n@@ -20,2 +20,3 @@\n d\n+came\n e\n",
    ));
    window.focus(true);
    let app = &window.app().app;
    assert!(app.viewer());
    assert!(app.command_enabled(Command::NextDifference));
    assert!(app.command_enabled(Command::PreviousDifference));
    let text = app.active_tab().unwrap().document.text().to_owned();
    assert_eq!(step(&mut window, true), at("Change 1 of 2", 0, "new"));
    assert_eq!(step(&mut window, true), at("Change 2 of 2", 4, "came"));
    assert_eq!(step(&mut window, true), at("Change 1 of 2", 0, "new"));
    assert_eq!(step(&mut window, false), at("Change 2 of 2", 4, "came"));
    let app = &window.app().app;
    assert_eq!(app.active_tab().unwrap().document.text(), text);

    let unchanged = captured("diff --git a/x b/x\nold mode 100644\nnew mode 100755\n");
    assert!(!unchanged.command_enabled(Command::NextDifference));
    let (plain, _scratch) = App::scratch("change-steps-plain");
    assert!(!plain.command_enabled(Command::PreviousDifference));
}

#[test]
fn a_tall_deletion_stays_on_the_window_while_the_caret_waits_below_it() {
    let gone: String = (0..200).map(|n| format!("gone {n}\n")).collect();
    let (app, _scratch, _) = comparing_app(
        "change-tall",
        "c.txt",
        &format!("{gone}kept\nlast"),
        "kept\nlast",
    );
    let mut window = open_window(app);
    window.focus(true);
    assert_eq!(step(&mut window, true), at("Change 1 of 1", 0, "kept"));
    assert_eq!(step(&mut window, false), at("Change 1 of 1", 0, "kept"));
    window.key(Keysym::Right);
    assert!(
        window.app().app.scroll_row.offset() > 150,
        "moving the caret shows it again"
    );
}

#[test]
fn the_steps_are_announced_in_german() {
    with_language(Language::German, || {
        let mut app = captured("@@ -1 +1 @@\n-old\n+new\n");
        app.run_command(Command::NextDifference);
        assert_eq!(app.status_words().text, "Änderung 1 von 1");
    });
}

#[test]
fn f7_belongs_to_one_pair_of_commands_in_either_kind_of_comparison() {
    let texts = captured("@@ -1 +1 @@\n-old\n+new\n");
    let mut pictures = App::start(Store::unkept()).unwrap();
    pictures
        .open_pictures(
            "picture".into(),
            String::new(),
            crate::image_diff::Source::Local(Default::default()),
        )
        .unwrap();
    for (app, next, previous) in [
        (&texts, Command::NextDifference, Command::PreviousDifference),
        (&pictures, Command::NextRegion, Command::PreviousRegion),
    ] {
        let table = app.command_table();
        for (shift, expected) in [(false, next), (true, previous)] {
            let press = KeyPress {
                modifiers: TextFieldModifiers {
                    shift,
                    ..Default::default()
                },
                ..Default::default()
            };
            let answering: Vec<_> = table
                .commands
                .iter()
                .filter(|entry| {
                    entry
                        .shortcuts
                        .iter()
                        .any(|shortcut| shortcut.matches(&press, Keysym::F7.raw()))
                })
                .map(|entry| entry.action)
                .collect();
            assert_eq!(answering, [expected]);
        }
    }
}

/// Both sides hold "kept needle"; only the left side still has the two "needle" lines further
/// down, the second of them far across a long line.
fn needles(name: &str) -> (App, ScratchStore) {
    let before = lines(|n| match n {
        2 => vec!["kept needle".to_owned()],
        5 => vec!["gone needle".to_owned()],
        50 => vec![format!("{} far needle", "x".repeat(300))],
        _ => vec![format!("line {n}")],
    });
    let after = lines(|n| match n {
        2 => vec!["kept needle".to_owned()],
        5 | 50 => Vec::new(),
        _ => vec![format!("line {n}")],
    });
    let (app, scratch, _) = comparing_app(name, "c.txt", &before, &after);
    (app, scratch)
}

#[test]
fn find_in_the_reference_is_seeded_there_and_reaches_deleted_lines() {
    let (app, _scratch) = needles("find-left");
    let mut window = open_window(app);
    window.focus(true);
    let notepad = window.app_mut();
    let at = left(&notepad.app).text().find("needle").unwrap();
    assert!(notepad.app.select_reference(at..at + "needle".len()));
    let draft = notepad.app.active_tab().unwrap().document.cursors();
    window.chord(seeddesk_app_window::shell::test::CTRL, Keysym::f);
    let app = &window.app().app;
    assert_eq!(
        app.find.query(),
        "needle",
        "what the left side has selected"
    );
    assert!(app.find_in_reference && app.reference_has_focus());
    assert_eq!(app.find.matches().len(), 3);
    assert_eq!(app.find.current_index(), Some(0));

    window.key(Keysym::Return);
    assert_eq!(caret_line(&window.app().app), "gone needle");
    window.key(Keysym::Return);
    let notepad = window.app();
    let app = &notepad.app;
    assert!(caret_line(app).ends_with("far needle"));
    assert_eq!(app.reference_selected_text(), Some("needle"));
    // The deleted line is on the window, and so is the whole match across it.
    let layout = &notepad.layout;
    let (row, _) = app.reference_caret_row().unwrap();
    let top = app.scroll_row.offset();
    assert!((top..top + layout.visible_rows()).contains(&row));
    assert!(app.scroll_column.offset() > 0);
    let shaped = view::reference_row(app, layout, row).unwrap();
    let area = layout.comparison.unwrap().left_text;
    let found = left(app).selection().unwrap();
    for offset in [found.start, found.end] {
        let x = shaped.caret_x(offset, seeddesk_ui::text_layout::Affinity::Leading);
        assert!((area.x..=area.right()).contains(&x), "{offset} is at {x}");
    }

    // Coming round to the first match brings its start back, not only the caret after it.
    window.key(Keysym::Return);
    assert_eq!(caret_line(&window.app().app), "kept needle");
    assert_eq!(window.app().app.scroll_column.offset(), "kept ".len());
    window.chord(SHIFT, Keysym::Return);
    assert!(caret_line(&window.app().app).ends_with("far needle"));
    assert_eq!(
        window.app().app.active_tab().unwrap().document.cursors(),
        draft,
        "the right side's caret stayed"
    );
}

#[test]
fn matches_are_marked_on_the_side_that_is_searched_and_follow_the_keyboard() {
    let (mut app, _scratch) = needles("find-sides");
    app.focused = true;
    let (layout, mut fonts) = measure(&mut app, 960, 680, 1);
    app.set_viewport(layout.visible_rows(), layout.visible_columns());
    app.run_command(Command::FocusReference);
    app.key(&shortcut('f'));
    type_text(&mut app, "needle");
    let marked = |app: &mut App, fonts: &mut Fonts| {
        app.scroll_row = ScrollView::new();
        app.scroll_column = ScrollView::new();
        let layout = view::layout(app, fonts);
        let mut bytes = paint_measured(app, &layout, fonts);
        let canvas =
            seeddesk_app_drawing::canvas::Canvas::new(&mut bytes, app.width, app.height, 1);
        [layout.comparison.unwrap().left_text, layout.text]
            .map(|area| count_pixels(&canvas, area, |pixel| pixel == find_bar::role_match()) > 0)
    };
    assert_eq!(app.find.matches().len(), 3);
    assert_eq!(marked(&mut app, &mut fonts), [true, false]);

    // Back to the right side: its own matches, without moving its caret or the query.
    let caret = app.active_tab().unwrap().document.cursors();
    app.run_command(Command::FocusDraft);
    assert!(!app.find_in_reference);
    assert_eq!(app.find.matches().len(), 1);
    assert_eq!(app.find.query(), "needle");
    assert_eq!(app.active_tab().unwrap().document.cursors(), caret);
    assert_eq!(marked(&mut app, &mut fonts), [false, true]);
    app.find_step(Toward::Later);
    assert_eq!(caret_line(&app), "kept needle");
    assert_eq!(
        app.active_tab().unwrap().document.selected_text(),
        Some("needle")
    );

    // A click does the same as the keys.
    let layout = view::layout(&mut app, &mut fonts);
    let panes = layout.comparison.unwrap();
    for (area, reference, count) in [(panes.left_text, true, 3), (layout.text, false, 1)] {
        let (x, y) = (f64::from(area.x + 2), f64::from(area.y + 2));
        crate::test_support::click_at(&mut app, &layout, x, y, 1000 * count as u32);
        assert_eq!(app.reference_has_focus(), reference);
        assert_eq!(app.find_in_reference, reference);
        assert_eq!(app.find.matches().len(), count);
    }

    // Typing more narrows the search on the side it is of, and Escape puts it away first.
    app.run_command(Command::FocusReference);
    app.run_command(Command::Find);
    for text in ["gone", "xxxx", "line 41"] {
        app.key(&shortcut('a'));
        type_text(&mut app, text);
        assert_eq!(app.reference_selected_text(), Some(text));
    }
    app.key(&typed("z"));
    assert!(app.find.nothing_found());
    app.key(&named(Key::Escape));
    assert!(!app.find.is_open() && app.reference_has_focus());
}

#[test]
fn a_comparison_put_away_hands_the_search_back_to_the_text() {
    let (mut app, _scratch) = needles("find-accept");
    app.run_command(Command::FocusReference);
    app.run_command(Command::Find);
    type_text(&mut app, "needle");
    assert_eq!(app.find.matches().len(), 3);
    app.accept_disk();
    crate::test_support::drain_store(&mut app);
    assert!(app.active_tab().unwrap().comparison.is_none());
    assert!(!app.find_in_reference);
    assert_eq!(app.find.matches().len(), 1);
}

/// A comparison whose file changed again, in a window too small for the answers to all show.
fn crowded_notice(name: &str, scale: i32) -> (App, ScratchStore, Layout, Fonts) {
    let (mut app, scratch, _) = comparing_app(name, "c.txt", "old", "new");
    app.active_tab_mut().unwrap().disk_change = Some(DiskChange {
        kind: DiskKind::Changed,
        message: "Changed again".into(),
        reloadable: true,
        signature: None,
    });
    let (layout, fonts) = measure(&mut app, 300 * scale, 220 * scale, scale);
    (app, scratch, layout, fonts)
}

#[test]
fn the_notice_s_scrollbar_is_found_described_and_dragged() {
    for scale in [1, 2] {
        let (mut app, _scratch, mut layout, mut fonts) =
            crowded_notice(&format!("notice-bar-{scale}"), scale);
        // The answers arrived with the notice; what they protect is its own test.
        app.moved_controls.reset();
        layout.inactive.clear();
        let band = layout.notice.clone().unwrap();
        let bar = band.scrollbar.expect("the answers do not all fit");
        let (x, top) = (f64::from(bar.track.centre_x()), f64::from(bar.track.y + 1));
        let bottom = f64::from(bar.track.bottom() - 1);
        assert_eq!(
            view::control_at(&layout, x, top),
            Some(Control::NoticeScrollbar)
        );
        let described = crate::inspect::payload(&app, &layout, x, top).unwrap();
        let node = described.nodes.last().unwrap();
        assert_eq!(
            (node.role, node.label.as_ref(), node.interactive),
            ("scrollbar", "Scroll the notice", true)
        );
        let inventory = crate::inspect::inventory(&app, &layout, 128);
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.role == "scrollbar" && node.label == "Scroll the notice"));

        app.pointer_moved(&layout, x, bottom);
        app.pointer_pressed(&layout, 0, false);
        assert_eq!(app.notice_scroll.offset(), band.extent.furthest());
        app.pointer_moved(&layout, x, f64::from(bar.track.y - 50));
        assert_eq!(app.notice_scroll.offset(), 0, "the thumb is held");
        app.pointer_released(&layout);
        app.pointer_moved(&layout, x, bottom);
        assert_eq!(app.notice_scroll.offset(), 0, "and let go of");

        // Behind a panel it is not there to press.
        app.run_command(Command::GoToLine);
        assert!(app.modal.is_some());
        let layout = view::layout(&mut app, &mut fonts);
        assert_ne!(
            view::control_at(&layout, x, bottom),
            Some(Control::NoticeScrollbar)
        );
        app.pointer_pressed(&layout, 5000, false);
        assert_eq!(app.notice_scroll.offset(), 0);
    }
}

/// Put `control` under protection until `expire` is told the time has passed, whatever the real
/// clock says meanwhile.
fn protect(app: &mut App, control: Control, area: Rect) -> Instant {
    let now = seeddesk_ui::clock::behaviour() + Duration::from_secs(3600);
    app.moved_controls.reset();
    app.moved_controls.observe(None, [], now);
    app.moved_controls
        .observe(Some(("moved".into(), Vec::new())), [(control, area)], now);
    now
}

#[test]
fn a_notice_scrollbar_that_just_arrived_takes_no_press() {
    let (mut app, _scratch, mut layout, _fonts) = crowded_notice("notice-bar-arrived", 1);
    let bar = layout.notice.as_ref().unwrap().scrollbar.unwrap();
    let now = protect(&mut app, Control::NoticeScrollbar, bar.track);
    layout.inactive = vec![bar.track];
    let (x, y) = (
        f64::from(bar.track.centre_x()),
        f64::from(bar.track.bottom() - 1),
    );
    assert_eq!(view::control_at(&layout, x, y), None);
    let described = crate::inspect::payload(&app, &layout, x, y).unwrap();
    assert_eq!(described.nodes.last().unwrap().role, "scrollbar");
    assert!(!described.nodes.last().unwrap().interactive);
    app.pointer_moved(&layout, x, y);
    app.pointer_pressed(&layout, 0, false);
    assert_eq!(app.notice_scroll.offset(), 0);

    assert!(app
        .moved_controls
        .expire(now + seeddesk_ui::appearance::TARGET_SETTLE));
    layout.inactive.clear();
    app.pointer_pressed(&layout, 1000, false);
    assert!(app.notice_scroll.offset() > 0);
}

#[test]
fn a_divider_that_just_moved_absorbs_a_press_anywhere_on_its_grip() {
    use seeddesk_app_window::shell::{PointerEventKind, BTN_LEFT};
    let press = |time| PointerEventKind::Press {
        time,
        button: BTN_LEFT,
        serial: 1,
    };
    let release = PointerEventKind::Release {
        time: 0,
        button: BTN_LEFT,
        serial: 2,
    };
    for scale in [1, 2] {
        let (mut app, _scratch, _) =
            comparing_app(&format!("divider-settles-{scale}"), "c.txt", "old", "new");
        let (layout, _fonts) = measure(&mut app, 960 * scale, 680 * scale, scale);
        let split = layout.comparison.unwrap().split;
        let logical = |x: i32| {
            let scale = f64::from(scale);
            (
                (f64::from(x) + 0.5) / scale,
                f64::from(split.grip.centre_y()) / scale,
            )
        };
        let edges = [split.grip.x, split.grip.right() - 1];
        assert!(edges.iter().all(|x| !split
            .divider
            .holds(f64::from(*x), f64::from(split.grip.centre_y()))));
        let now = protect(&mut app, Control::ComparisonDivider, split.divider);
        let inside = [edges[0], split.divider.centre_x(), edges[1]];
        for x in inside {
            assert!(app.divider_pointer(&layout, logical(x), &press(0)).taken);
            assert!(
                !app.divider_pointer(&layout, logical(x), &release).taken,
                "a drag that began elsewhere still ends"
            );
            assert!(app.compare_split.cursor().is_none());
        }
        for x in [split.grip.x - 1, split.grip.right() + 1] {
            assert!(!app.divider_pointer(&layout, logical(x), &press(0)).taken);
        }
        assert_eq!(app.compare_split.chosen(), None, "nothing moved it");

        assert!(app
            .moved_controls
            .expire(now + seeddesk_ui::appearance::TARGET_SETTLE));
        // Far enough apart that no two of them are a double click.
        for (time, x) in (1..).map(|n| n * 10_000).zip(inside) {
            assert!(app.divider_pointer(&layout, logical(x), &press(time)).taken);
            assert!(app.divider_pointer(&layout, logical(x), &release).taken);
        }
    }
}

#[test]
fn a_captured_comparison_is_described_as_it_is_drawn() {
    for (captured_tab, expected) in [
        (
            true,
            [
                "Before — read only",
                "After — read only",
                "Comparing the versions before and after the change",
                "Line numbers before the change",
                "Before — read only",
                "After — read only",
                "Divider between the version before and the version after",
            ],
        ),
        (
            false,
            [
                "Your version — read only",
                "On disk now — edit and save it here",
                "Comparing your version with the file on disk",
                "Line numbers of your version",
                "Your version — read only",
                "Text editing area",
                "Divider between your version and the file on disk",
            ],
        ),
    ] {
        let (mut app, _scratch) = if captured_tab {
            (captured("@@ -1 +1 @@\n-old\n+new\n"), None)
        } else {
            let (app, scratch, _) = comparing_app("described", "c.txt", "old", "new");
            (app, Some(scratch))
        };
        let (layout, _fonts) = measure(&mut app, 960, 680, 1);
        let panes = layout.comparison.unwrap();
        let between = (
            f64::from(panes.header.x + 2),
            f64::from(panes.header.centre_y()),
        );
        let points = [
            panes.left_label.middle(),
            panes.right_label.middle(),
            between,
            panes.left_gutter.middle(),
            panes.left_text.middle(),
            layout.text.middle(),
            panes.split.grip.middle(),
        ];
        for ((x, y), expected) in points.into_iter().zip(expected) {
            let described = crate::inspect::payload(&app, &layout, x, y).unwrap();
            assert!(
                described.nodes.iter().any(|node| node.label == expected),
                "{expected}: {:?}",
                described
                    .nodes
                    .iter()
                    .map(|node| &node.label)
                    .collect::<Vec<_>>()
            );
        }
        let inventory = crate::inspect::inventory(&app, &layout, 256);
        // The inventory names each part once; what stands between the two names is no part.
        for expected in [0, 1, 3, 4, 5, 6].map(|part| expected[part]) {
            assert!(
                inventory.nodes.iter().any(|node| node.label == expected),
                "{expected}"
            );
        }
        assert_eq!(
            inventory
                .nodes
                .iter()
                .any(|node| node.label.contains("Your version") || node.label.contains("on disk")),
            !captured_tab
        );
    }
}

#[test]
fn steps_stand_just_below_the_top_of_a_small_window_too() {
    let (before, after) = replaced_gone_and_added();
    let (app, _scratch, _) = comparing_app("change-narrow", "c.txt", &before, &after);
    let mut window = open_window_sized(app, 420, 300);
    window.focus(true);
    assert_eq!(step(&mut window, true), at("Change 2 of 3", 17, "line 19"));
    assert_eq!(step(&mut window, true), at("Change 3 of 3", 38, "came in"));
}

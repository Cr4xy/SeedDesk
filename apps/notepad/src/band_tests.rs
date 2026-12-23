//! The caret readout, the notice above the text and the spelling panel at every size and in
//! longer languages than English.
use super::*;
use crate::test_support::{open_window_sized, opened_app, with_language, AppearanceGuard};
use crate::Notepad;
use seeddesk_app_services::regional::Language;
use seeddesk_app_widgets::theme;
use seeddesk_app_window::shell::test::{TestWindow, CTRL, SHIFT};
use seeddesk_app_window::shell::{Application, Keysym};
use seeddesk_ui::appearance::{self, TextSize};

fn sized(app: App, width: i32, height: i32, size: TextSize) -> TestWindow<Notepad> {
    let mut window = open_window_sized(app, width, height);
    let mut look = appearance::current();
    look.preferences.text_size = size;
    window.change_appearance(look).focus(true);
    window
}

/// The readout's own words stand in its button without being shortened, unless it already has the
/// most a narrow toolbar spares; what was shortened is still copied whole.
#[track_caller]
fn readout_fits(window: &TestWindow<Notepad>, scale: i32) {
    let layout = &window.app().layout;
    let words = window.app().app.caret_readout();
    let needed = window.app().fonts.text.measure(&words, theme::text_size());
    let area = view::logical(layout.caret_readout, scale);
    assert!(
        needed + 8 <= area.width || area.width == layout.toolbar.width / scale * 3 / 5,
        "“{words}” needs {needed} and has {}",
        area.width
    );
    assert!(layout.caret_readout.right() <= layout.toolbar.right());
    let commands = view::command_toolbar_area(layout.toolbar, layout.caret_readout, scale);
    let notepad = window.app();
    let bar = notepad
        .app
        .command_table()
        .toolbar(commands, &notepad.fonts.toolbar);
    assert!(
        bar.more.is_some() || bar.overflow.is_empty(),
        "every command is in reach"
    );
    for tool in &layout.tools {
        assert!(
            tool.rect.right() <= layout.caret_readout.x,
            "{}",
            tool.label
        );
    }
}

#[test]
fn the_caret_readout_is_as_wide_as_what_it_says() {
    let _appearance = AppearanceGuard::new();
    for language in [
        Language::English,
        Language::German,
        Language::French,
        Language::Russian,
    ] {
        with_language(language, || {
            for (width, scale) in [(420, 1), (960, 1), (420, 2)] {
                let text = format!("{}last line", "x\r\n".repeat(12_344));
                let (app, _scratch, _) = opened_app("readout-width", "long.txt", text);
                let mut window = sized(app, width, 400, TextSize::LARGEST);
                window.set_scale(scale).chord(CTRL, Keysym::End);
                assert!(window.app().app.caret_readout().contains("12345"));
                readout_fits(&window, scale);
                let wide = width > 420 || language == Language::English;
                let area = window.app().layout.caret_readout;
                assert!(!wide || area.width < width * scale * 3 / 5);

                // The button answers over exactly what is drawn.
                let area = window.app().layout.caret_readout;
                let edge = view::logical(area, scale);
                for (x, inside) in [(edge.x, true), (edge.x - 1, false)] {
                    let (x, y) = (f64::from(x) + 0.5, f64::from(edge.centre_y()));
                    let said = window.inspect(x, y).unwrap().to_string();
                    assert_eq!(said.contains("12345"), inside, "{said}");
                }
            }
        });
    }
}

#[test]
fn the_readout_counts_what_is_selected_and_several_carets() {
    let (app, _scratch, _) = opened_app("readout-count", "a.txt", "größe\nzwei\ndrei");
    let mut window = sized(app, 960, 400, TextSize::STANDARD);
    let said = |window: &TestWindow<Notepad>| window.app().app.caret_readout();
    let usual = window.app().layout.caret_readout;
    assert_eq!(said(&window), "Ln 1, Col 1 · LF");
    window.chord(SHIFT, Keysym::End);
    assert_eq!(said(&window), "Ln 1, Col 6 · 5 selected · LF");
    readout_fits(&window, 1);
    let (x, y) = window.app().layout.caret_readout.middle();
    let node = window.inspect(x, y).unwrap().to_string();
    assert!(node.contains("5 selected"));
    window.key(Keysym::Home);
    assert_eq!(said(&window), "Ln 1, Col 1 · LF");
    assert_eq!(window.app().layout.caret_readout, usual);
    window.chord(CTRL, Keysym::a);
    assert_eq!(said(&window), "Ln 3, Col 5 · 15 selected · LF");

    window.chord(CTRL, Keysym::Home);
    for _ in 0..2 {
        let add = Command::AddCaretBelow as u32;
        assert!(crate::test_support::run_window_command(&mut window, add));
    }
    window.turn();
    assert_eq!(
        window
            .app()
            .app
            .active_tab()
            .unwrap()
            .document
            .cursor_count(),
        3
    );
    assert!(said(&window).contains("· 3 carets ·"), "{}", said(&window));
    with_language(Language::German, || {
        assert!(said(&window).contains("· 3 Einfügemarken ·"));
    });
}

#[test]
fn a_selection_is_counted_the_same_however_it_came_about() {
    let first = Document::new("größe\n世界 and more\n", LineEnding::Lf);
    let other = Document::new("ß", LineEnding::Lf);
    let counted = SelectedCount::default();
    let places: Vec<usize> = first.text().char_indices().map(|(at, _)| at).collect();
    for start in &places {
        for end in places.iter().rev().filter(|end| *end >= start) {
            let direct = first.text()[*start..*end].chars().count();
            assert_eq!(counted.count(&first, *start..*end), direct);
        }
        assert_eq!(counted.count(&other, 0..2), 1, "another text starts over");
    }
}

/// A save that failed, over text recovered earlier, that cannot be protected either.
fn everything_went_wrong(app: &mut App) {
    let tab = app.active_tab_mut().unwrap();
    tab.document.insert("typed ");
    tab.save_failure = Some(
        "cannot save /home/someone/Documents/Projects/a rather long file name.txt: No space left on device"
            .into(),
    );
    tab.recovery_notice = Some(
        "This text was recovered after a storage problem. Review it before choosing where to save it."
            .into(),
    );
    tab.protection_failure = Some(ProtectionFailure {
        failures: 1,
        since: Instant::now(),
        reason: "This tab's text could not be stored: disk full".into(),
        next_retry: Instant::now() + Duration::from_secs(3600),
        text_safe: false,
    });
}

#[test]
fn a_long_notice_is_wrapped_and_its_answers_stay_inside() {
    let _appearance = AppearanceGuard::new();
    for (width, height, scale, size) in [
        (420, 680, 1, TextSize::LARGEST),
        (420, 400, 1, TextSize::LARGEST),
        (420, 300, 2, TextSize::LARGEST),
        (960, 680, 1, TextSize::STANDARD),
    ] {
        let (mut app, _scratch, _) = opened_app("notice-wraps", "a.txt", "text");
        everything_went_wrong(&mut app);
        let mut window = sized(app, width, height, size);
        window.set_scale(scale);
        window.app_mut().app.moved_controls.reset();
        window.app_mut().layout.inactive.clear();
        let layout = window.app().layout.clone();
        let band = layout.notice.as_ref().unwrap();
        let room = layout.status.area.y - layout.toolbar.bottom();
        assert!(band.rect.height <= room / 2, "the text keeps half");
        assert!(band.message_rect.right() <= band.rect.right());
        let full = band.message_rect.height;
        assert!(full > 2 * window.app().fonts.text.line_height(theme::text_size()) * scale);
        let seen = band.message_rect.intersect(band.viewport);
        for button in &band.buttons {
            assert!(button.rect.y >= seen.bottom(), "nothing overlaps");
            assert!(button.rect.right() <= band.rect.right());
            assert!(
                button.rect.bottom() <= band.rect.bottom(),
                "Retry stays in sight"
            );
            let (x, y) = button.rect.middle();
            assert_eq!(
                view::control_at(&layout, x, y),
                Some(button.control.clone())
            );
        }
        assert_eq!(band.scrollbar.is_some(), full > band.viewport.height);

        // What does not fit is scrolled to, and the answers stay where they are.
        let (x, y) = band.viewport.middle();
        window.move_to(x / f64::from(scale), y / f64::from(scale));
        for _ in 0..40 {
            window.wheel(1, false);
        }
        let after = window.app().layout.notice.clone().unwrap();
        assert!(after.message_rect.bottom() <= after.viewport.bottom());
        assert_eq!(after.buttons[0].rect, band.buttons[0].rect);
    }
}

#[test]
fn the_rows_of_a_wrapped_notice_copy_as_the_sentence_they_were() {
    let _appearance = AppearanceGuard::new();
    let (mut app, _scratch, _) = opened_app("notice-copies", "a.txt", "text");
    everything_went_wrong(&mut app);
    let mut window = sized(app, 420, 680, TextSize::LARGEST);
    let band = window.app().layout.notice.clone().unwrap();
    let words = band.message.clone();
    assert!(words.contains("to save it. This tab"), "{words}");
    let rows: Vec<_> = window
        .shown_lines()
        .into_iter()
        .filter(|(row, _)| row.len() > 3 && words.contains(row.trim_end()))
        .collect();
    assert!(rows.len() > 2, "{rows:?}");
    let area = band.message_rect;
    window.drag(
        (f64::from(area.x + 1), f64::from(area.y + 8)),
        (f64::from(area.right() - 2), f64::from(area.bottom() - 8)),
        4,
    );
    window.chord(CTRL, Keysym::c);
    assert_eq!(window.copied_text().as_deref(), Some(&*words));
}

#[test]
fn the_spelling_panel_s_answers_stand_side_by_side_where_there_is_room() {
    let _appearance = AppearanceGuard::new();
    for language in [Language::English, Language::German, Language::French] {
        with_language(language, || {
            for (width, one_row) in [(960, true), (420, false)] {
                let (app, _scratch, _) = opened_app("spelling-row", "a.txt", "teh cat");
                let mut window = sized(app, width, 600, TextSize::LARGEST);
                window.with(|notepad, desk| {
                    let id = notepad.window;
                    let command = Command::CheckSpellingFile as u32;
                    assert!(notepad.command(desk, id, command));
                    notepad.app.finish_spelling_for_test();
                    notepad.remeasure();
                    desk.redraw(id);
                });
                let frame = window.app().layout.spelling.clone().unwrap().frame;
                assert_eq!(frame.buttons.len(), 4);
                assert!(frame.panel.x >= 0 && frame.panel.right() <= width);
                let rows: std::collections::BTreeSet<_> =
                    frame.buttons.iter().map(|button| button.y).collect();
                if one_row {
                    assert_eq!(rows.len(), 1, "{:?}", frame.buttons);
                }
                for button in &frame.buttons {
                    assert!(button.x >= frame.panel.x && button.right() <= frame.panel.right());
                }
            }
        });
    }
}

//! Every text the window shows can be selected and copied
//! (`frontend/shown_text.rs`), through the window's own input path.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use seeddesk_ui::shown_text::ShownLine;
use seeddesk_ui::text_layout::{Affinity, Caret};

const CHAT: &str = "92929292929292929292929292929292";

fn window_with_a_chat() -> (HeadlessMutator, usize) {
    let mut window = HeadlessMutator::open();
    let index = window.store_chat(CHAT);
    window.mutator.select_chat(index);
    window.focus();
    window.draw();
    (window, index)
}

fn shown_line(window: &HeadlessMutator, text: &str) -> ShownLine {
    window
        .mutator
        .shown_text
        .shown
        .lines()
        .iter()
        .find(|line| &*line.text == text)
        .unwrap_or_else(|| {
            panic!(
                "the window shows no line {text:?}; it shows {:?}",
                window
                    .mutator
                    .shown_text
                    .shown
                    .lines()
                    .iter()
                    .map(|line| line.text.to_string())
                    .collect::<Vec<_>>()
            )
        })
        .clone()
}

/// Where, in logical pixels, the caret before `byte` of `line` stands, half
/// way down the line.
fn point_at(window: &HeadlessMutator, line: &ShownLine, byte: usize) -> (f64, f64) {
    let scale = f64::from(window.mutator.scale);
    let x = line
        .layout
        .caret_x(Caret {
            byte,
            affinity: Affinity::Leading,
        })
        .unwrap_or(0.0);
    let bounds = line.bounds();
    (
        (f64::from(line.left) + f64::from(x) * f64::from(line.scale)) / scale,
        (f64::from(bounds.y) + f64::from(bounds.height) / 2.0) / scale,
    )
}

fn sweep_line(window: &mut HeadlessMutator, line: &ShownLine) {
    let from = point_at(window, line, 0);
    let to = point_at(window, line, line.text.len());
    window.sweep((from.0 + 1.0, from.1), (to.0 + 4.0, to.1));
    window.draw();
}

fn alt() -> Modifiers {
    Modifiers {
        alt: true,
        ..Modifiers::default()
    }
}

fn copy(window: &mut HeadlessMutator) -> Option<String> {
    window.hold_modifiers(Modifiers {
        ctrl: true,
        ..Modifiers::default()
    });
    window.press_key(Keysym::c, None);
    window.hold_modifiers(Modifiers::default());
    window
        .mutator
        .owned_clipboard_text()
        .map(|text| text.as_str().to_owned())
}

#[test]
fn a_click_on_a_button_still_clicks_it_and_selects_nothing() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = window_with_a_chat();
    let label = shown_line(&window, "Test Jobs");
    window.click(point_at(&window, &label, 4));
    window.settle_filesystem();
    assert!(window.mutator.test_jobs.is_some(), "the button was pressed");
    assert!(
        window
            .mutator
            .shown_text
            .selection
            .is_empty(&window.mutator.shown_text.shown),
        "a click selects nothing"
    );
}

#[test]
fn a_plain_drag_over_a_button_label_keeps_the_press_for_the_button() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = window_with_a_chat();
    let label = shown_line(&window, "Test Jobs");
    sweep_line(&mut window, &label);
    window.settle_filesystem();
    assert!(
        window.mutator.test_jobs.is_some(),
        "a press and release on the button is the button's"
    );
    assert_eq!(copy(&mut window), None, "the drag selected nothing");
}

#[test]
fn alt_and_a_drag_select_a_buttons_label_without_pressing_it() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = window_with_a_chat();
    let label = shown_line(&window, "Test Jobs");
    window.hold_modifiers(alt());
    let from = point_at(&window, &label, "Test ".len());
    let to = point_at(&window, &label, label.text.len());
    window.sweep(from, (to.0 + 4.0, to.1));
    window.hold_modifiers(Modifiers::default());
    window.settle_filesystem();
    window.draw();
    assert!(
        window.mutator.test_jobs.is_none(),
        "the button was never pressed"
    );
    assert_eq!(copy(&mut window).as_deref(), Some("Jobs"));
}

#[test]
fn a_secondary_press_on_a_control_offers_its_text_to_copy() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = window_with_a_chat();
    let label = shown_line(&window, "(+) New Chat");
    window.secondary_click(point_at(&window, &label, 4));
    let menu = window
        .mutator
        .text_menu
        .clone()
        .expect("Copy text is offered");
    assert_eq!(menu.text, "(+) New Chat");
    window.draw();
    let layout = crate::text_menu_layout(&menu, window.mutator.width, window.mutator.height);
    window.click_area(layout.items[0].1);
    assert!(window.mutator.text_menu.is_none());
    assert!(
        window.mutator.picker.is_none(),
        "the button was never pressed"
    );
    assert_eq!(
        window
            .mutator
            .owned_clipboard_text()
            .map(|text| text.as_str().to_owned())
            .as_deref(),
        Some("(+) New Chat")
    );
}

#[test]
fn a_shortened_chat_title_copies_whole_from_its_rows_menu() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_a_chat();
    let title = "Investigate why the build monitor keeps logging the same flaky test twice";
    window.mutator.chats[index].chat.custom_name = Some(title.to_owned());
    window.mutator.frames.invalidate();
    window.draw();
    let shown = window
        .mutator
        .shown_text
        .shown
        .lines()
        .iter()
        .find(|line| line.whole.as_deref() == Some(title))
        .cloned()
        .expect("the row shows the title shortened, standing for the whole");
    assert!(shown.text.ends_with('…'));
    window.secondary_click(point_at(&window, &shown, 2));
    let menu = window.mutator.chat_menu.clone().expect("the row's menu");
    assert!(menu.items.contains(&ChatMenuItem::CopyText));
    let copied = menu.text.clone().expect("the row's text");
    assert!(copied.contains(title), "{copied:?}");

    window.press_key(Keysym::Escape, None);
    window.draw();
    window.hold_modifiers(alt());
    let from = point_at(&window, &shown, 0);
    let to = point_at(&window, &shown, 3);
    window.sweep(from, to);
    window.hold_modifiers(Modifiers::default());
    window.draw();
    assert_eq!(copy(&mut window).as_deref(), Some(title));
}

#[test]
fn selected_text_holds_still_while_held_and_a_changed_selection_is_dropped() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_a_chat();
    let row = shown_line(&window, "New chat");
    let from = point_at(&window, &row, 0);
    let to = point_at(&window, &row, row.text.len());
    window.hold_modifiers(alt());
    window.press_and_hold(from);
    window.carry(from, (to.0 + 2.0, to.1));
    window.draw();
    // The chat is renamed while the button is still down: the frame that
    // would show it is withheld, so the selected words stay where they were.
    window.mutator.chats[index].chat.custom_name = Some("Renamed".to_owned());
    window.mutator.frames.invalidate();
    window.draw();
    assert_eq!(shown_line(&window, "New chat").key(), row.key());
    assert!(
        !window
            .mutator
            .shown_text
            .shown
            .lines()
            .iter()
            .any(|line| &*line.text == "Renamed"),
        "the renamed title is not shown while the selection is held"
    );
    window.let_go((to.0 + 2.0, to.1));
    window.hold_modifiers(Modifiers::default());
    window.draw();
    shown_line(&window, "Renamed");
    assert_eq!(
        copy(&mut window),
        None,
        "a selection whose text changed is dropped rather than copied"
    );
}

#[test]
fn a_menu_laid_over_text_covers_it() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = window_with_a_chat();
    let row = shown_line(&window, "New chat");
    window.secondary_click(point_at(&window, &row, 1));
    window.draw();
    let menu = window.mutator.chat_menu.clone().expect("the row's menu");
    let card = crate::chat_menu_layout(&menu, window.mutator.width, window.mutator.height).card;
    let scale = window.mutator.scale;
    let shown = &window.mutator.shown_text.shown;
    let labels: Vec<String> = menu
        .items
        .iter()
        .map(|item| item.label().to_owned())
        .collect();
    // A menu row may be drawn shortened; it stands for its whole label.
    let is_label = |line: &ShownLine| {
        let whole = line.whole.as_deref().unwrap_or(&line.text);
        labels.iter().any(|label| label == whole)
    };
    let mut covered = 0;
    for line in shown.lines() {
        if is_label(line) {
            continue;
        }
        let bounds = line.bounds();
        let (x, y) = (
            bounds.x as f32 + bounds.width as f32 / 2.0,
            bounds.y as f32 + bounds.height as f32 / 2.0,
        );
        if card.contains(f64::from(x / scale), f64::from(y / scale)) {
            covered += 1;
            assert!(
                shown
                    .line_at(x, y)
                    .is_none_or(|i| is_label(&shown.lines()[i])),
                "{:?} lies under the menu yet is reached through it",
                line.text
            );
        }
    }
    assert!(covered > 0, "the menu lies over some text");
}

fn window_on_settings() -> HeadlessMutator {
    let (mut window, _) = window_with_a_chat();
    window.mutator.settings_open = true;
    window.mutator.frames.invalidate();
    window.draw();
    window
}

#[test]
fn a_plain_drag_over_a_label_selects_it_and_ctrl_c_copies_it() {
    seeddesk_test_seal::seal_test!();
    let mut window = window_on_settings();
    let label = shown_line(&window, "Most chats running at once");
    sweep_line(&mut window, &label);
    assert!(window.mutator.settings_open, "the page took no press");
    assert_eq!(
        copy(&mut window).as_deref(),
        Some("Most chats running at once")
    );

    let selected = window
        .mutator
        .shown_text
        .highlights()
        .iter()
        .map(|(key, _)| *key)
        .collect::<Vec<_>>();
    assert_eq!(selected, vec![label.key()]);
}

#[test]
fn a_double_click_takes_a_word_and_a_click_selects_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut window = window_on_settings();
    let label = shown_line(&window, "Estimated cost of every chat");
    let word = point_at(&window, &label, "Estimated co".len());
    window.click(word);
    window.draw();
    assert_eq!(copy(&mut window), None, "a click chooses nothing");
    window.double_click(word);
    window.draw();
    assert_eq!(copy(&mut window).as_deref(), Some("cost"));
    window.mutator.set_clipboard(String::new());
    window.press_key(Keysym::Down, None);
    assert_eq!(copy(&mut window).as_deref(), Some(""));
}

#[test]
fn a_drag_across_several_rows_copies_them_as_lines_in_reading_order() {
    seeddesk_test_seal::seal_test!();
    let mut window = window_on_settings();
    let first = shown_line(&window, "Most chats running at once");
    let last = shown_line(&window, "Estimated cost of every chat");
    let from = point_at(&window, &first, 0);
    let to = point_at(&window, &last, "Estimated".len());
    window.sweep((from.0 + 1.0, from.1), to);
    window.draw();
    let copied = copy(&mut window).expect("the sweep chose text");
    assert!(
        copied.starts_with("Most chats running at once"),
        "{copied:?}"
    );
    assert!(copied.ends_with("\nEstimated"), "{copied:?}");
    assert!(
        copied.contains("More chats wait for room."),
        "the description between them is read in order: {copied:?}"
    );
    assert!(
        !copied.contains('−') && !copied.contains('+'),
        "a plain sweep passes over the buttons beside the rows: {copied:?}"
    );
}

#[test]
fn a_selection_in_a_field_after_one_on_a_label_is_what_ctrl_c_copies() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_a_chat();
    let label = shown_line(&window, "(+) New Chat");
    window.hold_modifiers(alt());
    sweep_line(&mut window, &label);
    window.hold_modifiers(Modifiers::default());
    assert!(!window
        .mutator
        .shown_text
        .selection
        .is_empty(&window.mutator.shown_text.shown));
    window.type_text("draft words");
    window.hold_modifiers(Modifiers {
        ctrl: true,
        ..Modifiers::default()
    });
    window.press_key(Keysym::a, None);
    window.hold_modifiers(Modifiers::default());
    assert_eq!(
        window.mutator.chats[index].chat.input.selected_text(),
        Some("draft words")
    );
    assert!(
        window
            .mutator
            .shown_text
            .selection
            .is_empty(&window.mutator.shown_text.shown),
        "the key that selected in the field put the label's selection away"
    );
    assert_eq!(copy(&mut window).as_deref(), Some("draft words"));
}

#[test]
fn a_sweep_over_the_conversation_keeps_its_own_selection_and_copy() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let index = window.store_started_chat(CHAT, "Please check the pointer sweep");
    window.mutator.select_chat(index);
    window.focus();
    window.draw();
    // A label is selected first; the sweep over the conversation takes the
    // selection over, as one selection stands at a time.
    let row = shown_line(&window, "(+) New Chat");
    window.hold_modifiers(alt());
    sweep_line(&mut window, &row);
    window.hold_modifiers(Modifiers::default());

    let mutator = &window.mutator;
    let chat = &mutator.chats[index].chat;
    let layout = layout_transcript(
        &mutator.font,
        chat,
        mutator.sidebar_width,
        mutator.width as i32,
        mutator.question_transcript_height(),
        mutator.transcript_top(),
        false,
        None,
        mutator.field_rows(),
        mutator.scale,
    );
    let placed = crate::placed_transcript_lines(
        &layout,
        mutator.sidebar_width,
        mutator.width as i32,
        layout.offset_from_end(chat.scroll),
    );
    let line = placed
        .iter()
        .find(|line| line.line.text.contains("pointer sweep"))
        .expect("the message is shown");
    let x = f64::from(line.left + line.line.runs[0].x);
    let y = f64::from(line.top + line.line.height / 2);
    let end = x + f64::from(text_width(&mutator.font, &line.line.text, line.line.size)) + 1.0;
    let expected = line.line.text.clone();
    drop(placed);
    drop(layout);
    window.sweep((x, y), (end, y));
    window.draw();
    assert!(window.mutator.chats[index]
        .chat
        .selection
        .is_some_and(|selection| !selection.is_empty()));
    assert!(window
        .mutator
        .shown_text
        .selection
        .is_empty(&window.mutator.shown_text.shown));
    let copied = copy(&mut window).expect("the conversation's own selection copies");
    assert!(
        copied.contains("pointer sweep") && expected.ends_with(&copied),
        "{copied:?} is the swept part of {expected:?}"
    );
}

#[test]
fn a_code_block_s_language_is_text_to_select_and_no_part_of_the_code() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_a_chat();
    window.mutator.chats[index].chat.messages.push(test_message(
        Speaker::Agent,
        "```python\nprint(1)\nprint(2)\n```",
    ));
    window.mutator.chats[index].chat.invalidate_layout();
    window.mutator.frames.invalidate();
    window.draw();
    let language = shown_line(&window, "python");
    let (from, to) = (
        point_at(&window, &language, 0),
        point_at(&window, &language, "python".len()),
    );
    let Some(target @ ClickTarget::TranscriptCode(hit)) = window.mutator.click_target(from) else {
        panic!("the bar is a part of the code block");
    };
    assert!(hit.bar && !hit.control);
    assert_eq!(target.text_role(), crate::TextRole::Plain);
    let copy = ClickTarget::TranscriptCode(crate::CodeHit {
        control: true,
        ..hit
    });
    assert_eq!(copy.text_role(), crate::TextRole::Control);

    window.sweep(from, to);
    window.ctrl_key(Keysym::c);
    assert_eq!(window.copied_text().as_deref(), Some("python"));
    assert!(
        window.mutator.chats[index].chat.selection.is_none(),
        "sweeping the bar selected the code under it"
    );
}

//! The window's everyday conveniences: taking a prepared message back, the Start button, the chat
//! menu's Rename and Archive rows, the waiting count beside the attention sign, and the shortcuts
//! that reach New chat, Settings and the next waiting chat.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::{attention_count_area, attention_count_label, render_attention_badge, ArchiveConcern};
use seeddesk_ui::appearance::{self, theme, Snapshot};

const FIRST: &str = "0000000000000000000000000000e001";
const SECOND: &str = "0000000000000000000000000000e002";
const THIRD: &str = "0000000000000000000000000000e003";

struct RestoreAppearance(Snapshot);

impl Drop for RestoreAppearance {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

fn prepared_chat(messages: &[&str]) -> (HeadlessMutator, usize) {
    let mut h = HeadlessMutator::open();
    let chat = h.store_chat(FIRST);
    h.mutator.select_chat(chat);
    h.mutator.chats[chat].chat.prepared = messages.iter().map(|text| (*text).to_owned()).collect();
    h.mutator.store_prepared_messages(chat);
    h.settle_filesystem();
    h.focus();
    h.draw();
    (h, chat)
}

/// The middle of the control answering `target`, found the way a press finds it.
#[track_caller]
fn press(h: &mut HeadlessMutator, target: ClickTarget) {
    let (_, role, area) = h.mutator.widget_target_geometry(
        target,
        (0.0, 0.0),
        h.mutator.width as i32,
        h.mutator.height as i32,
    );
    assert_eq!(role, "button");
    let at = middle(area);
    assert_eq!(h.mutator.click_target(at), Some(target));
    h.click(at);
}

#[test]
fn a_double_click_takes_back_one_prepared_message() {
    seeddesk_test_seal::seal_test!();
    let (mut h, chat) = prepared_chat(&["one", "two", "three"]);
    let control = h
        .mutator
        .prepared_message_control(ClickTarget::DeletePrepared(1))
        .expect("the message is in view");
    h.double_click(middle(h.mutator.question_screen_area(control.shown)));
    h.settle_filesystem();
    assert_eq!(h.mutator.chats[chat].chat.prepared, ["one", "three"]);
}

#[test]
fn start_never_stands_where_a_vanished_stepper_was() {
    for (models, accounts) in [(1, false), (2, false), (3, true)] {
        let line = crate::prepared_line_layout(DEFAULT_SIDEBAR_WIDTH, 1_200, 0, models, accounts);
        for model in &line.models {
            for stepper in [model.fewer, model.more] {
                assert!(line.start.x + line.start.width < stepper.x);
            }
        }
        assert!(line.start.x > DEFAULT_SIDEBAR_WIDTH && line.text_right < line.start.x);
    }
}

fn stored(h: &HeadlessMutator) -> Vec<String> {
    h.mutator.chat_store.read_chat_prepared(FIRST)
}

#[test]
fn editing_a_prepared_message_keeps_the_draft_already_in_the_field() {
    seeddesk_test_seal::seal_test!();
    let (mut h, chat) = prepared_chat(&["first part", "second part"]);
    h.keep_frame("everyday-prepared");

    press(&mut h, ClickTarget::EditPrepared(0));
    h.settle_filesystem();
    assert_eq!(h.mutator.chats[chat].chat.input.text(), "first part");
    assert_eq!(h.mutator.chats[chat].chat.prepared, ["second part"]);
    assert_eq!(stored(&h), ["second part"]);

    // The field holds that text now, so the next message goes above it.
    h.draw();
    press(&mut h, ClickTarget::EditPrepared(0));
    h.settle_filesystem();
    let input = &h.mutator.chats[chat].chat.input;
    assert_eq!(input.text(), "second part\n\nfirst part");
    assert_eq!(input.caret(), "second part".len());
    assert!(h.mutator.chats[chat].chat.prepared.is_empty() && stored(&h).is_empty());

    // Taking it back is one step of the field's own undo.
    h.ctrl_key(Keysym::z);
    assert_eq!(h.mutator.chats[chat].chat.input.text(), "first part");
}

#[test]
fn deleting_a_prepared_message_leaves_the_others_and_the_draft() {
    seeddesk_test_seal::seal_test!();
    let (mut h, chat) = prepared_chat(&["first part", "second part"]);
    h.type_text("draft");
    h.draw();

    press(&mut h, ClickTarget::DeletePrepared(1));
    // The removal is still being written: a second press waits for it.
    h.mutator.delete_prepared_message(0);
    assert_eq!(h.mutator.chats[chat].chat.prepared, ["first part"]);
    assert!(h.mutator.notice.is_some());
    h.settle_filesystem();
    assert_eq!(stored(&h), ["first part"]);
    assert_eq!(h.mutator.chats[chat].chat.input.text(), "draft");

    // Once the opening is on its way nothing can be taken back, and the
    // bubble keeps its size.
    let heights = |h: &HeadlessMutator| {
        let conversation = h
            .mutator
            .open_conversation(&h.mutator.conversation_geometry())
            .unwrap();
        conversation
            .layout
            .blocks
            .iter()
            .map(|block| block.bubble_height)
            .collect::<Vec<_>>()
    };
    let before = heights(&h);
    h.mutator.chats[chat].chat.opening_on_its_way = true;
    h.mutator.chats[chat].chat.bump_sidecar_revision();
    assert_eq!(heights(&h), before);
    assert!(h
        .mutator
        .prepared_message_control(ClickTarget::DeletePrepared(0))
        .is_none());
    h.mutator.delete_prepared_message(0);
    assert_eq!(h.mutator.chats[chat].chat.prepared, ["first part"]);
}

#[test]
fn start_sends_the_opening_as_enter_in_an_empty_field_does() {
    seeddesk_test_seal::seal_test!();
    for by_button in [false, true] {
        let (mut h, chat) = prepared_chat(&["do the work"]);
        h.attach_host(chat);
        if by_button {
            // What stands in the field is not part of the opening.
            h.type_text("later");
            h.draw();
            press(&mut h, ClickTarget::PreparedFleet(PreparedControl::Start));
        } else {
            h.press_key(Keysym::Return, None);
        }
        let pending = h.mutator.chats[chat]
            .shared
            .pending_submission
            .as_ref()
            .expect("the opening is being sent");
        assert!(pending.opening.is_some());
        assert_eq!(pending.text, "do the work");
        assert_eq!(
            h.mutator.chats[chat].chat.input.text(),
            if by_button { "later" } else { "" }
        );
    }
}

#[test]
fn the_keyboard_ring_reaches_every_prepared_message_control() {
    seeddesk_test_seal::seal_test!();
    let (mut h, chat) = prepared_chat(&["first part"]);
    let controls = h.mutator.ring_controls();
    for target in [
        ClickTarget::EditPrepared(0),
        ClickTarget::DeletePrepared(0),
        ClickTarget::PreparedFleet(PreparedControl::Start),
    ] {
        assert!(
            controls.iter().any(|control| control.target == target),
            "{target:?} is out of the keyboard's reach: {controls:?}"
        );
    }
    h.press_key(Keysym::F6, None);
    walk_ring_to(&mut h, ClickTarget::EditPrepared(0));
    h.press_key(Keysym::Return, None);
    h.settle_filesystem();
    assert!(h.mutator.key_ring.is_none(), "the field has the keyboard");
    h.type_text("!");
    assert_eq!(h.mutator.chats[chat].chat.input.text(), "first part!");
}

/// Three chats whose hosts answered: the first is quiet, and the others are
/// still working.
fn one_quiet_and_two_working() -> HeadlessMutator {
    let mut h = HeadlessMutator::open();
    for identity in [FIRST, SECOND, THIRD] {
        let chat = h.store_started_chat(identity, &format!("Chat {identity}"));
        h.attach_host(chat);
    }
    for (identity, status) in [
        (FIRST, ChatStatus::Ready),
        (SECOND, ChatStatus::Streaming),
        (THIRD, ChatStatus::Streaming),
    ] {
        let chat = h.chat_index_of(identity);
        h.mutator.chats[chat].chat.status = status;
    }
    h.focus();
    h.draw();
    h
}

fn select_all(h: &mut HeadlessMutator) {
    let chats = [FIRST, SECOND, THIRD].map(str::to_owned).to_vec();
    h.mutator.show_selected_chats(ChatSelection {
        anchor: chats.first().cloned(),
        chats,
    });
    h.settle_filesystem();
    h.draw();
}

fn archived(h: &HeadlessMutator) -> [bool; 3] {
    [FIRST, SECOND, THIRD].map(|id| h.mutator.chats[h.chat_index_of(id)].chat.archived)
}

fn take_item(h: &mut HeadlessMutator, identity: &str, item: ChatMenuItem) {
    let at = h.chat_row_center(h.chat_index_of(identity));
    h.take_chat_menu_item(at, item);
}

#[test]
fn archiving_a_selection_asks_once_about_the_chats_worth_asking_about() {
    seeddesk_test_seal::seal_test!();
    let mut h = one_quiet_and_two_working();
    select_all(&mut h);
    take_item(&mut h, SECOND, ChatMenuItem::Archive(true));

    assert_eq!(archived(&h), [true, false, false], "the quiet chat is gone");
    h.keep_frame("everyday-archive-several");
    let Some(WindowQuestion::Archive(asked)) = h.mutator.window_question.clone() else {
        panic!("the working chats are asked about");
    };
    assert_eq!(
        asked
            .chats
            .iter()
            .map(|chat| (chat.chat.as_str(), chat.concerns.as_slice()))
            .collect::<Vec<_>>(),
        [
            (SECOND, [ArchiveConcern::Working].as_slice()),
            (THIRD, [ArchiveConcern::Working].as_slice())
        ]
    );
    h.press_key(Keysym::Escape, None);
    assert!(h.mutator.window_question.is_none());
    assert_eq!(archived(&h), [true, false, false]);

    h.mutator
        .archive_chats(vec![SECOND.to_owned(), THIRD.to_owned()]);
    // One of them left by another route: the card stays as it is and
    // confirming it archives the one still listed.
    let second = h.chat_index_of(SECOND);
    h.mutator.set_chat_archived(second, true);
    h.mutator.reconcile_window_question();
    assert!(h.mutator.window_question.is_some());
    h.mutator.confirm_archive_confirmation();
    h.settle_filesystem();
    assert!(h.mutator.window_question.is_none());
    assert_eq!(archived(&h), [true, true, true]);

    h.mutator.toggle_archive_view();
    h.draw();
    select_all(&mut h);
    take_item(&mut h, SECOND, ChatMenuItem::Archive(false));
    assert_eq!(archived(&h), [false, false, false]);
    for identity in [FIRST, SECOND, THIRD] {
        assert!(!h.mutator.chat_store.read_chat_archived(identity));
    }
}

#[test]
fn the_chat_menu_renames_the_row_it_was_opened_on() {
    seeddesk_test_seal::seal_test!();
    let mut h = one_quiet_and_two_working();
    h.mutator.select_chat(h.chat_index_of(FIRST));
    h.draw();
    take_item(&mut h, SECOND, ChatMenuItem::Rename);
    let second = h.chat_index_of(SECOND);
    assert_eq!(
        h.mutator.rename.as_ref().map(|rename| rename.index),
        Some(second)
    );
    h.type_text("Named here");
    h.press_key(Keysym::Return, None);
    h.settle_filesystem();
    assert_eq!(
        h.mutator.chats[h.chat_index_of(SECOND)].chat.title(),
        "Named here"
    );

    select_all(&mut h);
    h.secondary_click(h.chat_row_center(h.chat_index_of(SECOND)));
    let menu = h.mutator.chat_menu.clone().expect("the menu opens");
    assert!(
        !menu.offers(ChatMenuItem::Rename),
        "several have no one name"
    );
}

#[test]
fn the_keyboard_opens_a_rows_menu_and_archives_from_it() {
    seeddesk_test_seal::seal_test!();
    let mut h = one_quiet_and_two_working();
    h.mutator.select_chat(h.chat_index_of(SECOND));
    h.draw();

    // Escape gives up the menu, then the ring.
    h.press_key(Keysym::Menu, None);
    assert!(h.mutator.chat_menu.is_some());
    assert_eq!(
        ring_target(&h),
        Some(ClickTarget::ChatMenu(ChatMenuItem::Rename))
    );
    h.press_key(Keysym::Escape, None);
    assert!(h.mutator.chat_menu.is_none());
    assert_eq!(
        ring_target(&h),
        Some(ClickTarget::Chat(h.chat_index_of(SECOND)))
    );

    // Shift+F10 opens the menu of the row the ring stands on.
    let first = h.chat_index_of(FIRST);
    walk_ring_to(&mut h, ClickTarget::Chat(first));
    h.shortcut_with(
        Keysym::F10,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    assert_eq!(
        h.mutator.chat_menu.as_ref().map(|menu| menu.chat.as_str()),
        Some(FIRST)
    );
    walk_ring_to(&mut h, ClickTarget::ChatMenu(ChatMenuItem::Archive(true)));
    h.press_key(Keysym::Return, None);
    h.settle_filesystem();
    assert_eq!(archived(&h), [true, false, false]);
}

#[test]
fn the_smallest_window_reaches_the_menus_last_row() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance(appearance::current());
    let (width, height) = crate::frontend::MINIMUM_WINDOW;
    for size in appearance::TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        appearance::adopt(snapshot);
        let mut h = one_quiet_and_two_working();
        h.resize(width, height);
        h.draw();
        h.secondary_click(h.chat_row_center(h.chat_index_of(FIRST)));
        let menu = h.mutator.chat_menu.clone().expect("the menu opens");
        let layout = crate::chat_menu_layout(&menu, width, height);
        let (_, last) = *layout.items.last().unwrap();
        h.draw();
        h.keep_frame(&format!("everyday-menu-{size:?}"));
        assert!(last.y + last.height <= height as i32, "{size:?}: {last:?}");
    }
}

#[test]
fn the_sign_counts_the_waiting_chats_in_room_it_always_keeps() {
    seeddesk_test_seal::seal_test!();
    assert_eq!(
        [0, 1, 42, 99, 100].map(attention_count_label),
        [None, Some("1"), Some("42"), Some("99"), Some("99+")]
            .map(|label| label.map(str::to_owned))
    );
    let mut h = HeadlessMutator::open();
    h.focus();
    let width = h.mutator.width;
    let press = crate::attention_press_area(width);
    let count = attention_count_area(width);
    assert!(
        count.x + count.width < crate::window_control_area(width, WindowControl::Minimize).x,
        "the number stays clear of the window controls"
    );
    let target = |h: &HeadlessMutator| h.mutator.click_target(middle(count));
    assert_eq!(h.mutator.attention_shown(), (Some(AttentionSign::Quiet), 0));
    assert_eq!(target(&h), Some(ClickTarget::AttentionBadge));

    h.store_started_chat(FIRST, "one");
    h.store_started_chat(SECOND, "two");
    h.settle_attention();
    assert_eq!(
        h.mutator.attention_shown(),
        (Some(AttentionSign::Waiting), 2)
    );
    h.draw();
    h.keep_frame("everyday-waiting-count");
    assert!(h
        .mutator
        .shown_text
        .shown
        .lines()
        .iter()
        .any(|line| &*line.text == "2"));
    assert_eq!(target(&h), Some(ClickTarget::AttentionBadge));
    let (label, _, area) = h.mutator.widget_target_geometry(
        ClickTarget::AttentionBadge,
        middle(press),
        width as i32,
        h.mutator.height as i32,
    );
    assert_eq!((label.as_str(), area), ("Chats waiting: 2", press));
    h.click(middle(count));
    assert!(h.mutator.active_chat.is_some(), "the number is the sign's");
}

#[test]
fn the_waiting_count_reads_in_every_shipped_theme_with_high_contrast_off_and_on() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance(appearance::current());
    let font = test_font();
    let width = i32::try_from(INITIAL_WIDTH).unwrap();
    let height = crate::header_height(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
    let area = attention_count_area(INITIAL_WIDTH);
    for shipped in theme::SHIPPED {
        for high_contrast in [false, true] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.theme = theme::ThemeName::new(shipped.name).unwrap();
            snapshot.preferences.high_contrast = high_contrast;
            appearance::adopt(snapshot);
            for waiting in [7, 42, 250] {
                // Drawn large, so a stroke has pixels of nothing but its own colour.
                let scale = 4;
                let (w, h) = (width * scale, height * scale);
                let mut pixels = vec![0u8; (w * h * 4) as usize];
                let mut canvas = Canvas::over(&mut pixels, w, h, scale as f32);
                render_attention_badge(
                    &mut canvas,
                    &font,
                    width,
                    false,
                    AttentionSign::Waiting,
                    waiting,
                );
                let at = |x: i32, y: i32| {
                    let index = ((y * w + x) * 4) as usize;
                    [pixels[index + 2], pixels[index + 1], pixels[index]]
                };
                let ground = at((area.x + area.width / 2) * scale, area.y * scale + scale);
                let best = (area.y * scale..(area.y + area.height) * scale)
                    .flat_map(|y| {
                        ((area.x + area.height / 2) * scale
                            ..(area.x + area.width - area.height / 2) * scale)
                            .map(move |x| (x, y))
                    })
                    .map(|(x, y)| appearance::contrast_ratio(at(x, y), ground))
                    .fold(0.0, f64::max);
                assert!(
                    best >= 4.5,
                    "{} high contrast {high_contrast}: {waiting} reads {best:.2}:1",
                    shipped.name
                );
            }
        }
    }
}

fn alt(h: &mut HeadlessMutator, keysym: Keysym) {
    h.shortcut_with(
        keysym,
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
}

#[test]
fn shortcuts_reach_new_chat_settings_and_the_next_waiting_chat() {
    seeddesk_test_seal::seal_test!();
    let mut h = HeadlessMutator::open_with_providers();
    let first = h.store_started_chat(FIRST, "one");
    let second = h.store_started_chat(SECOND, "two");
    h.settle_attention();
    h.focus();
    h.mutator.select_chat(first);

    h.ctrl_key(Keysym::n);
    assert!(h.mutator.picker.is_some());
    // An open picker keeps the keyboard.
    h.ctrl_key(Keysym::comma);
    assert!(h.mutator.picker.is_some() && !h.mutator.settings_open);
    h.press_key(Keysym::Escape, None);

    h.ctrl_key(Keysym::comma);
    h.settle_filesystem();
    assert!(h.mutator.settings_open);
    h.ctrl_key(Keysym::n);
    assert!(h.mutator.picker.is_some() && !h.mutator.settings_open);
    h.press_key(Keysym::Escape, None);

    let waiting = h.mutator.attention_chats();
    assert_eq!(waiting, [first, second]);
    h.mutator.select_chat(first);
    alt(&mut h, Keysym::a);
    assert_eq!(h.mutator.active_chat, Some(second));
    alt(&mut h, Keysym::a);
    assert_eq!(h.mutator.active_chat, Some(first));
    assert_eq!(h.mutator.chats[first].chat.input.text(), "");

    // A name being typed is not given up for any of them.
    h.press_key(Keysym::F2, None);
    h.ctrl_key(Keysym::n);
    h.ctrl_key(Keysym::comma);
    alt(&mut h, Keysym::a);
    assert!(h.mutator.rename.is_some() && h.mutator.picker.is_none());
    assert!(!h.mutator.settings_open);
    assert_eq!(h.mutator.active_chat, Some(first));
}

#[test]
fn alt_a_leaves_a_chats_own_card_and_stays_put_under_a_window_question() {
    seeddesk_test_seal::seal_test!();
    let mut h = HeadlessMutator::open();
    let first = h.store_started_chat(FIRST, "one");
    let second = h.store_started_chat(SECOND, "two");
    h.attach_host(first);
    h.mutator.chats[first].shared.pending_prepared_chat = Some(prepared_chat_consent_projection(
        "request".to_owned(),
        ChatAgent::chosen(AgentModel::CodexSol),
        "request",
        2_000,
    ));
    h.settle_attention();
    h.focus();
    h.mutator.select_chat(first);
    h.draw();
    assert!(h.mutator.modal_consent_open());
    h.ctrl_key(Keysym::n);
    assert!(h.mutator.picker.is_none());
    alt(&mut h, Keysym::a);
    assert_eq!(h.mutator.active_chat, Some(second));

    h.mutator.chats[second].chat.status = ChatStatus::Streaming;
    h.attach_host(second);
    h.mutator.chats[second].chat.status = ChatStatus::Streaming;
    h.mutator.press_archive_control(second);
    h.settle_filesystem();
    assert!(h.mutator.window_question.is_some());
    alt(&mut h, Keysym::a);
    assert_eq!(h.mutator.active_chat, Some(second));
    assert!(h.mutator.window_question.is_some());
}

#[test]
fn shift_tab_walks_the_settings_pages_backwards() {
    seeddesk_test_seal::seal_test!();
    let mut h = HeadlessMutator::open();
    h.focus();
    h.ctrl_key(Keysym::comma);
    h.settle_filesystem();
    let mut forwards = vec![h.mutator.settings.page];
    for _ in 0..5 {
        h.press_key(Keysym::Tab, None);
        h.settle_filesystem();
        forwards.push(h.mutator.settings.page);
    }
    assert_eq!(forwards.first(), forwards.last(), "Tab goes round");
    let mut backwards = vec![h.mutator.settings.page];
    for by_modifier in [false, true, false, true, false] {
        if by_modifier {
            h.shortcut_with(
                Keysym::Tab,
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
            );
        } else {
            h.press_key(Keysym::ISO_Left_Tab, None);
        }
        h.settle_filesystem();
        backwards.push(h.mutator.settings.page);
    }
    backwards.reverse();
    assert_eq!(backwards, forwards);
}

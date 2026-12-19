//! Handler coverage relocated from the ordinary VM conversations. Real keymap,
//! presentation, provider transport and archive retirement stay in the guest.
use super::*;
use crate::frontend::headless::HeadlessMutator;

fn shortcut(window: &mut HeadlessMutator, key: Keysym) {
    window.hold_modifiers(Modifiers {
        ctrl: true,
        ..Modifiers::default()
    });
    window.press_key(key, None);
    window.hold_modifiers(Modifiers::default());
}

#[test]
fn new_app_create_refuses_empty_fields_without_creating_a_chat() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut window = HeadlessMutator::open_in(temporary, repository);
    window.focus();
    window.click_area(new_app_button_area(window.mutator.sidebar_width));
    let form = window.mutator.picker_layout().form.unwrap();
    for (title, description, error) in [
        (
            "",
            "",
            "Give the app a title; it names its directory under apps/.",
        ),
        (
            "   ",
            "A timer",
            "Give the app a title; it names its directory under apps/.",
        ),
        (
            "Focus timer",
            "  ",
            "Describe the app; the description is what the new chat is asked to build.",
        ),
        (
            "!!!",
            "A timer",
            "That title leaves no directory name under apps/; write it with letters or digits.",
        ),
    ] {
        for (area, text) in [(form.title, title), (form.description, description)] {
            window.click_area(area);
            shortcut(&mut window, Keysym::a);
            window.press_key(Keysym::BackSpace, None);
            if !text.is_empty() {
                window.press_key(Keysym::a, Some(text));
            }
        }
        window.click_area(form.create);
        let current = window.mutator.new_app.as_ref().unwrap();
        assert_eq!(current.error.as_deref(), Some(error));
        assert_eq!(current.title.text(), title);
        assert_eq!(current.description.text(), description);
        assert!(window.mutator.chats.is_empty());
        assert!(window.host_request().is_none());
    }
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.new_app.is_none());
    assert!(window.mutator.picker.is_none());
    assert!(window.mutator.chats.is_empty());
    window.click_area(new_app_button_area(window.mutator.sidebar_width));
    assert!(window
        .mutator
        .new_app
        .as_ref()
        .unwrap()
        .title
        .text()
        .is_empty());
    assert!(window
        .mutator
        .new_app
        .as_ref()
        .unwrap()
        .description
        .text()
        .is_empty());
}

#[test]
fn new_app_checkbox_controls_the_durable_prepared_opening() {
    seeddesk_test_seal::seal_test!();
    for interactive in [true, false] {
        let (temporary, repository) = test_repository_with_providers();
        let mut window = HeadlessMutator::open_in(temporary, repository);
        window.focus();
        window.click_area(new_app_button_area(window.mutator.sidebar_width));
        let form = window.mutator.picker_layout().form.unwrap();
        assert!(window.mutator.new_app.as_ref().unwrap().interactive);
        window.press_key(Keysym::a, Some("Focus timer"));
        window.press_key(Keysym::Tab, None);
        window.press_key(Keysym::a, Some("Count down\nand ring once."));
        if !interactive {
            window.click_area(form.interactive);
        }
        assert_eq!(
            window.mutator.new_app.as_ref().unwrap().interactive,
            interactive
        );
        window.click_area(form.create);
        window.settle_filesystem();
        assert!(window.mutator.picker.is_none());
        assert!(window.mutator.new_app.is_none());
        assert_eq!(window.mutator.chats.len(), 1);
        let entry = &window.mutator.chats[0];
        assert_eq!(entry.chat.prepared_to_send().len(), 1);
        let opening = &entry.chat.prepared_to_send()[0];
        assert!(opening.contains("`apps/focus-timer/`"));
        assert!(opening.contains("Title: Focus timer"));
        assert!(opening.contains("Description:\nCount down\nand ring once."));
        assert_eq!(opening.contains("Ask about anything"), interactive);
        assert_eq!(
            opening.contains("Do not ask any questions in this run"),
            !interactive
        );
        let loaded = open_chat_log(&window.mutator.chat_store.log_path(entry.identity()))
            .unwrap()
            .unwrap();
        let restored = shared_entry_from_log(&window.mutator.chat_store, loaded);
        assert_eq!(
            restored.chat.prepared_to_send(),
            entry.chat.prepared_to_send()
        );
        assert!(
            window.host_request().is_none(),
            "Create prepares the opening for review"
        );
    }
}

fn row_point(window: &HeadlessMutator, row: usize) -> (f64, f64) {
    (
        f64::from(window.mutator.sidebar_width / 2),
        f64::from(
            chat_list_row_top(
                row,
                window.mutator.sidebar_first_visible,
                window.mutator.settings.maintainer_mode,
            ) + chat_row_height() / 2,
        ),
    )
}

#[test]
fn chat_menu_duplicate_cancels_and_attention_actions_write_the_store() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut window = HeadlessMutator::open_in(temporary, repository);
    let identity = "00000000000000000000000000000121";
    let chat = window.store_chat(identity);
    window.mutator.select_chat(chat);
    window.focus();
    for excused in [false, true, false] {
        window.secondary_click(row_point(&window, 0));
        let menu = window.mutator.chat_menu.as_ref().unwrap();
        let layout = chat_menu_layout(menu, window.mutator.width, window.mutator.height);
        let items = &layout.items;
        assert!(items
            .iter()
            .any(|(item, _)| *item == ChatMenuItem::Duplicate));
        assert!(items.iter().any(|(item, _)| *item == ChatMenuItem::ToMixed));
        for source in [MergeSource::Canonical, MergeSource::Integration] {
            assert!(items
                .iter()
                .any(|(item, _)| *item == ChatMenuItem::Merge(source)));
        }
        let (offered, withheld) = if excused {
            (ChatMenuItem::Count, ChatMenuItem::Excuse)
        } else {
            (ChatMenuItem::Excuse, ChatMenuItem::Count)
        };
        assert!(items.iter().any(|(item, _)| *item == offered));
        assert!(!items.iter().any(|(item, _)| *item == withheld));
        for pair in items.windows(2) {
            assert_eq!(pair[0].1.x, pair[1].1.x);
            assert!(pair[0].1.y + pair[0].1.height <= pair[1].1.y);
        }
        assert!(items
            .iter()
            .all(|(_, area)| area.width > 0 && area.height > 0));
        window.click_area(layout.area_of(offered).unwrap());
        if !excused {
            let menu = window
                .mutator
                .chat_menu
                .as_ref()
                .expect("the menu stays open while the reader chooses a length");
            assert!(menu.lengths_open);
            assert!(window.mutator.chats[chat].chat.excuse.is_none());
            let forever = chat_menu_layout(menu, window.mutator.width, window.mutator.height)
                .area_of(ChatMenuItem::ExcuseFor(crate::ExcuseLength::Forever))
                .unwrap();
            window.click_area(forever);
        }
        window.settle_filesystem();
        assert!(window.mutator.chat_menu.is_none());
        let expected = (!excused).then_some(ChatExcuse::Forever);
        assert_eq!(window.mutator.chats[chat].chat.excuse, expected);
        assert_eq!(
            window.mutator.chat_store.read_chat_excuse(identity),
            expected
        );
    }
    window.secondary_click(row_point(&window, 0));
    let menu = window.mutator.chat_menu.as_ref().unwrap();
    let area = chat_menu_layout(menu, window.mutator.width, window.mutator.height)
        .items
        .into_iter()
        .find(|(item, _)| *item == ChatMenuItem::Duplicate)
        .unwrap()
        .1;
    window.click_area(area);
    assert!(window.mutator.picker.is_some());
    assert_eq!(window.mutator.duplicate_source.as_deref(), Some(identity));
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.picker.is_none());
    assert!(window.mutator.duplicate_source.is_none());
    assert_eq!(window.mutator.chats.len(), 1);
    assert!(window.host_request().is_none());
    window.secondary_click(row_point(&window, 0));
    window.click(row_point(&window, 0));
    assert!(window.mutator.chat_menu.is_none());
}

/// Pointing at **Stop counting for…** opens its lengths, and a timed
/// excuse runs out by itself: the chat counts again the moment its length
/// has passed, in the window and in the store every other window reads.
#[test]
fn a_timed_excuse_counts_the_chat_again_when_it_runs_out() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut window = HeadlessMutator::open_in(temporary, repository);
    let identity = "00000000000000000000000000000123";
    let chat = window.store_chat(identity);
    window.mutator.select_chat(chat);
    window.focus();
    window.secondary_click(row_point(&window, 0));
    let (width, height) = (window.mutator.width, window.mutator.height);
    let row = chat_menu_layout(window.mutator.chat_menu.as_ref().unwrap(), width, height)
        .area_of(ChatMenuItem::Excuse)
        .unwrap();
    window.point_at((
        f64::from(row.x + row.width / 2),
        f64::from(row.y + row.height / 2),
    ));
    let menu = window.mutator.chat_menu.as_ref().unwrap();
    assert!(menu.lengths_open, "pointing at the row opens its lengths");
    let one_minute = chat_menu_layout(menu, width, height)
        .area_of(ChatMenuItem::ExcuseFor(crate::ExcuseLength::OneMinute))
        .unwrap();
    let now = seeddesk_core::clock::wall_since_epoch();
    window.click_area(one_minute);
    window.settle_filesystem();
    assert!(window.mutator.chat_menu.is_none());
    let excuse = Some(ChatExcuse::Until((now + Duration::from_secs(60)).as_secs()));
    assert_eq!(window.mutator.chats[chat].chat.excuse, excuse);
    assert_eq!(window.mutator.chat_store.read_chat_excuse(identity), excuse);

    window.advance(Duration::from_secs(59));
    window.mutator.poll_shared_chats();
    assert_eq!(
        window.mutator.chats[chat].chat.excuse, excuse,
        "a minute has not passed yet"
    );
    window.advance(Duration::from_secs(1));
    window.mutator.poll_shared_chats();
    assert_eq!(window.mutator.chats[chat].chat.excuse, None);
    assert_eq!(
        window.mutator.chat_store.read_chat_excuse(identity),
        None,
        "and every other window reads it run out too"
    );
    window.secondary_click(row_point(&window, 0));
    assert!(
        window
            .mutator
            .chat_menu
            .as_ref()
            .unwrap()
            .items
            .contains(&ChatMenuItem::Excuse),
        "the menu offers the excuse again rather than the way back"
    );
}

#[test]
fn message_caret_word_and_end_navigation_edit_the_real_draft() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chat = window.store_chat("00000000000000000000000000000122");
    window.mutator.select_chat(chat);
    window.focus();
    window.press_key(Keysym::a, Some("aaaaaaaaaaaaaaaaaaaa"));
    for _ in 0..3 {
        window.press_key(Keysym::Left, None);
    }
    assert_eq!(window.mutator.chats[chat].chat.input.caret(), 17);
    shortcut(&mut window, Keysym::Left);
    assert_eq!(window.mutator.chats[chat].chat.input.caret(), 0);
    window.press_key(Keysym::b, Some("b"));
    assert_eq!(
        window.mutator.chats[chat].chat.input.text(),
        "baaaaaaaaaaaaaaaaaaaa"
    );
    window.press_key(Keysym::End, None);
    assert_eq!(window.mutator.chats[chat].chat.input.caret(), 21);
    for _ in 0..21 {
        window.press_key(Keysym::BackSpace, None);
    }
    assert!(window.mutator.chats[chat].chat.input.text().is_empty());
    assert_eq!(window.mutator.chats[chat].chat.input.caret(), 0);
    assert!(window.host_request().is_none());
}

#[test]
fn archive_filter_handlers_keep_only_retained_workspaces_and_restore_the_roster() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let working = window.store_chat("00000000000000000000000000000140");
    let reclaimed = window.store_chat("00000000000000000000000000000141");
    let retained = window.store_chat("00000000000000000000000000000142");
    // Seed the roster with the archive and filesystem observations the host
    // supplies. The filter and navigation below enter through real controls.
    for index in [reclaimed, retained] {
        window.mutator.chats[index].chat.archived = true;
        window.mutator.chats[index].shared.workspace_present = index == retained;
    }
    window.mutator.select_chat(working);
    window.focus();
    let toggle = archive_view_toggle_area(
        window.mutator.sidebar_width,
        window.mutator.height,
        true,
        window.mutator.settings.maintainer_mode,
    );
    let filter = archive_workspace_filter_area(
        window.mutator.sidebar_width,
        window.mutator.height,
        window.mutator.settings.maintainer_mode,
    );
    window.click_area(toggle);
    assert!(window.mutator.archive_open);
    assert_eq!(window.mutator.visible_chats(), vec![reclaimed, retained]);
    window.click_area(filter);
    assert!(window.mutator.archive_workspaces_only);
    assert_eq!(window.mutator.visible_chats(), vec![retained]);
    window.click(row_point(&window, 0));
    assert_eq!(
        window.mutator.active_chat,
        Some(retained),
        "filtered rows keep their identity"
    );
    window.click_area(filter);
    assert!(!window.mutator.archive_workspaces_only);
    assert_eq!(window.mutator.visible_chats(), vec![reclaimed, retained]);
    window.click_area(filter);
    window.click_area(toggle);
    assert!(!window.mutator.archive_open);
    assert_eq!(
        window.mutator.visible_chats(),
        vec![working],
        "archive filter cannot hide working chats"
    );
    assert_eq!(
        window.mutator.active_chat,
        Some(retained),
        "changing lists preserves the conversation"
    );
    window.click_area(toggle);
    assert_eq!(window.mutator.visible_chats(), vec![retained]);
    window.mutator.chats[retained].shared.workspace_present = false;
    assert!(
        window.mutator.visible_chats().is_empty(),
        "cleanup removes the last retained workspace"
    );
    window.click_area(filter);
    assert_eq!(window.mutator.visible_chats(), vec![reclaimed, retained]);
}

fn transcript(window: &HeadlessMutator) -> Arc<TranscriptLayout> {
    layout_transcript(
        &window.mutator.font,
        &window.mutator.active_entry().unwrap().chat,
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        window.mutator.question_transcript_height(),
        window.mutator.transcript_top(),
        false,
        None,
        window.mutator.field_rows(),
        window.mutator.scale,
    )
}

fn activity_toggle(window: &HeadlessMutator, layout: &TranscriptLayout) -> Area {
    let chat = &window.mutator.active_entry().unwrap().chat;
    let controls = layout
        .visible_blocks(layout.offset_from_end(chat.scroll))
        .filter_map(|(index, y)| {
            layout.blocks.get(index).and_then(|block| {
                block.activity_after.as_ref().map(|_| {
                    provider_activity_toggle_area(
                        window.mutator.sidebar_width,
                        window.mutator.width as i32,
                        y + block.block_height,
                    )
                })
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        controls.len(),
        1,
        "one Show/Hide control for the chronological run"
    );
    controls[0]
}

#[test]
fn provider_activity_pointer_toggle_keeps_the_reading_position_and_scrolls_with_messages() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let index = window.store_chat("00000000000000000000000000000143");
    window.mutator.select_chat(index);
    window.focus();
    let chat = &mut window.mutator.chats[index].chat;
    chat.messages = [
        (
            Speaker::User,
            "Check this part of the conversation.\n".repeat(40),
        ),
        (Speaker::Agent, "Before the calls".into()),
        (Speaker::Agent, "After the calls".into()),
    ]
    .into_iter()
    .map(|(speaker, text)| ChatMessage {
        speaker,
        text,
        item_id: None,
        model: None,
        at_unix_ms: None,
    })
    .collect();
    for call in 0..44 {
        let mut event = ActivityEvent {
            model: AgentModel::CodexSol,
            backend: RecordedBackend::Codex,
            turn: 1,
            call: format!("call-{call}"),
            status: ActivityStatus::Started,
            category: Some(ActivityCategory::Shell),
            tool: Some("shell".into()),
            summary: Some("Checking".into()),
            command: Some("printf 'kept command'".into()),
            command_truncated: false,
            commentary: None,
            target: None,
            result_bytes: None,
            after_transcript_ordinal: Some(2),
            at_unix_ms: call,
        };
        assert!(chat.activity.apply(&event));
        event.status = ActivityStatus::Completed;
        event.after_transcript_ordinal = None;
        assert!(chat.activity.apply(&event));
    }
    window.draw();
    let collapsed = transcript(&window);
    assert!(
        collapsed.maximum_scroll() > 0,
        "the VM starts with a scrolling conversation"
    );
    assert!(collapsed.blocks[0].activity_after.is_none());
    assert!(collapsed.blocks[1].activity_after.is_some());
    assert!(collapsed.blocks[2].activity_after.is_none());
    assert!(collapsed.provider_activity.is_none());
    let toggle = activity_toggle(&window, &collapsed);
    window.click_area(toggle);
    window.draw();
    let expanded = transcript(&window);
    let block = expanded.blocks[1].activity_after.as_ref().unwrap();
    assert!(block.expanded, "the pointer reached the activity handler");
    assert_eq!(block.retained, 44);
    assert!(expanded.total_height > collapsed.total_height);
    assert_eq!(
        activity_toggle(&window, &expanded).y,
        toggle.y,
        "expansion keeps the reader at the toggle"
    );
    let before = expanded.offset_from_top(window.mutator.chats[index].chat.scroll);
    window.press_key(Keysym::Page_Down, None);
    let scrolled = transcript(&window);
    assert!(scrolled.offset_from_top(window.mutator.chats[index].chat.scroll) > before);
    window.press_key(Keysym::Page_Up, None);
    let top = transcript(&window);
    window.click_area(activity_toggle(&window, &top));
    assert!(
        !transcript(&window).blocks[1]
            .activity_after
            .as_ref()
            .unwrap()
            .expanded
    );
    assert_eq!(transcript(&window).total_height, collapsed.total_height);
}

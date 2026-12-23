//! The panel Ctrl+Shift+F opens, driven through the real window: it searches
//! every chat the store keeps, archived ones included, and opens a result
//! with the chat's own find bar standing on the match.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::{ChatSearchAction, ChatSearchScope};

const DAY_MS: u64 = 86_400_000;

fn identity(number: u8) -> String {
    format!("{number:032x}")
}

fn said(item: &str, text: &str, at: u64) -> TranscriptRecord {
    test_user_record(Some(item), text, Some(at))
}

fn answered(item: &str, text: &str, at: u64) -> TranscriptRecord {
    test_final_record(item, text, Some(at))
}

fn record_chat(
    headless: &mut HeadlessMutator,
    number: u8,
    records: &[TranscriptRecord],
    archived: bool,
) -> usize {
    let identity = identity(number);
    let store = &headless.mutator.chat_store;
    let mut recorder = store
        .create_recorder(&test_created_record(&identity, now_unix_ms()))
        .expect("record the test chat");
    for record in records {
        recorder.record(record).expect("record a message");
    }
    drop(recorder);
    if archived {
        store
            .write_chat_archived(&identity, true)
            .expect("archive the test chat");
    }
    let loaded = open_chat_log(&store.log_path(&identity))
        .expect("read the test chat back")
        .expect("the test chat was recorded");
    let entry = shared_entry_from_log(store, loaded);
    assert!(headless.mutator.adopt_discovered_chat(&identity, entry));
    headless.chat_index_of(&identity)
}

fn search_all_chats(headless: &mut HeadlessMutator) {
    headless.ctrl_shift_key(Keysym::F, true);
}

fn listed(headless: &HeadlessMutator) -> Vec<String> {
    let panel = headless
        .mutator
        .chat_search
        .as_ref()
        .expect("the search panel is open");
    panel
        .listed
        .iter()
        .map(|entry| panel.hits[entry.hit].identity.clone())
        .collect()
}

#[test]
fn a_wide_sidebar_resized_narrow_keeps_every_search_filter_and_field_pressable() {
    seeddesk_test_seal::seal_test!();
    let _restore = crate::frontend::headless::RestoreAppearance::with_text_size(
        seeddesk_ui::appearance::TextSize::LARGEST,
    );
    let mut window = HeadlessMutator::open();
    window.focus();
    window.resize(1400, 900);
    for number in 1..=16 {
        record_chat(
            &mut window,
            number,
            &[said(
                "scrollable-result",
                "reachable query in the retained history",
                now_unix_ms(),
            )],
            false,
        );
    }
    window.mutator.preferred_sidebar_width = 500;
    window.mutator.sidebar_width = 500;
    search_all_chats(&mut window);
    window.resize(640, 480);
    assert_eq!(window.mutator.preferred_sidebar_width, 500);
    assert_eq!(window.mutator.sidebar_width, 280);
    window.mutator.finish_chat_search();
    assert!(window.mutator.content_viewport().is_some());
    let wanted = ChatSearchScope::ALL
        .map(ChatSearchAction::Scope)
        .into_iter()
        .chain([ChatSearchAction::Order, ChatSearchAction::Field])
        .map(ClickTarget::ChatSearch)
        .collect::<Vec<_>>();
    window.press_key(Keysym::F6, None);
    let mut seen = Vec::new();
    let count = window.mutator.ring_controls().len();
    assert!(count <= 128);
    for _ in 0..=count {
        if let Some(control) = window
            .mutator
            .key_ring
            .as_ref()
            .and_then(|ring| ring.control.as_ref())
        {
            if wanted.contains(&control.target) {
                assert!(window
                    .mutator
                    .content_viewport()
                    .unwrap()
                    .whole(control.area));
                assert_eq!(
                    window.mutator.resolve_click_target(middle(control.area)),
                    Some(control.target)
                );
                seen.push(control.target);
            }
        }
        window.press_key(Keysym::Tab, None);
    }
    assert!(wanted.iter().all(|target| seen.contains(target)));
    window.press_key(Keysym::Escape, None);
    for action in ChatSearchScope::ALL
        .map(ChatSearchAction::Scope)
        .into_iter()
        .chain([ChatSearchAction::Order, ChatSearchAction::Field])
    {
        let target = ClickTarget::ChatSearch(action);
        window.mutator.reveal_content_surface_control(target);
        window.draw();
        window.advance(Duration::from_millis(500));
        window.mutator.advance_question_presentation();
        let area = window
            .mutator
            .widget_target_geometry(target, (0.0, 0.0), 640, 480)
            .2;
        assert!(area.x >= 280 && area.x + area.width <= 640);
        assert!(
            area.y >= 0 && area.y + area.height <= 480,
            "{action:?}: {area:?}, content={:?}, top={}",
            window.mutator.content_viewport(),
            window.mutator.content_top()
        );
        assert_eq!(
            window.mutator.resolve_click_target(middle(area)),
            Some(target)
        );
        let order_before = window.mutator.chat_search.as_ref().unwrap().order;
        window.click(middle(area));
        let panel = window.mutator.chat_search.as_ref().unwrap();
        match action {
            ChatSearchAction::Scope(scope) => assert_eq!(panel.scope, scope),
            ChatSearchAction::Order => assert_eq!(panel.order, order_before.next()),
            ChatSearchAction::Field => {
                window.type_text("reachable query");
                assert_eq!(
                    window.mutator.chat_search.as_ref().unwrap().query.text(),
                    "reachable query"
                );
            }
            _ => unreachable!(),
        }
    }
    let target = ClickTarget::ChatSearch(ChatSearchAction::Scope(ChatSearchScope::Every));
    window.mutator.reveal_content_surface_control(target);
    window.draw();
    let area = window
        .mutator
        .widget_target_geometry(target, (0.0, 0.0), 640, 480)
        .2;
    assert_eq!(
        window.mutator.resolve_click_target(middle(area)),
        Some(target)
    );
    window.click(middle(area));
    window.mutator.finish_chat_search();
    assert_eq!(window.mutator.chat_search.as_ref().unwrap().hits.len(), 16);
    let current = window.mutator.content_viewport().unwrap();
    let raw_top = window.mutator.content_top() - current.origin;
    let minimum = crate::chat_search_minimum_height(280, 620);
    // Leave the first result visible at offset zero while the surface still
    // has scroll room. The inner wheel must not consume that outer room.
    let height = (raw_top + minimum - 1) as u32;
    window.resize(640, height);
    window.mutator.content_surface_scroll = 0;
    window.mutator.chat_search.as_mut().unwrap().scroll = 0;
    let before = window.mutator.content_surface_scroll;
    let list_before = window.mutator.chat_search.as_ref().unwrap().scroll;
    let list = window.mutator.chat_search_layout().unwrap().list;
    assert!(list.height >= 3 * seeddesk_ui::appearance::metric(26));
    assert!(window.mutator.chat_search_layout().unwrap().max_scroll > 0);
    let position = (f64::from(list.x + 10), f64::from(list.y + 1));
    let surface = window.mutator.content_viewport().unwrap();
    assert!(surface.viewport.contains(position.0, position.1));
    assert!(surface.scrollbar.total > surface.scrollbar.visible && surface.scrollbar.offset == 0);
    window.wheel(position, 1);
    assert!(window.mutator.chat_search.as_ref().unwrap().scroll > list_before);
    assert_eq!(
        window.mutator.content_surface_scroll, before,
        "a wheel over the result list consumes no available outer-surface scroll"
    );
    window.resize(1400, 1000);
    assert_eq!(window.mutator.sidebar_width, 500);
    assert!(
        window.mutator.content_viewport().is_none(),
        "the fitting header, search bands and three rows keep their pinned geometry"
    );
}

fn record_tool(headless: &mut HeadlessMutator, index: usize, command: &str) {
    let identity = headless.mutator.chats[index].identity().to_owned();
    let (mut recorder, _) = headless
        .mutator
        .chat_store
        .open_or_create_activity_recorder(&identity)
        .unwrap();
    recorder
        .record(&crate::ActivityEvent {
            model: AgentModel::CodexSol,
            backend: crate::RecordedBackend::Codex,
            turn: 1,
            call: "a".repeat(32),
            status: crate::ActivityStatus::Started,
            category: Some(crate::ActivityCategory::Shell),
            tool: Some("shell".to_owned()),
            summary: Some("Running a shell command".to_owned()),
            command: Some(command.to_owned()),
            command_truncated: false,
            commentary: None,
            target: None,
            result_bytes: None,
            after_transcript_ordinal: Some(1),
            at_unix_ms: now_unix_ms(),
        })
        .unwrap();
    let entry = &mut headless.mutator.chats[index];
    crate::frontend::chat_catalog::tail_shared_chat(&mut entry.shared, &mut entry.chat);
}

#[test]
fn tool_text_can_be_found_selected_and_copied_through_the_window() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let index = record_chat(
        &mut headless,
        1,
        &[said("u1", "Check the source.", now_unix_ms())],
        false,
    );
    record_tool(
        &mut headless,
        index,
        "printf 'toolneedle ä'\nprintf 'second line'",
    );
    headless.mutator.select_chat(index);
    headless.focus();
    assert!(headless.mutator.chats[index]
        .chat
        .expanded_activity_blocks
        .is_empty());
    headless.ctrl_key(Keysym::f);
    headless.type_text("toolneedle");
    let find = headless.mutator.find.as_ref().unwrap();
    assert_eq!(find.matches.len(), 1, "Ctrl+F searches the tool's command");
    assert_eq!(
        headless.mutator.chats[index]
            .chat
            .expanded_activity_blocks
            .len(),
        1,
        "the matching collapsed run opens"
    );

    let mutator = &headless.mutator;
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
        .find(|line| line.line.text.contains("toolneedle"))
        .unwrap();
    let x = f64::from(line.left + line.line.runs[0].x);
    let y = f64::from(line.top + line.line.height / 2);
    let end = x + f64::from(text_width(&mutator.font, &line.line.text, line.line.size)) + 1.0;
    let expected = line.line.text.clone();
    drop(placed);
    drop(layout);
    headless.sweep((x, y), (end, y));
    assert!(!headless.mutator.chats[index]
        .chat
        .selection
        .unwrap()
        .is_empty());
    headless.ctrl_key(Keysym::c);
    assert_eq!(headless.copied_text().as_deref(), Some(expected.as_str()));
    headless.keep_frame("selected-tool-command");
}

#[test]
fn global_search_finds_archived_tool_text_and_opens_the_matching_run() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let found = record_chat(
        &mut headless,
        1,
        &[said("u1", "Check it.", now_unix_ms())],
        true,
    );
    record_tool(&mut headless, found, "printf archivedtoolneedle");
    let open = record_chat(
        &mut headless,
        2,
        &[said("u1", "Elsewhere.", now_unix_ms())],
        false,
    );
    headless.mutator.select_chat(open);
    headless.focus();
    search_all_chats(&mut headless);
    headless.type_text("archivedtoolneedle");
    headless.mutator.finish_chat_search();
    assert_eq!(listed(&headless), [identity(1)]);
    headless.press_key(Keysym::Return, None);
    assert_eq!(headless.mutator.active_chat, Some(found));
    // Reclaimed history is read on demand. Deliver its owned read before
    // observing the find jump, including the matching tool run.
    loop {
        headless.mutator.poll_transcript_restores();
        headless.mutator.poll_chat_search();
        let Some(read) = headless.history_read() else {
            break;
        };
        read.complete();
    }
    assert_eq!(headless.mutator.find.as_ref().unwrap().matches.len(), 1);
    assert_eq!(
        headless.mutator.chats[found]
            .chat
            .expanded_activity_blocks
            .len(),
        1
    );
}

#[test]
fn ctrl_shift_f_searches_every_chat_archived_ones_included() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let now = now_unix_ms();
    record_chat(
        &mut headless,
        1,
        &[
            said("u1", "The workshop leaks again.", now),
            answered("a1", "Sealing the Workshop now.", now + 1),
        ],
        false,
    );
    record_chat(
        &mut headless,
        2,
        &[said("u1", "An archived WORKSHOP question.", now - DAY_MS)],
        true,
    );
    let open = record_chat(&mut headless, 3, &[said("u1", "Nothing here.", now)], false);
    headless.mutator.select_chat(open);
    headless.focus();

    search_all_chats(&mut headless);
    assert!(
        headless.mutator.chat_search.is_some(),
        "Ctrl+Shift+F opens the panel"
    );
    assert!(headless.mutator.find.is_none());
    headless.type_text("workshop");
    headless.mutator.finish_chat_search();
    assert_eq!(
        listed(&headless),
        [identity(1), identity(2)],
        "both chats that said it are found, the newest first"
    );
    let panel = headless.mutator.chat_search.as_ref().unwrap();
    assert_eq!(panel.totals(), (3, 2, 1));
    assert!(panel.listed[1].archived);
    assert!(
        panel.timeline.days.iter().any(|day| day.archived > 0)
            && panel.timeline.days.iter().any(|day| day.working > 0),
        "the timeline counts both kinds of chat"
    );

    headless.press_key(Keysym::Tab, None);
    assert_eq!(
        headless.mutator.chat_search.as_ref().unwrap().scope,
        ChatSearchScope::Working
    );
    assert_eq!(listed(&headless), [identity(1)]);
    headless.press_key(Keysym::Tab, None);
    assert_eq!(listed(&headless), [identity(2)]);
    headless.press_key(Keysym::Tab, None);
    assert_eq!(listed(&headless).len(), 2);

    headless.press_key(Keysym::Escape, None);
    assert!(headless.mutator.chat_search.is_none());
    assert_eq!(headless.mutator.active_chat, Some(open));
    headless.ctrl_key(Keysym::f);
    assert!(
        headless.mutator.find.is_some() && headless.mutator.chat_search.is_none(),
        "Ctrl+F still searches the open chat alone"
    );

    // Ctrl+Shift+F over the find bar takes its query to every chat.
    headless.type_text("leaks");
    search_all_chats(&mut headless);
    assert!(headless.mutator.find.is_none());
    assert_eq!(
        headless
            .mutator
            .chat_search
            .as_ref()
            .map(|panel| panel.query.text().to_owned()),
        Some("leaks".to_owned())
    );
}

/// Opening a result opens its chat with the find bar already standing on
/// the match it quoted, not on the first match the chat holds.
#[test]
fn opening_a_result_stands_the_find_bar_on_its_match() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let now = now_unix_ms();
    let found = record_chat(
        &mut headless,
        1,
        &[
            said("u1", "the first needle", now),
            answered("a1", "an answer about something else", now + 1),
            said("u2", "the second needle", now + 2),
        ],
        false,
    );
    let open = record_chat(&mut headless, 2, &[said("u1", "elsewhere", now)], false);
    headless.mutator.select_chat(open);
    headless.focus();

    search_all_chats(&mut headless);
    headless.type_text("needle");
    headless.mutator.finish_chat_search();
    assert_eq!(listed(&headless), [identity(1)]);
    headless.press_key(Keysym::Down, None);
    headless.press_key(Keysym::Return, None);
    assert!(headless.mutator.chat_search.is_none());
    assert_eq!(headless.mutator.active_chat, Some(found));
    let find = headless
        .mutator
        .find
        .as_ref()
        .expect("the opened chat stands its find bar");
    assert_eq!(find.query.text(), "needle");
    assert_eq!(find.matches.len(), 2);
    assert_eq!(
        find.current(),
        Some(1),
        "the bar stands on the match the result quoted"
    );

    search_all_chats(&mut headless);
    headless.mutator.finish_chat_search();
    assert_eq!(
        headless
            .mutator
            .chat_search
            .as_ref()
            .map(|panel| panel.query.text().to_owned()),
        Some("needle".to_owned())
    );
    let layout = headless.mutator.chat_search_layout().unwrap();
    let quote = layout
        .area_of(ChatSearchAction::Snippet(0, 0))
        .expect("the first quote is drawn");
    headless.click(middle(quote));
    assert!(headless.mutator.chat_search.is_none());
    assert_eq!(headless.mutator.find.as_ref().unwrap().current(), Some(0));
}

#[test]
fn a_bar_of_the_timeline_narrows_the_list_to_its_days() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let now = now_unix_ms();
    record_chat(&mut headless, 1, &[said("u1", "kiwi today", now)], false);
    record_chat(
        &mut headless,
        2,
        &[said("u1", "kiwi ten days ago", now - 10 * DAY_MS)],
        false,
    );
    headless.focus();
    search_all_chats(&mut headless);
    headless.type_text("kiwi");
    headless.mutator.finish_chat_search();
    assert_eq!(listed(&headless).len(), 2);

    let layout = headless.mutator.chat_search_layout().unwrap();
    let (period, today, _) = *layout.bars.last().expect("the timeline has bars");
    headless.click(middle(today));
    headless.mutator.finish_chat_search();
    assert_eq!(
        headless.mutator.chat_search.as_ref().unwrap().period,
        Some(period)
    );
    assert_eq!(listed(&headless), [identity(1)]);
    assert_eq!(
        headless
            .mutator
            .chat_search
            .as_ref()
            .unwrap()
            .timeline
            .days
            .iter()
            .filter(|day| day.working > 0)
            .count(),
        2,
        "the timeline keeps showing every day while one is chosen"
    );

    headless.click(middle(today));
    headless.mutator.finish_chat_search();
    assert_eq!(headless.mutator.chat_search.as_ref().unwrap().period, None);
    assert_eq!(listed(&headless).len(), 2);
}

/// A card something is being written into keeps the chord from throwing it
/// away: over the New App form, Ctrl+Shift+F opens nothing.
#[test]
fn ctrl_shift_f_leaves_an_open_new_app_form_alone() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open_with_providers();
    headless.focus();
    headless.click_area(crate::new_app_button_area(headless.mutator.sidebar_width));
    headless.settle_filesystem();
    assert!(
        headless.mutator.new_app.is_some(),
        "the New App form is open"
    );
    search_all_chats(&mut headless);
    assert!(headless.mutator.chat_search.is_none());
    assert!(headless.mutator.new_app.is_some(), "the form is still open");
}

/// Any substring of a chat's worktree ID matches that chat (archived or working) ahead of content
/// matches while typing, before worker reads finish, and Enter opens it without a find bar.
#[test]
fn a_part_of_a_worktree_id_lists_its_chat_before_every_chat_that_says_it() {
    seeddesk_test_seal::seal_test!();
    const NAMED: &str = "fedcba98765432100123456789abcdef";
    let mut headless = HeadlessMutator::open();
    let now = now_unix_ms();
    let store = &headless.mutator.chat_store;
    let mut created = test_created_record(NAMED, now - 2 * DAY_MS);
    if let TranscriptRecord::Created { worktree, .. } = &mut created {
        *worktree = PathBuf::from(format!("/worktrees/chat-40702-{NAMED}"));
    }
    let mut recorder = store.create_recorder(&created).expect("record the chat");
    recorder
        .record(&said("u1", "Nothing of it here.", now - 2 * DAY_MS))
        .expect("record a message");
    drop(recorder);
    store
        .write_chat_archived(NAMED, true)
        .expect("archive the chat");
    let loaded = open_chat_log(&store.log_path(NAMED))
        .expect("read the chat back")
        .expect("the chat was recorded");
    let entry = shared_entry_from_log(store, loaded);
    assert!(headless.mutator.adopt_discovered_chat(NAMED, entry));
    record_chat(
        &mut headless,
        1,
        &[said(
            "u1",
            &format!("See chat-40702-{NAMED}, and again chat-40702-{NAMED}."),
            now,
        )],
        false,
    );
    let open = record_chat(&mut headless, 2, &[said("u1", "Elsewhere.", now)], false);
    headless.mutator.select_chat(open);
    headless.focus();

    for query in [
        "fedcba987",
        "6789ABCD",
        "40702",
        "2-fedc",
        " chat-40702-fedcba98765432100123456789abcdef ",
    ] {
        search_all_chats(&mut headless);
        headless.type_text(query);
        assert_eq!(
            listed(&headless).first().map(String::as_str),
            Some(NAMED),
            "{query:?} lists the chat before the worker has answered"
        );
        headless.mutator.finish_chat_search();
        let said_too = !query.starts_with(' ');
        let expected = if said_too {
            vec![NAMED.to_owned(), identity(1)]
        } else {
            vec![NAMED.to_owned()]
        };
        for _ in 0..2 {
            assert_eq!(listed(&headless), expected, "{query:?}");
            headless.mutator.act_on_chat_search(ChatSearchAction::Order);
        }
        let panel = headless.mutator.chat_search.as_ref().unwrap();
        assert_eq!(panel.highlighted_place(), Some((0, 0)));
        assert_eq!(panel.totals(), if said_too { (3, 2, 1) } else { (1, 1, 1) });
        headless.draw();
        headless.press_key(Keysym::Escape, None);
    }

    // What every worktree ID begins with names no chat.
    search_all_chats(&mut headless);
    headless.type_text("chat-");
    headless.mutator.finish_chat_search();
    assert_eq!(listed(&headless), [identity(1)]);

    search_all_chats(&mut headless);
    headless.type_text("fedcba987");
    headless.press_key(Keysym::Return, None);
    assert!(headless.mutator.chat_search.is_none());
    let active = headless.mutator.active_chat.expect("a chat is open");
    assert_eq!(headless.mutator.chats[active].identity(), NAMED);
    assert!(headless.mutator.find.is_none() && headless.mutator.find_jump.is_none());

    search_all_chats(&mut headless);
    headless.mutator.finish_chat_search();
    headless.press_key(Keysym::Down, None);
    headless.press_key(Keysym::Return, None);
    let active = headless.mutator.active_chat.expect("a chat is open");
    assert_eq!(headless.mutator.chats[active].identity(), identity(1));
}

/// A chat is found by its title before the worker has read anything, in either case and whatever
/// the conversation says, within the chosen scope and order.
#[test]
fn a_title_lists_its_chat_before_any_transcript_is_read() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let now = now_unix_ms();
    for (number, text, archived) in [
        (1, "Nothing of it here.", false),
        (2, "Nor here.", true),
        (3, "The harbour, the harbour and the harbour.", false),
    ] {
        record_chat(&mut headless, number, &[said("u1", text, now)], archived);
    }
    for (number, name) in [(1, "Über the HARBOUR"), (2, "Harbour lights"), (3, "Other")] {
        let chat = headless.chat_index_of(&identity(number));
        headless.mutator.chats[chat].chat.custom_name = Some(name.to_owned());
    }
    headless.focus();

    search_all_chats(&mut headless);
    headless.type_text("harbour");
    let mut found = listed(&headless);
    found.sort_unstable();
    assert_eq!(
        found,
        [identity(1), identity(2)],
        "no transcript is read yet"
    );
    let panel = headless.mutator.chat_search.as_ref().unwrap();
    for entry in &panel.listed {
        let mark = entry.titled.clone().expect("the title is marked");
        assert_eq!(entry.title[mark].to_lowercase(), "harbour");
    }

    headless.mutator.finish_chat_search();
    headless.mutator.act_on_chat_search(ChatSearchAction::Order);
    assert_eq!(listed(&headless)[0], identity(3), "it says it most often");
    let panel = headless.mutator.chat_search.as_ref().unwrap();
    assert_eq!(panel.totals(), (5, 3, 1));
    headless.draw();
    headless.keep_frame("everyday-search-title");

    headless
        .mutator
        .act_on_chat_search(ChatSearchAction::Scope(ChatSearchScope::Archived));
    assert_eq!(listed(&headless), [identity(2)]);
    headless.press_key(Keysym::Return, None);
    let active = headless.mutator.active_chat.expect("the chat is open");
    assert_eq!(headless.mutator.chats[active].identity(), identity(2));
    assert!(headless.mutator.find.is_none() && headless.mutator.find_jump.is_none());
}

use super::super::*;
use crate::tests_prelude::*;

#[test]
fn provider_activity_is_collapsed_by_default_and_expands_all_retained_rows() {
    let font = test_font();
    let mut chat = answered("I checked it.");
    for call in 0..44 {
        let event = ActivityEvent {
            model: AgentModel::CodexSol,
            backend: RecordedBackend::Codex,
            turn: 1,
            call: format!("call-{call}"),
            status: ActivityStatus::Started,
            category: Some(ActivityCategory::Inspect),
            tool: Some("inspect".to_owned()),
            summary: Some("Inspecting source".to_owned()),
            command: None,
            command_truncated: false,
            commentary: None,
            target: None,
            result_bytes: Some(20),
            after_transcript_ordinal: None,
            at_unix_ms: 1,
        };
        chat.activity.apply(&event);
    }

    let collapsed = transcript_of(&chat, &font);
    let block = collapsed.blocks[0].activity_after.as_ref().unwrap();
    assert!(!block.expanded);
    assert_eq!(block.retained, 44);
    assert_eq!(block.omitted, 0);
    assert_eq!(collapsed.provider_activity_index(), None);
    let collapsed_height = collapsed.total_height;
    let key = block.key;
    drop(collapsed);

    chat.toggle_provider_activity_block(key);
    let expanded = transcript_of(&chat, &font);
    let block = expanded.blocks[0].activity_after.as_ref().unwrap();
    assert!(block.expanded);
    assert_eq!(block.retained, 44);
    assert_eq!(block.omitted, 0);
    assert_eq!(
        expanded.total_height - collapsed_height,
        message_line_height() * 44,
        "every retained call extends the ordinary scrollable conversation"
    );
}

#[test]
fn expanded_activity_reuses_one_layout_and_visits_only_viewport_rows() {
    let font = test_font();
    let mut chat = answered("I ran the complete batch.");
    for call in 0..MAX_RETAINED_ACTIVITIES {
        chat.activity.apply(&ActivityEvent {
            model: AgentModel::CodexSol,
            backend: RecordedBackend::Codex,
            turn: 1,
            call: format!("call-{call}"),
            status: ActivityStatus::Started,
            category: Some(ActivityCategory::Shell),
            tool: Some("shell".to_owned()),
            summary: Some("Running a shell command".to_owned()),
            command: Some(format!("printf provider-activity-{call:03}")),
            command_truncated: false,
            commentary: None,
            target: None,
            result_bytes: Some(0),
            after_transcript_ordinal: Some(1),
            at_unix_ms: call as u64,
        });
    }
    chat.toggle_provider_activity_block(ProviderActivityBlockKey {
        after_transcript_ordinal: 1,
    });

    let first = transcript_of(&chat, &font);
    for _ in 0..20 {
        let layout = transcript_of(&chat, &font);
        assert!(Arc::ptr_eq(&first, &layout));
        let offset = layout.offset_from_end(chat.scroll);
        let _visible = layout.visible_blocks(offset).collect::<Vec<_>>();
        let _held = layout.held_at(layout.maximum_scroll() / 2);
        let _scrollbar = layout.scrollbar(INITIAL_WIDTH as i32, chat.scroll);
    }
    assert_eq!(
        chat.transcript_layout_cache.borrow().builds(),
        1,
        "paint, hit testing, scrolling, and inspection share one immutable projection"
    );

    let block = first.blocks[0].activity_after.as_ref().unwrap();
    assert_eq!(block.retained, MAX_RETAINED_ACTIVITIES);
    let lines = provider_activity_block_lines(block);
    let activity_top = content_top() - message_line_height() * 220;
    let visible = provider_activity_visible_lines(activity_top, content_top(), band().1, lines);
    let activities = block.activity_range_for_lines(visible.clone());
    let visible_line_count = usize::try_from(visible.end - visible.start).unwrap();
    assert!(activities.start > 0 && activities.end < MAX_RETAINED_ACTIVITIES);
    assert!(
        activities.len() <= visible_line_count.saturating_add(1),
        "the viewport selected {} of {} activities for {} visible lines",
        activities.len(),
        MAX_RETAINED_ACTIVITIES,
        visible_line_count
    );
}

#[test]
fn provider_activity_stays_between_the_messages_that_surrounded_it() {
    let font = test_font();
    let mut chat = Chat::new(crate::ChatAgent::chosen(AgentModel::CodexSol));
    chat.messages = vec![
        ChatMessage {
            speaker: Speaker::User,
            text: "Check it.".to_owned(),
            item_id: None,
            model: None,
            at_unix_ms: Some(1),
        },
        ChatMessage {
            speaker: Speaker::Agent,
            text: "I am checking now.".to_owned(),
            item_id: None,
            model: None,
            at_unix_ms: Some(2),
        },
        ChatMessage {
            speaker: Speaker::Agent,
            text: "The check passed.".to_owned(),
            item_id: None,
            model: None,
            at_unix_ms: Some(4),
        },
    ];
    for (call, after) in [("middle", 2), ("last", 3)] {
        chat.activity.apply(&ActivityEvent {
            model: AgentModel::CodexSol,
            backend: RecordedBackend::Codex,
            turn: 1,
            call: call.to_owned(),
            status: ActivityStatus::Started,
            category: Some(ActivityCategory::Test),
            tool: Some("test".to_owned()),
            summary: Some("Checking the work".to_owned()),
            command: Some("make test".to_owned()),
            command_truncated: false,
            commentary: None,
            target: None,
            result_bytes: None,
            after_transcript_ordinal: Some(after),
            at_unix_ms: after as u64,
        });
    }

    let layout = transcript_of(&chat, &font);
    assert!(layout.blocks[0].activity_after.is_none());
    assert_eq!(
        layout.blocks[1]
            .activity_after
            .as_ref()
            .map(|block| block.first),
        Some(0),
        "the first call follows the progress message, not the whole chat"
    );
    assert_eq!(
        layout.blocks[2]
            .activity_after
            .as_ref()
            .map(|block| block.first),
        Some(1),
        "the later call remains after the later answer"
    );
    assert!(layout.provider_activity.is_none());
}

#[test]
fn provider_activity_blocks_expand_independently() {
    let font = test_font();
    let mut chat = Chat::new(crate::ChatAgent::chosen(AgentModel::CodexSol));
    chat.messages = [
        (Speaker::User, "Check it."),
        (Speaker::Agent, "I am checking now."),
        (Speaker::Agent, "The check passed."),
    ]
    .into_iter()
    .map(|(speaker, text)| ChatMessage {
        speaker,
        text: text.to_owned(),
        item_id: None,
        model: None,
        at_unix_ms: None,
    })
    .collect();
    for (call, after) in [("middle", 2), ("last", 3)] {
        chat.activity.apply(&ActivityEvent {
            model: AgentModel::CodexSol,
            backend: RecordedBackend::Codex,
            turn: 1,
            call: call.to_owned(),
            status: ActivityStatus::Started,
            category: Some(ActivityCategory::Inspect),
            tool: Some("inspect".to_owned()),
            summary: Some("Inspecting source".to_owned()),
            command: None,
            command_truncated: false,
            commentary: None,
            target: None,
            result_bytes: None,
            after_transcript_ordinal: Some(after),
            at_unix_ms: after as u64,
        });
    }

    let collapsed = transcript_of(&chat, &font);
    let middle = collapsed.blocks[1].activity_after.as_ref().unwrap().key;
    let last = collapsed.blocks[2].activity_after.as_ref().unwrap().key;
    assert_ne!(middle, last);
    assert!(
        !collapsed.blocks[1]
            .activity_after
            .as_ref()
            .unwrap()
            .expanded
    );
    assert!(
        !collapsed.blocks[2]
            .activity_after
            .as_ref()
            .unwrap()
            .expanded
    );
    drop(collapsed);

    chat.toggle_provider_activity_block(middle);
    let one_expanded = transcript_of(&chat, &font);
    assert!(
        one_expanded.blocks[1]
            .activity_after
            .as_ref()
            .unwrap()
            .expanded
    );
    assert!(
        !one_expanded.blocks[2]
            .activity_after
            .as_ref()
            .unwrap()
            .expanded,
        "showing the earlier block must leave the later block collapsed"
    );
    drop(one_expanded);

    chat.toggle_provider_activity_block(last);
    chat.toggle_provider_activity_block(middle);
    let other_expanded = transcript_of(&chat, &font);
    assert!(
        !other_expanded.blocks[1]
            .activity_after
            .as_ref()
            .unwrap()
            .expanded,
        "hiding the earlier block must not hide a separately opened block"
    );
    assert!(
        other_expanded.blocks[2]
            .activity_after
            .as_ref()
            .unwrap()
            .expanded
    );
}

#[test]
fn activity_from_an_older_journal_uses_its_timestamp_to_leave_the_footer() {
    let font = test_font();
    let mut chat = Chat::new(crate::ChatAgent::chosen(AgentModel::CodexSol));
    chat.messages = [
        (Speaker::User, "Check it.", 10),
        (Speaker::Agent, "I am checking now.", 20),
        (Speaker::Agent, "The check passed.", 40),
    ]
    .into_iter()
    .map(|(speaker, text, at_unix_ms)| ChatMessage {
        speaker,
        text: text.to_owned(),
        item_id: None,
        model: None,
        at_unix_ms: Some(at_unix_ms),
    })
    .collect();
    chat.activity.apply(&ActivityEvent {
        model: AgentModel::CodexSol,
        backend: RecordedBackend::Codex,
        turn: 1,
        call: "legacy".to_owned(),
        status: ActivityStatus::Started,
        category: Some(ActivityCategory::Inspect),
        tool: Some("inspect".to_owned()),
        summary: Some("Inspecting source".to_owned()),
        command: None,
        command_truncated: false,
        commentary: None,
        target: None,
        result_bytes: None,
        after_transcript_ordinal: None,
        at_unix_ms: 30,
    });

    let layout = transcript_of(&chat, &font);
    assert!(layout.blocks[0].activity_after.is_none());
    assert!(layout.blocks[1].activity_after.is_some());
    assert!(layout.blocks[2].activity_after.is_none());
    assert!(layout.provider_activity.is_none());
}

#[test]
fn an_expanded_shell_command_wraps_without_losing_its_written_text() {
    let font = test_font();
    let mut chat = answered("I ran it.");
    let command = "printf 'two  spaces'\nprintf '\tkept' && make check";
    chat.activity.apply(&ActivityEvent {
        model: AgentModel::ClaudeOpus,
        backend: RecordedBackend::Claude,
        turn: 1,
        call: "command".to_owned(),
        status: ActivityStatus::Started,
        category: Some(ActivityCategory::Shell),
        tool: Some("shell".to_owned()),
        summary: Some("Running a shell command".to_owned()),
        command: Some(command.to_owned()),
        command_truncated: false,
        commentary: None,
        target: None,
        result_bytes: None,
        after_transcript_ordinal: Some(1),
        at_unix_ms: 2,
    });
    let key = provider_activity_block_key(&chat, 1);
    chat.toggle_provider_activity_block(key);

    let layout = layout_transcript(
        &font,
        &chat,
        DEFAULT_SIDEBAR_WIDTH,
        620,
        720,
        content_top(),
        false,
        None,
        1,
        1.0,
    );
    let activity = layout.blocks[0].activity_after.as_ref().unwrap();
    let lines = &activity.command_lines[0];
    assert!(lines.len() >= 2);
    assert_eq!(lines[0], "printf 'two  spaces'");
    assert_eq!(lines[1..].concat(), "printf '\tkept' && make check");
    assert_eq!(
        provider_activity_block_lines(activity),
        2 + i32::try_from(lines.len()).unwrap(),
        "the command's wrapped lines all contribute to transcript scrolling"
    );
}

#[test]
fn claude_subagent_commentary_is_only_visible_inside_expanded_activity() {
    let font = test_font();
    let mut chat = answered("The parent answer.");
    chat.record_provider_activity(
        AgentModel::ClaudeOpus,
        1,
        &json!({
            "type": "assistant", "parent_tool_use_id": "child",
            "message": {"content": [{"type": "text", "text": "A child progress report."}]}
        }),
    )
    .unwrap();
    let collapsed = transcript_of(&chat, &font);
    let block = collapsed.blocks[0].activity_after.as_ref().unwrap();
    assert!(!block.expanded);
    assert!(block.command_lines.is_empty());
    let key = block.key;
    drop(collapsed);
    chat.toggle_provider_activity_block(key);
    let expanded = transcript_of(&chat, &font);
    let block = expanded.blocks[0].activity_after.as_ref().unwrap();
    assert_eq!(
        block.command_lines,
        vec![vec!["A child progress report.".to_owned()]]
    );
    assert_eq!(chat.messages.len(), 1);
}

#[test]
fn activity_selection_preserves_written_commands_and_transcript_order() {
    let font = test_font();
    let command = "printf 'two  spaces ä' && printf 'a long line to wrap'\n\nprintf '\tkept'\n";
    for with_message in [false, true] {
        let mut chat = answered("Before the tool.");
        if !with_message {
            chat.messages.clear();
        }
        chat.activity.apply(&ActivityEvent {
            model: AgentModel::CodexSol,
            backend: RecordedBackend::Codex,
            turn: 1,
            call: "copy".to_owned(),
            status: ActivityStatus::Started,
            category: Some(ActivityCategory::Shell),
            tool: None,
            summary: None,
            command: Some(command.to_owned()),
            command_truncated: false,
            commentary: None,
            target: None,
            result_bytes: None,
            after_transcript_ordinal: Some(usize::from(with_message)),
            at_unix_ms: 2,
        });
        let key = provider_activity_block_key(&chat, usize::from(with_message));
        chat.toggle_provider_activity_block(key);
        if with_message {
            chat.messages.push(unsaid_message("After the tool."));
        }
        let layout = layout_transcript(
            &font,
            &chat,
            DEFAULT_SIDEBAR_WIDTH,
            550,
            720,
            content_top(),
            false,
            None,
            1,
            1.0,
        );
        let start = if with_message {
            layout.blocks[0].lines.len()
        } else {
            0
        };
        let activity = if with_message {
            layout.blocks[0].activity_after.as_ref()
        } else {
            layout.provider_activity.as_ref()
        }
        .unwrap();
        assert!(activity.command_lines[0].len() > 4, "the fixture wraps");
        let mut selection = LineSelection::begin(TextPosition {
            line: start + 1,
            byte: 0,
        });
        selection.drag_to(TextPosition {
            line: start + activity.text_lines.len() - 1,
            byte: activity.text_lines.last().unwrap().text.len(),
        });
        assert_eq!(
            try_selected_transcript_text(selection, &layout, usize::MAX).unwrap(),
            command
        );
        let mut find = TranscriptFind::new();
        find.query.try_insert_str("kept").unwrap();
        find.reconcile(&layout);
        assert_eq!(find.matches.len(), 1);
        let found = find.matches[0].line;
        assert!(layout.laid_out_line(found).is_some());
        let revealed = layout.revealing(chat.scroll, found);
        let placed = placed_transcript_lines(
            &layout,
            DEFAULT_SIDEBAR_WIDTH,
            550,
            layout.offset_from_end(revealed),
        );
        assert!(placed
            .iter()
            .any(|line| line.index == found && line.line.text.contains("kept")));
        if with_message {
            assert_eq!(layout.line_starts[1], start + activity.text_lines.len());
        }
    }
}

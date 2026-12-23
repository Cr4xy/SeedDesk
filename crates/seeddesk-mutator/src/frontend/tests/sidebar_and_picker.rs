use super::*;
use crate::frontend::auxiliary::web_address_request;
use crate::frontend::chat_interaction::linked_chat_selection;
use crate::frontend::pointer::{chat_drag_action, conversation_drop_area_contains};
use crate::frontend::tests::render_performance::{synthetic_chats, synthetic_mutator_view};
use std::os::unix::fs::MetadataExt;

fn observe_live_host(entry: &mut ChatEntry) {
    entry.shared.host_revision = 1;
    entry.shared.liveness = live_ready_liveness();
}

#[track_caller]
fn live_opening_entry(store: &ChatStore, identity: &str, text: &str, socket: &str) -> ChatEntry {
    let mut entry = record_opening_entry(store, identity, text);
    entry.shared.host = Some(test_host_descriptor(identity, socket, 4242));
    observe_live_host(&mut entry);
    entry.chat.status = ChatStatus::Ready;
    entry
}

#[track_caller]
fn live_mixed_opening_entry(
    store: &ChatStore,
    identity: &str,
    text: &str,
    socket: &str,
) -> ChatEntry {
    let mut recorder = store
        .create_recorder(&test_created_record_for_agent(
            identity,
            1,
            ChatAgent::Mixed,
        ))
        .unwrap();
    recorder
        .record(&test_user_record(Some("user:opening"), text, Some(2)))
        .unwrap();
    drop(recorder);
    let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
    let mut entry = shared_entry_from_log(store, loaded);
    entry.shared.host = Some(test_host_descriptor(identity, socket, 4242));
    observe_live_host(&mut entry);
    entry
}

fn test_sidebar_target(
    position: (f64, f64),
    chats: &[usize],
    archived: bool,
) -> Option<ClickTarget> {
    sidebar_target(
        position,
        DEFAULT_SIDEBAR_WIDTH,
        INITIAL_HEIGHT,
        0,
        chats,
        archived,
    )
}

fn paint_row_marks(
    canvas: &mut Canvas<'_>,
    top: i32,
    indicator: ChatLeadingIndicator,
    glyphs: &[ChatGlyph],
    background: Color,
) -> Vec<ChatRowPlaced> {
    render_chat_leading_indicator(canvas, 0, top, indicator, Color(80, 90, 100), background);
    let placed = chat_row_strip(
        &test_font(),
        SIDEBAR_PADDING + CHAT_ROW_TEXT_LEFT,
        DEFAULT_SIDEBAR_WIDTH - SIDEBAR_PADDING - CHAT_ROW_LINE_END_INSET,
        ("Sol", Color(1, 2, 3)),
        glyphs,
        &[],
    );
    for piece in &placed {
        if let Some(glyph) = piece.glyph() {
            glyph.paint(canvas, piece.x, top, background);
        }
    }
    placed
}

fn center_of(area: Area) -> (f64, f64) {
    (
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    )
}

fn color_points(pixels: &[u8], width: usize, color: Color) -> Vec<(i32, i32)> {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter_map(|(index, pixel)| {
            (*pixel == [color.2, color.1, color.0, 255])
                .then_some(((index % width) as i32, (index / width) as i32))
        })
        .collect()
}

fn points_extent(points: &[(i32, i32)]) -> (Option<i32>, Option<i32>, Option<i32>, Option<i32>) {
    (
        points.iter().map(|(x, _)| *x).min(),
        points.iter().map(|(x, _)| *x).max(),
        points.iter().map(|(_, y)| *y).min(),
        points.iter().map(|(_, y)| *y).max(),
    )
}

#[test]
fn sidebar_hit_testing_drags_filtering_links_and_archive_controls() {
    let sidebar = DEFAULT_SIDEBAR_WIDTH;
    let pressed = (80.0, 240.0);
    let conv = f64::from(sidebar) + 20.0;
    for (name, initial, pointer, expected) in [
        (
            "shaky click",
            ChatDragAction::Pending,
            (83.0, 243.0),
            ChatDragAction::Pending,
        ),
        (
            "vertical reorder",
            ChatDragAction::Pending,
            (84.0, 260.0),
            ChatDragAction::Reorder,
        ),
        (
            "drift right in sidebar",
            ChatDragAction::Pending,
            (120.0, 242.0),
            ChatDragAction::Reorder,
        ),
        (
            "drift left in sidebar",
            ChatDragAction::Pending,
            (60.0, 244.0),
            ChatDragAction::Reorder,
        ),
        (
            "drag into conversation",
            ChatDragAction::Pending,
            (conv, 245.0),
            ChatDragAction::Link,
        ),
        (
            "reorder then link",
            ChatDragAction::Reorder,
            (conv, 400.0),
            ChatDragAction::Link,
        ),
        (
            "link back to sidebar",
            ChatDragAction::Link,
            (120.0, 400.0),
            ChatDragAction::Reorder,
        ),
        (
            "sidebar right edge",
            ChatDragAction::Pending,
            (f64::from(sidebar - 1), 240.0),
            ChatDragAction::Reorder,
        ),
        (
            "content left edge",
            ChatDragAction::Pending,
            (f64::from(sidebar), 240.0),
            ChatDragAction::Link,
        ),
        (
            "carried back to origin",
            ChatDragAction::Reorder,
            (81.0, 241.0),
            ChatDragAction::Reorder,
        ),
        (
            "nan cancels",
            ChatDragAction::Link,
            (f64::NAN, 240.0),
            ChatDragAction::Cancelled,
        ),
        (
            "cancelled stays ended",
            ChatDragAction::Cancelled,
            (conv, 240.0),
            ChatDragAction::Cancelled,
        ),
    ] {
        assert_eq!(
            chat_drag_action(initial, pressed, pointer, sidebar),
            expected,
            "{name}"
        );
    }

    let hdr_h = f64::from(header_height(sidebar, INITIAL_WIDTH));
    assert!(conversation_drop_area_contains(
        (f64::from(sidebar), hdr_h),
        sidebar,
        INITIAL_WIDTH,
        INITIAL_HEIGHT
    ));
    for pos in [
        (f64::from(sidebar - 1), hdr_h),
        (f64::from(sidebar), hdr_h - 1.0),
        (f64::from(INITIAL_WIDTH), hdr_h),
        (f64::from(sidebar), f64::from(INITIAL_HEIGHT)),
        (f64::NAN, hdr_h),
    ] {
        assert!(!conversation_drop_area_contains(
            pos,
            sidebar,
            INITIAL_WIDTH,
            INITIAL_HEIGHT
        ));
    }

    let manager_btn = merge_manager_button_area(sidebar, INITIAL_HEIGHT, true);
    for (name, pos, expected) in [
        ("new chat", (40.0, 30.0), Some(ClickTarget::NewChat)),
        (
            "merge manager",
            (f64::from(manager_btn.x + 10), f64::from(manager_btn.y + 10)),
            Some(ClickTarget::MergeManager),
        ),
        (
            "first chat",
            (40.0, f64::from(chat_list_top(true) + 10)),
            Some(ClickTarget::Chat(0)),
        ),
        (
            "row gap",
            (40.0, f64::from(chat_list_top(true) + chat_row_height() + 1)),
            None,
        ),
        ("outside sidebar", (f64::from(sidebar + 1), 30.0), None),
        (
            "new chat center",
            (40.0, f64::from(NEW_CHAT_TOP + new_chat_height() / 2)),
            Some(ClickTarget::NewChat),
        ),
        (
            "new app center",
            (40.0, f64::from(new_app_top() + new_app_height() / 2)),
            Some(ClickTarget::NewApp),
        ),
        (
            "gap after new chat",
            (40.0, f64::from(NEW_CHAT_TOP + new_chat_height())),
            None,
        ),
        (
            "gap after new app",
            (40.0, f64::from(new_app_top() + new_app_height())),
            None,
        ),
    ] {
        assert_eq!(test_sidebar_click(pos, &[0, 1, 2]), expected, "{name}");
    }
    assert!(
        new_app_top() >= NEW_CHAT_TOP + new_chat_height()
            && chat_list_top(true) >= new_app_top() + new_app_height()
    );
    assert_eq!(
        test_click_target(
            (40.0, f64::from(chat_list_top(true) + 10)),
            4,
            &[0, 1, 2, 3, 4, 5, 6, 7],
            false,
            false,
            false
        ),
        Some(ClickTarget::Chat(4))
    );

    let states = [
        (false, false, true, 300, "working-newer"),
        (true, false, true, 300, "archived-newest"),
        (true, false, false, 100, "archived-b"),
        (false, false, false, 50, "working-older"),
        (true, false, true, 100, "archived-a"),
    ];
    assert_eq!(
        visible_chat_positions(states.into_iter(), false, false),
        vec![0, 3]
    );
    assert_eq!(
        visible_chat_positions(states.into_iter(), true, false),
        vec![4, 2, 1]
    );
    assert_eq!(
        visible_chat_positions(states.into_iter(), true, true),
        vec![4, 1]
    );
    assert!(visible_chat_positions(
        std::iter::empty::<(bool, bool, bool, u64, &str)>(),
        true,
        false
    )
    .is_empty());
    let deleting = [
        (false, true, true, 1, "working"),
        (true, true, true, 2, "archived"),
    ];
    assert!(visible_chat_positions(deleting.into_iter(), false, false).is_empty());
    assert!(visible_chat_positions(deleting.into_iter(), true, false).is_empty());
    assert_eq!(
        visible_chat_positions(
            [
                (false, false, false, 2, "working-b"),
                (false, false, true, 1, "working-a")
            ]
            .into_iter(),
            false,
            true
        ),
        vec![0, 1]
    );
    assert_eq!(
        test_sidebar_target(
            (
                40.0,
                f64::from(chat_list_top(true) + chat_row_height() + CHAT_ROW_GAP + 10)
            ),
            &[2, 5],
            false
        ),
        Some(ClickTarget::Chat(5))
    );
    assert_eq!(
        test_sidebar_target((40.0, f64::from(chat_list_top(true) + 10)), &[], true),
        None
    );

    let (working, archived, del_id) = (
        "11111111111111111111111111111111",
        "22222222222222222222222222222222",
        "33333333333333333333333333333333",
    );
    let catalog = [
        (working, false, false),
        (archived, true, false),
        (del_id, false, true),
    ];
    assert_eq!(linked_chat_selection(catalog, working), Some((0, false)));
    assert_eq!(linked_chat_selection(catalog, archived), Some((1, true)));
    assert_eq!(linked_chat_selection(catalog, del_id), None);
    assert_eq!(
        linked_chat_selection(catalog, "99999999999999999999999999999999"),
        None
    );
    assert_eq!(
        linked_chat_selection(
            [(archived, false, false), (archived, true, false)],
            archived
        ),
        None
    );

    let visible = [2, 5, 9];
    for (row, chat) in visible.into_iter().enumerate() {
        let y = chat_list_top(true)
            + i32::try_from(row).unwrap() * (chat_row_height() + CHAT_ROW_GAP)
            + chat_row_height() / 2;
        assert_eq!(
            test_sidebar_target((40.0, f64::from(y)), &visible, false),
            Some(ClickTarget::Chat(chat))
        );
    }

    let band_x = f64::from(sidebar - SIDEBAR_PADDING - CHAT_ROW_BUTTON_BAND);
    let row_y = f64::from(chat_list_top(true) + 10);
    assert_eq!(
        test_sidebar_target((band_x, row_y), &[0, 1], false),
        Some(ClickTarget::ArchiveChat(0))
    );
    assert_eq!(
        test_sidebar_target((band_x, row_y), &[3], true),
        Some(ClickTarget::UnarchiveChat(3))
    );
    assert_eq!(
        test_sidebar_target((band_x - 1.0, row_y), &[0, 1], false),
        Some(ClickTarget::Chat(0))
    );
    let drawn = chat_row_button_area(sidebar, chat_list_top(true));
    let band = chat_row_button_band(sidebar, chat_list_top(true));
    assert!(
        drawn.x >= band.x
            && drawn.x + drawn.width <= sidebar - SIDEBAR_PADDING
            && drawn.y >= chat_list_top(true)
            && drawn.y + drawn.height <= chat_list_top(true) + chat_row_height()
    );
    for x in band.x..band.x + band.width {
        for y in band.y..band.y + band.height {
            let pos = (f64::from(x), f64::from(y));
            assert_eq!(
                test_sidebar_target(pos, &[0, 1], false),
                Some(ClickTarget::ArchiveChat(0))
            );
            assert!(band.contains(pos.0, pos.1));
        }
    }
    assert!(!drawn.contains(f64::from(band.x), f64::from(band.y)));

    let toggle = archive_toggle_area(sidebar, INITIAL_HEIGHT, true);
    let filter = archive_workspace_filter_band(sidebar, INITIAL_HEIGHT, true);
    assert_eq!(
        test_sidebar_target(center_of(toggle), &[0, 1], false),
        Some(ClickTarget::ArchiveToggle)
    );
    assert_eq!(
        test_sidebar_target(center_of(toggle), &[0, 1], true),
        Some(ClickTarget::ArchiveToggle)
    );
    assert_eq!(
        test_sidebar_target(center_of(filter), &[0, 1], false),
        Some(ClickTarget::ArchiveToggle)
    );
    assert_eq!(
        test_sidebar_target(center_of(filter), &[0, 1], true),
        Some(ClickTarget::ArchiveWorkspaceFilter)
    );
    let view_toggle = archive_view_toggle_area(sidebar, INITIAL_HEIGHT, true, true);
    assert_eq!(view_toggle.x + view_toggle.width, filter.x);
    assert_eq!(filter.x + filter.width, toggle.x + toggle.width);
    let capacity = i32::try_from(sidebar_chat_capacity(INITIAL_HEIGHT, false)).unwrap();
    let last_row_bottom =
        chat_list_top(false) + capacity * (chat_row_height() + CHAT_ROW_GAP) - CHAT_ROW_GAP;
    assert!(last_row_bottom <= crate::manager_row_area(sidebar, INITIAL_HEIGHT).y);
    assert!(capacity >= 1);

    let font = test_font();
    let size = crate::themed_text(|typography| typography.sidebar.new_app);
    for width in MIN_SIDEBAR_WIDTH..=MAX_SIDEBAR_WIDTH {
        let (na, rp) = (new_app_button_area(width), review_pr_button_area(width));
        assert_eq!(
            (rp.x, rp.width, rp.height),
            (na.x, na.width, na.height),
            "sidebar {width}"
        );
        assert_eq!(rp.y - (na.y + na.height), 8, "sidebar {width}");
        assert_eq!(
            wishlist_button_area(width).y - (rp.y + rp.height),
            8,
            "sidebar {width}"
        );
    }
    for width in DEFAULT_SIDEBAR_WIDTH..=MAX_SIDEBAR_WIDTH {
        let na_room = new_app_button_area(width).width
            - SIDEBAR_BUTTON_LABEL_INSET
            - workspace_space_sign_column(&font);
        for label in ["(+) New App", "(+) Neue App"] {
            assert_eq!(
                fit_text_prefix(&font, label, na_room, size),
                label,
                "sidebar {width}"
            );
        }
        let rp_room = crate::review_pr_label_room(review_pr_button_area(width));
        for label in ["Review PR…", "PR prüfen…"] {
            assert_eq!(
                fit_text_prefix(&font, label, rp_room, size),
                label,
                "sidebar {width}"
            );
        }
    }
    for width in [MIN_SIDEBAR_WIDTH, DEFAULT_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH] {
        let button = review_pr_button_area(width);
        let height = button.y + button.height + 4;
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
        crate::render_review_pr_button_face(&mut canvas, &font, button);
        let marked: Vec<_> = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let idx = ((y * width + x) * 4) as usize;
                pixels[idx..idx + 3].iter().any(|c| *c > 0)
            })
            .collect();
        assert!(!marked.is_empty(), "sidebar {width}");
        assert!(
            marked
                .iter()
                .all(|(x, y)| button.contains(f64::from(*x), f64::from(*y))),
            "sidebar {width}"
        );
    }
}

#[test]
fn chat_attention_running_working_excuse_and_voice_states() {
    let (_temporary, store) = test_chat_store();
    let attn = |e: &ChatEntry| chat_attention_state(e, None, false, false);

    let mut parked = live_opening_entry(
        &store,
        "00000000000000000000000000001887",
        "run the gate",
        "i-1-parked.sock",
    );
    parked.shared.provider_parked = true;
    assert!(parked.agent_is_running() && !parked.agent_is_working());
    parked.shared.provider_parked = false;
    assert!(!parked.agent_is_running());
    parked.shared.provider_parked = true;
    parked.shared.host = None;
    assert!(!parked.agent_is_running());

    let mut reaching = live_opening_entry(
        &store,
        "00000000000000000000000000000074",
        "keep the attention feed in step",
        "i-1-abcdef.sock",
    );
    reaching.shared.host_revision = 6;
    reaching.shared.submission_described_from = Some(7);
    assert!(
        reaching.chat.has_agent_input()
            && !reaching.agent_is_working()
            && reaching.agent_is_running()
    );
    assert!(reaching.message_is_on_its_way());
    assert!(!chat_wants_attention(attn(&reaching)));
    assert_eq!(
        attention_level([attn(&reaching)].into_iter()),
        AttentionLevel::Quiet
    );
    reaching.shared.host_revision = 7;
    assert!(!reaching.message_is_on_its_way() && chat_wants_attention(attn(&reaching)));
    reaching.shared.submission_described_from = None;
    reaching.shared.pending_submission = Some(pending_submission(
        "3fbb2f2a-6f5e-4b0e-9d5a-2f1b7c8d9e01",
        "keep the attention feed in step",
    ));
    assert!(!chat_wants_attention(attn(&reaching)));
    reaching.shared.pending_submission = None;
    reaching.shared.submission_described_from = Some(7);
    reaching.shared.host_revision = 6;
    reaching.shared.host = None;
    assert!(!reaching.message_is_on_its_way() && chat_wants_attention(attn(&reaching)));

    let peer_id = "00000000000000000000000000000075";
    drop(
        store
            .create_recorder(&test_created_record(peer_id, 1))
            .unwrap(),
    );
    let mut peer = shared_entry_from_log(
        &store,
        open_chat_log(&store.log_path(peer_id)).unwrap().unwrap(),
    );
    peer.shared.host = Some(test_host_descriptor(peer_id, "i-1-peer.sock", 4242));
    observe_live_host(&mut peer);
    peer.chat.status = ChatStatus::Ready;
    peer.shared.host_revision = 6;
    let mut rec = store.open_recorder(peer_id).unwrap();
    rec.record(&TranscriptRecord::User {
        item: Some("user:opening".to_owned()),
        text: "start the other window's copy too".to_owned(),
        at_unix_ms: Some(2),
    })
    .unwrap();
    drop(rec);
    assert!(tail_shared_chat(&mut peer.shared, &mut peer.chat));
    assert!(
        peer.shared.pending_submission.is_none() && peer.shared.submission_described_from.is_none()
    );
    assert_eq!(peer.shared.agent_input_snapshots_awaited, 1);
    assert!(peer.message_is_on_its_way() && !chat_wants_attention(attn(&peer)));
    assert_eq!(
        attention_level([attn(&peer)].into_iter()),
        AttentionLevel::Quiet
    );
    peer.shared.agent_input_snapshots_awaited = 0;
    assert!(!peer.message_is_on_its_way() && chat_wants_attention(attn(&peer)));

    let trimmed_id = "00000000000000000000000000000076";
    let mut rec = store
        .create_recorder(&test_created_record(trimmed_id, 1))
        .unwrap();
    rec.record(&TranscriptRecord::User {
        item: Some("user:opening".to_owned()),
        text: "take as long as this needs".to_owned(),
        at_unix_ms: Some(2),
    })
    .unwrap();
    rec.record(&TranscriptRecord::Notice {
        item: "turn-1-stall".to_owned(),
        text: "the turn has gone quiet".to_owned(),
        at_unix_ms: Some(3),
    })
    .unwrap();
    rec.record(&TranscriptRecord::Delta {
        item: "answer".to_owned(),
        text: "and here is the answer it took all that time over".to_owned(),
        model: None,
        at_unix_ms: Some(4),
    })
    .unwrap();
    drop(rec);
    let mut trimmed = shared_entry_from_log(
        &store,
        open_chat_log(&store.log_path(trimmed_id)).unwrap().unwrap(),
    );
    trimmed.shared.host = Some(test_host_descriptor(trimmed_id, "i-1-quiet.sock", 4242));
    observe_live_host(&mut trimmed);
    trimmed.chat.status = ChatStatus::Ready;
    trimmed.shared.host_revision = 6;
    trimmed.chat.trim_retained_transcript_to(1, 64);
    let mut rec = store.open_recorder(trimmed_id).unwrap();
    rec.record(&TranscriptRecord::Notice {
        item: "turn-1-stall".to_owned(),
        text: "the turn has gone quiet again".to_owned(),
        at_unix_ms: Some(5),
    })
    .unwrap();
    drop(rec);
    assert!(tail_shared_chat(&mut trimmed.shared, &mut trimmed.chat));
    let complete = open_chat_log(&store.log_path(trimmed_id)).unwrap().unwrap();
    assert!(trimmed.chat.transcript_messages_total > complete.transcript_messages_total);
    assert_eq!(trimmed.shared.agent_input_snapshots_awaited, 0);
    assert!(!trimmed.message_is_on_its_way() && chat_wants_attention(attn(&trimmed)));
    assert_eq!(
        attention_level([attn(&trimmed)].into_iter()),
        AttentionLevel::All
    );

    let mut typing = record_opening_entry(
        &store,
        "0000000000000000000000000000007b",
        "wait for my reply",
    );
    typing.chat.status = ChatStatus::Ready;
    assert!(chat_wants_attention(attn(&typing)));
    assert!(typing
        .chat
        .input_history
        .try_insert(&mut typing.chat.input, 'I')
        .unwrap());
    let answering = attn(&typing);
    assert!(answering.answering && !chat_wants_attention(answering));
    assert!(chats_wanting_attention([answering].into_iter()).is_empty());
    assert_eq!(
        attention_level([answering].into_iter()),
        AttentionLevel::Quiet
    );

    let mut collab = live_opening_entry(
        &store,
        "00000000000000000000000000000078",
        "delegate the remaining checks",
        "i-1-collab.sock",
    );
    collab.chat.live_subordinate_agents = 2;
    assert!(
        collab.agent_is_working()
            && collab.agent_is_running()
            && !chat_wants_attention(attn(&collab))
    );
    assert_eq!(
        attention_level([attn(&collab)].into_iter()),
        AttentionLevel::Quiet
    );
    collab.chat.live_subordinate_agents = 0;
    assert!(!collab.agent_is_working() && chat_wants_attention(attn(&collab)));

    let preview_id = "0000000000000000000000000000007a";
    let mut preview = live_opening_entry(&store, preview_id, "make the change", "i-1-preview.sock");
    let nothing = BTreeSet::new();
    let stale = RunningGeneration {
        merges: &nothing,
        unmoved: &nothing,
    };
    let read_preview = |entry: &ChatEntry| {
        chat_attention_state(
            entry,
            ChatMergeIndicator::for_chat(
                None,
                preview_id,
                false,
                chat_change_is_running(entry, stale),
            ),
            false,
            false,
        )
    };
    let before_try = read_preview(&preview);
    assert_eq!(before_try.merge, None);
    assert!(chat_wants_attention(before_try));
    let previewed = "c".repeat(40);
    preview.shared.preview_active = true;
    preview.shared.preview_revision_oid = Some(previewed.clone());
    preview.shared.workspace_head_oid = previewed;
    let after_try = read_preview(&preview);
    assert_eq!(after_try.merge, Some(ChatMergeIndicator::Active));
    assert!(!chat_wants_attention(after_try));

    let mut active_mixed = live_mixed_opening_entry(
        &store,
        "00000000000000000000000000000079",
        "keep working after the preview is active",
        "i-1-active.sock",
    );
    active_mixed.chat.status = ChatStatus::Streaming;
    let active = chat_attention_state(
        &active_mixed,
        Some(ChatMergeIndicator::Active),
        false,
        false,
    );
    assert!(active.working && !chat_wants_attention(active));
    assert_eq!(
        attention_level([WAITING_CHAT, active].into_iter()),
        AttentionLevel::Some
    );

    let mut handover = live_mixed_opening_entry(
        &store,
        "0000000000000000000000000000007c",
        "keep the attention feed dark while the model starts",
        "i-1-handover.sock",
    );
    handover.chat.status = ChatStatus::Ready;
    let working = ChatAttentionState {
        working: true,
        ..WAITING_CHAT
    };
    assert!(chat_wants_attention(attn(&handover)));
    assert_eq!(
        attention_level([attn(&handover), working].into_iter()),
        AttentionLevel::Some
    );
    let handover_cmd = ChatHostWireCommand::Handover {
        text: "the exact mixed-chat handover".to_owned(),
        model: AgentModel::ClaudeOpus,
        fed: handover.chat.transcript_messages_total,
    };
    let req_id = reserve_frontend_host_operation(
        &mut handover.shared.pending_host_operations,
        &handover_cmd,
    )
    .unwrap();
    assert!(handover.turn_is_on_its_way() && !chat_wants_attention(attn(&handover)));
    assert_eq!(
        attention_level([attn(&handover), working].into_iter()),
        AttentionLevel::Quiet
    );
    let refused = Ok(test_wire_error(
        Some(&req_id),
        "11111111-2222-4333-8444-555555555555",
        1,
        false,
        "the handover was refused",
    ));
    assert!(settle_frontend_host_operation(
        &mut handover.shared.pending_host_operations,
        &handover_cmd,
        &req_id,
        &refused
    ));
    assert!(!handover.turn_is_on_its_way() && chat_wants_attention(attn(&handover)));

    let mut conflict = live_opening_entry(
        &store,
        "00000000000000000000000000000077",
        "prepare a proposal",
        "i-1-conflict.sock",
    );
    let op_id = "77777777-2323-4545-8787-777777777777";
    let conflict_cmd = ChatHostWireCommand::ResolveProposalConflict {
        conflict: ProposalConflictMerge {
            repositories: Vec::new(),
            operation_id: op_id.to_owned(),
            proposal_id: "proposal-77".to_owned(),
            proposal_oid: "a".repeat(40),
            integration_oid: "b".repeat(40),
            model: AgentModel::CodexSol,
            notice: None,
        },
    };
    reserve_frontend_host_operation_with_id(
        &mut conflict.shared.pending_host_operations,
        &conflict_cmd,
        Some(op_id),
    )
    .unwrap();
    assert!(conflict.turn_is_on_its_way());
    assert_eq!(
        attention_level([attn(&conflict)].into_iter()),
        AttentionLevel::Quiet
    );
    let accepted = Ok(test_wire_command_ok(
        Some(op_id),
        "11111111-2222-4333-8444-555555555555",
        8,
        "the conflict instruction was started",
    ));
    assert!(settle_frontend_host_operation(
        &mut conflict.shared.pending_host_operations,
        &conflict_cmd,
        op_id,
        &accepted
    ));
    assert!(conflict.shared.pending_host_operations.is_empty());
    reread_host_account_with_turn_on_its_way(&mut conflict.shared, Some(8));
    assert!(conflict.turn_is_on_its_way());
    assert_eq!(
        attention_level([attn(&conflict)].into_iter()),
        AttentionLevel::Quiet
    );
    conflict.shared.host_revision = 8;
    conflict.chat.status = ChatStatus::Waiting;
    assert!(!conflict.turn_is_on_its_way() && conflict.agent_is_working());
    assert_eq!(
        attention_level([attn(&conflict)].into_iter()),
        AttentionLevel::Quiet
    );

    let card_id = "00000000000000000000000000000073";
    drop(
        store
            .create_recorder(&test_created_record(card_id, 1))
            .unwrap(),
    );
    let mut card = shared_entry_from_log(
        &store,
        open_chat_log(&store.log_path(card_id)).unwrap().unwrap(),
    );
    assert!(!card.awaits_trusted_decision());
    card.shared.pending_diagnostic = Some(test_diagnostic_consent_wire());
    assert!(card.awaits_trusted_decision());
    assert_eq!(
        chat_leading_indicator(
            card.awaits_trusted_decision(),
            false,
            false,
            false,
            false,
            false
        ),
        ChatLeadingIndicator::PendingConfirmation
    );
    let requesting = ChatAttentionState {
        group: None,
        archived: false,
        deleting: false,
        pending_confirmation: card.awaits_trusted_decision(),
        pending_question: false,
        handed_off: false,
        started: true,
        working: true,
        dispatching: false,
        answering: false,
        excused: false,
        merge: None,
        merging_automatically: false,
        repairing_unattended: false,
        coordinated: false,
        chat: None,
        started_by: None,
        settling: false,
    };
    assert!(chat_wants_attention(requesting));
    assert_eq!(chats_wanting_attention([requesting].into_iter()), vec![0]);
    card.shared.pending_diagnostic = None;
    assert!(!card.awaits_trusted_decision());
    card.shared.pending_soak = Some(test_soak_consent_wire());
    assert!(card.awaits_trusted_decision());
    card.shared.pending_soak = None;
    assert!(!card.awaits_trusted_decision());

    let (manual, handed_off, source) = (
        "00000000000000000000000000000094",
        "00000000000000000000000000000095",
        "00000000000000000000000000000096",
    );
    for (id, ts) in [(manual, 1), (handed_off, 2)] {
        drop(store.create_recorder(&test_created_record(id, ts)).unwrap());
        store
            .write_chat_prepared(id, &["Take up this work.".to_owned()])
            .unwrap();
    }
    store.write_chat_spawned_by(handed_off, source).unwrap();
    let restored = |id: &str| {
        shared_entry_from_log(&store, open_chat_log(&store.log_path(id)).unwrap().unwrap())
    };
    let manual_state = attn(&restored(manual));
    assert!(!manual_state.handed_off && !chat_wants_attention(manual_state));
    assert_eq!(
        attention_level([manual_state].into_iter()),
        AttentionLevel::Quiet
    );
    let mut handed_entry = restored(handed_off);
    let handed_state = attn(&handed_entry);
    assert!(handed_state.handed_off && chat_wants_attention(handed_state));
    assert_eq!(
        attention_level([handed_state].into_iter()),
        AttentionLevel::All
    );
    let (first, opening) = begin_pending_shared_opening(
        handed_entry.chat.prepared.clone(),
        false,
        &PreparedFleet::default(),
        handed_entry.chat.agent,
    )
    .unwrap();
    handed_entry.shared.pending_submission = Some(PendingSharedSubmission {
        personal_takeover: None,
        after_explicit_stop: None,
        request_id: "95959595-1111-4222-8333-959595959595".to_owned(),
        text: first,
        opening: Some(opening),
    });
    handed_entry.shared.host_start_pending = true;
    let starting = attn(&handed_entry);
    assert!(
        !starting.started
            && starting.handed_off
            && starting.dispatching
            && !chat_wants_attention(starting)
    );
    assert_eq!(
        attention_level([starting].into_iter()),
        AttentionLevel::Quiet
    );
    assert_eq!(
        handed_entry.status_line(0).0,
        "Starting this chat · preparing its private workspace"
    );
    handed_entry.shared.pending_submission = None;
    handed_entry.shared.host_start_pending = false;
    assert!(handed_entry.chat.push_user_message("Take up this work."));
    handed_entry.chat.status = ChatStatus::Waiting;
    handed_entry.shared.host = Some(test_host_descriptor(handed_off, "i-1-handoff.sock", 4242));
    observe_live_host(&mut handed_entry);
    let started = attn(&handed_entry);
    assert!(started.started && !started.handed_off && !chat_wants_attention(started));
    assert_eq!(
        attention_level([started].into_iter()),
        AttentionLevel::Quiet
    );
    handed_entry.chat.status = ChatStatus::UsageLimited;
    let usage_limited = attn(&handed_entry);
    assert!(
        usage_limited.excused
            && !chat_wants_attention(usage_limited)
            && !chat_could_want_attention(usage_limited)
    );
    assert_eq!(
        attention_level([usage_limited].into_iter()),
        AttentionLevel::Quiet
    );

    let exc_id = "00000000000000000000000000000091";
    drop(
        store
            .create_recorder(&test_created_record(exc_id, 1))
            .unwrap(),
    );
    assert_eq!(store.read_chat_excuse(exc_id), None);
    store
        .write_chat_excuse(exc_id, Some(ChatExcuse::Forever))
        .unwrap();
    assert_eq!(store.read_chat_excuse(exc_id), Some(ChatExcuse::Forever));
    assert_eq!(fs::read(store.excused_path(exc_id)).unwrap(), b"");
    assert_eq!(restored(exc_id).chat.excuse, Some(ChatExcuse::Forever));
    let later = ChatExcuse::Until(u64::MAX);
    store.write_chat_excuse(exc_id, Some(later)).unwrap();
    assert_eq!(store.read_chat_excuse(exc_id), Some(later));
    assert_eq!(restored(exc_id).chat.excuse, Some(later));
    store
        .write_chat_excuse(exc_id, Some(ChatExcuse::Until(1)))
        .unwrap();
    assert_eq!(store.read_chat_excuse(exc_id), None);
    store.write_chat_excuse(exc_id, None).unwrap();
    assert_eq!(store.read_chat_excuse(exc_id), None);
    store.write_chat_excuse(exc_id, None).unwrap();
    for malformed in [
        &b"anything at all"[..],
        b"18446744073709551615",
        b"\n",
        b"-5\n",
        b"18446744073709551616\n",
    ] {
        seeddesk_atomic_file::write(store.excused_path(exc_id), malformed).unwrap();
        assert_eq!(store.read_chat_excuse(exc_id), None, "{malformed:?}");
    }
    fs::remove_file(store.excused_path(exc_id)).unwrap();
    std::os::unix::fs::symlink("elsewhere", store.excused_path(exc_id)).unwrap();
    assert_eq!(store.read_chat_excuse(exc_id), None);

    for (name, status, tasks, subs, expected) in [
        ("connecting", ChatStatus::Connecting, 0, 0, true),
        ("waiting", ChatStatus::Waiting, 0, 0, true),
        ("streaming", ChatStatus::Streaming, 0, 0, true),
        ("usage limited", ChatStatus::UsageLimited, 0, 0, true),
        ("stalled", ChatStatus::Stalled, 0, 0, true),
        (
            "transport problem",
            ChatStatus::TransportProblem("offline".to_owned()),
            0,
            0,
            true,
        ),
        ("ready with background tasks", ChatStatus::Ready, 1, 0, true),
        ("ready idle", ChatStatus::Ready, 0, 0, false),
        (
            "failed ignores stale tasks",
            ChatStatus::Failed("gone".to_owned()),
            3,
            0,
            false,
        ),
        (
            "ready with live subordinates",
            ChatStatus::Ready,
            0,
            2,
            true,
        ),
    ] {
        assert_eq!(
            agent_is_running_for_state(&status, tasks, subs),
            expected,
            "{name}"
        );
    }

    let mut mixed = Chat::new(ChatAgent::Mixed);
    assert_eq!(
        (
            mixed.holds_the_turn(),
            mixed.voice_label(),
            mixed.repair_model()
        ),
        (None, "no model".to_owned(), None)
    );
    mixed.voice = Some(AgentModel::CodexSol61);
    assert_eq!(mixed.holds_the_turn(), Some(AgentModel::CodexSol61));
    assert_eq!(mixed.voice_label(), "Codex gpt-6.1-sol xhigh");
    mixed.append_assistant_delta("item", "sol speaks");
    let mut reader = Chat::new(ChatAgent::Mixed);
    reader.messages.clone_from(&mixed.messages);
    assert_eq!(reader.voice, None);
    assert_eq!(reader.holds_the_turn(), Some(AgentModel::CodexSol61));
    assert_eq!(reader.repair_model(), Some(RepairModel::CodexSol61));
    let single = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
    assert_eq!(
        (
            single.voice_label(),
            single.repair_model(),
            single.holds_the_turn()
        ),
        ("Claude".to_owned(), Some(RepairModel::ClaudeOpus), None)
    );
    for model in AgentModel::ALL {
        assert_eq!(
            AgentModel::from_repair_model(model.repair_model()),
            Some(model)
        );
    }
    assert_eq!(
        AgentModel::from_repair_model(RepairModel::LegacyUnspecified),
        None
    );
}

#[test]
fn sidebar_row_painting_indicators_and_priority_repair_sidecars() {
    let width = DEFAULT_SIDEBAR_WIDTH as usize;
    let stride = chat_row_height() + CHAT_ROW_GAP;
    let bg = themed(|p| p.sidebar.row_fill);
    let sel_bg = themed(|p| p.sidebar.row_selected);
    let sign_ink = themed(|p| p.sidebar.chat_sign_ink);

    let mut pixels = vec![0_u8; width * (3 * stride as usize) * 4];
    {
        let mut canvas = Canvas::over(&mut pixels, width as i32, 3 * stride, 1.0);
        render_chat_leading_indicator(
            &mut canvas,
            0,
            0,
            ChatLeadingIndicator::PendingConfirmation,
            Color(20, 30, 40),
            bg,
        );
        render_chat_leading_indicator(
            &mut canvas,
            0,
            stride,
            ChatLeadingIndicator::PendingConfirmation,
            Color(50, 60, 70),
            sel_bg,
        );
        render_chat_leading_indicator(
            &mut canvas,
            0,
            stride * 2,
            ChatLeadingIndicator::Status,
            Color(80, 90, 100),
            bg,
        );
    }
    let count_in_row = |buf: &[u8], color: Color, row_y: i32| {
        color_points(buf, width, color)
            .into_iter()
            .filter(|&(_, y)| y >= row_y && y < row_y + chat_row_height())
            .count()
    };
    for row_y in [0, stride] {
        assert!(count_in_row(&pixels, pending_confirmation_color(), row_y) > 40);
        assert!(count_in_row(&pixels, sign_ink, row_y) > 4);
    }
    assert_eq!(
        count_in_row(&pixels, pending_confirmation_color(), stride * 2),
        0
    );
    assert!(count_in_row(&pixels, Color(80, 90, 100), stride * 2) > 0);

    let states = [
        ChatLeadingIndicator::PendingConfirmation,
        ChatLeadingIndicator::ArchivedWorkspaceWarning,
        ChatLeadingIndicator::CandidateAdvisory,
        ChatLeadingIndicator::Excused,
        ChatLeadingIndicator::Status,
    ];
    let vm_h = usize::try_from(stride * (states.len() as i32 + 1)).unwrap();
    let mut vm_pixels = vec![0_u8; width * vm_h * 4];
    {
        let mut canvas = Canvas::over(&mut vm_pixels, width as i32, vm_h as i32, 1.0);
        fill(&mut canvas, bg);
        for (row, indicator) in states.into_iter().enumerate() {
            paint_row_marks(
                &mut canvas,
                i32::try_from(row).unwrap() * stride,
                indicator,
                &[ChatGlyph::VmLab],
                bg,
            );
        }
        paint_row_marks(
            &mut canvas,
            i32::try_from(states.len()).unwrap() * stride,
            ChatLeadingIndicator::Status,
            &[],
            bg,
        );
    }
    for row in 0..states.len() {
        assert_eq!(
            count_in_row(
                &vm_pixels,
                chat_vm_access_icon_color(),
                i32::try_from(row).unwrap() * stride
            ),
            84,
            "row {row}"
        );
    }
    assert_eq!(
        count_in_row(
            &vm_pixels,
            chat_vm_access_icon_color(),
            i32::try_from(states.len()).unwrap() * stride
        ),
        0
    );

    let row_h = chat_row_height() as usize;
    let mut gate_pixels = vec![0_u8; width * row_h * 4];
    {
        let mut canvas = Canvas::over(&mut gate_pixels, width as i32, row_h as i32, 1.0);
        fill(&mut canvas, bg);
        paint_row_marks(
            &mut canvas,
            0,
            ChatLeadingIndicator::PendingConfirmation,
            &[ChatGlyph::VmLab],
            bg,
        );
        render_chat_gate_mark(&mut canvas, 0, 0, ChatGlyph::Gate);
    }
    let gate_pts = color_points(&gate_pixels, width, chat_gate_running_icon_color());
    let gate_ext = points_extent(&gate_pts);
    assert_eq!(
        (gate_pts.len(), gate_ext),
        (
            77,
            (
                Some(CHAT_GATE_MARK_LEFT),
                Some(CHAT_GATE_MARK_LEFT + chat_gate_running_icon_width() - 1),
                Some(CHAT_GATE_MARK_TOP),
                Some(CHAT_GATE_MARK_TOP + 7),
            ),
        )
    );
    let vm_pts = color_points(&gate_pixels, width, chat_vm_access_icon_color());
    assert_eq!(vm_pts.len(), 84);
    let pending_ext = points_extent(&color_points(
        &gate_pixels,
        width,
        pending_confirmation_color(),
    ));
    let vm_ext = points_extent(&vm_pts);
    let gate_bottom = gate_ext.3.unwrap();
    assert!(gate_bottom < pending_ext.2.unwrap() && gate_bottom < vm_ext.2.unwrap());
    assert!(gate_ext.1.unwrap() < SIDEBAR_PADDING + CHAT_ROW_TEXT_LEFT);

    let paint_slot = |mark: fn(&mut Canvas<'_>, i32, i32)| {
        let mut buf = vec![0_u8; width * row_h * 4];
        {
            let mut canvas = Canvas::over(&mut buf, width as i32, row_h as i32, 1.0);
            fill(&mut canvas, bg);
            render_chat_leading_indicator(
                &mut canvas,
                0,
                0,
                ChatLeadingIndicator::PendingConfirmation,
                Color(80, 90, 100),
                bg,
            );
            mark(&mut canvas, CHAT_GATE_MARK_LEFT, CHAT_GATE_MARK_TOP);
        }
        color_points(&buf, width, chat_focused_command_icon_color())
    };
    let prompt = paint_slot(render_chat_focused_command_icon);
    let portcullis = paint_slot(render_chat_gate_running_icon);
    assert_eq!(points_extent(&prompt), points_extent(&portcullis));
    assert_eq!(
        points_extent(&prompt),
        (
            Some(CHAT_GATE_MARK_LEFT),
            Some(CHAT_GATE_MARK_LEFT + chat_gate_running_icon_width() - 1),
            Some(CHAT_GATE_MARK_TOP),
            Some(CHAT_GATE_MARK_TOP + 7),
        )
    );
    assert_eq!(prompt.len(), 30);
    for (x, y) in [(0, 0), (3, 3), (4, 4), (0, 7), (7, 6), (13, 7)] {
        assert!(prompt.contains(&(CHAT_GATE_MARK_LEFT + x, CHAT_GATE_MARK_TOP + y)));
    }
    for (x, y) in [(5, 3), (13, 0), (7, 0), (6, 7)] {
        assert!(!prompt.contains(&(CHAT_GATE_MARK_LEFT + x, CHAT_GATE_MARK_TOP + y)));
    }
    assert_ne!(prompt, portcullis);

    let status = Color(126, 224, 168);
    let render_ind = |ind| {
        let mut buf = vec![0_u8; width * row_h * 4];
        {
            let mut canvas = Canvas::over(&mut buf, width as i32, row_h as i32, 1.0);
            fill(&mut canvas, bg);
            render_chat_leading_indicator(&mut canvas, 0, 0, ind, status, bg);
        }
        buf
    };
    let px = |buf: &[u8], w: usize, x: i32, y: i32| {
        let i = (y as usize * w + x as usize) * 4;
        Color(buf[i + 2], buf[i + 1], buf[i])
    };
    let filled = render_ind(ChatLeadingIndicator::Status);
    let ring = render_ind(ChatLeadingIndicator::Excused);
    let (cx, cy) = (SIDEBAR_PADDING + 16, 23);
    assert_eq!(px(&filled, width, cx, cy), status);
    assert_eq!(px(&ring, width, cx, cy), bg);
    let rim = px(&ring, width, cx, 19);
    assert!(rim != bg && rim != status);
    let non_bg = |buf: &[u8]| {
        buf.as_chunks::<4>()
            .0
            .iter()
            .filter(|p| **p != [bg.2, bg.1, bg.0, 255])
            .count()
    };
    assert!(non_bg(&ring) < non_bg(&filled));

    let (_dir, store) = test_chat_store();
    let font = test_font();
    let (mw, mh, scale) = (900_u32, 1100_u32, 1.0_f32);
    let frame = mutator_frame_layout(mw, mh, scale).unwrap();
    let mut chats = synthetic_chats(&store, 4);
    chats[1].chat.group = Some("one-fan-out".to_owned());
    chats[2].chat.group = Some("one-fan-out".to_owned());
    let (settings, manager, merges) = (
        SettingsPanel::default(),
        MergeManagerModel::default(),
        BTreeSet::new(),
    );
    let usage = usage_rows(&UsageReading::Pending, 0);
    let drawn = |list: &[ChatEntry]| {
        let mut view = synthetic_mutator_view(list, &settings, &manager, &merges);
        view.usage = &usage;
        let mut buf = vec![0_u8; frame.bytes];
        let mut canvas = Canvas::over(&mut buf, frame.width, frame.height, scale);
        render_mutator(&mut canvas, mw, mh, &font, &view);
        buf
    };
    let fw = frame.width as usize;
    let top_of = |row: i32| chat_list_top(true) + row * stride;
    let mid_of = |row: i32| top_of(row) + chat_row_height() / 2;
    let (left, right) = (SIDEBAR_PADDING, DEFAULT_SIDEBAR_WIDTH - SIDEBAR_PADDING - 1);
    let second_line = |row: i32| Area {
        x: left,
        y: top_of(row) + CHAT_GLYPH_TOP,
        width: right - left,
        height: chat_glyph_size(),
    };
    let ink_in = |buf: &[u8], area: Area, color: Color| {
        (area.y..area.y + area.height)
            .flat_map(|y| (area.x..area.x + area.width).map(move |x| (x, y)))
            .filter(|&(x, y)| px(buf, fw, x, y) == color)
            .count()
    };
    assert!(
        sidebar_chat_capacity(usage_adjusted_height(mh, usage.len(), true), true) >= chats.len()
    );
    let ordinary = drawn(&chats);
    chats[1].chat.high_priority = true;
    let marked = drawn(&chats);
    let row_fill = px(&ordinary, fw, left + 2, mid_of(1));
    let bracket = px(&ordinary, fw, left - 2, mid_of(1));
    assert_ne!(bracket, row_fill);
    let tinted = chat_row_background(false, false, true);
    for (x, y) in [
        (left + 2, mid_of(1)),
        (right - 2, mid_of(1)),
        (DEFAULT_SIDEBAR_WIDTH / 2, top_of(1) + 2),
        (DEFAULT_SIDEBAR_WIDTH / 2, top_of(1) + chat_row_height() - 2),
    ] {
        assert_eq!(px(&marked, fw, x, y), tinted);
    }
    assert!(tinted.0 > row_fill.0);
    assert_eq!(
        ink_in(&ordinary, second_line(1), chat_high_priority_color()),
        0
    );
    assert!(ink_in(&marked, second_line(1), chat_high_priority_color()) > 0);
    assert_eq!(px(&marked, fw, left - 2, mid_of(1)), bracket);
    for untouched in [0, 2, 3] {
        assert_eq!(
            px(&marked, fw, left + 2, mid_of(untouched)),
            px(&ordinary, fw, left + 2, mid_of(untouched))
        );
    }
    assert_eq!(ink_in(&marked, second_line(1), chat_side_queue_color()), 0);
    chats[1].chat.side_queue = true;
    let both = drawn(&chats);
    assert!(ink_in(&both, second_line(1), chat_side_queue_color()) > 0);
    assert!(ink_in(&both, second_line(1), chat_high_priority_color()) > 0);
    chats[1].chat.high_priority = false;
    let side = drawn(&chats);
    assert!(ink_in(&side, second_line(1), chat_side_queue_color()) > 0);
    assert_eq!(px(&side, fw, left + 2, mid_of(1)), row_fill);

    let (aw, ah) = (900_u32, 640_u32);
    let aframe = mutator_frame_layout(aw, ah, scale).unwrap();
    let draw_view = |view: &MutatorView| {
        let mut buf = vec![0_u8; aframe.bytes];
        let mut canvas = Canvas::over(&mut buf, aframe.width, aframe.height, scale);
        render_mutator(&mut canvas, aw, ah, &font, view);
        buf
    };
    let quiet = draw_view(&synthetic_mutator_view(
        &chats, &settings, &manager, &merges,
    ));
    let asking = WindowQuestion::Archive(ArchiveConfirmation {
        scroll: 0,
        chats: vec![crate::ConcernedChat {
            chat: chats[0].identity().to_owned(),
            title: chats[0].chat.title(),
            concerns: vec![ArchiveConcern::Working, ArchiveConcern::Uncommitted],
            keeps_worktree: false,
        }],
    });
    let mut question = synthetic_mutator_view(&chats, &settings, &manager, &merges);
    question.window_question = Some(&asking);
    let raised = draw_view(&question);
    let afw = aframe.width as usize;
    let row_mid = chat_list_top(false) + chat_row_height() / 2;
    for x in [
        SIDEBAR_PADDING + 4,
        DEFAULT_SIDEBAR_WIDTH - SIDEBAR_PADDING - 4,
    ] {
        assert_ne!(px(&quiet, afw, x, row_mid), px(&raised, afw, x, row_mid));
    }
    let alayout = archive_confirmation_layout(&font, &asking, aw, ah);
    let btn_px = |a: Area| px(&raised, afw, a.x + a.width / 2, a.y + a.height / 2);
    let card_fill = px(
        &raised,
        afw,
        alayout.card.x + alayout.card.width / 2,
        alayout.card.y + alayout.card.height - 8,
    );
    assert_ne!(btn_px(alayout.archive), btn_px(alayout.cancel));
    assert!(btn_px(alayout.archive) != card_fill && btn_px(alayout.cancel) != card_fill);

    let id1 = "0000000000000000000000000000beef";
    assert!(!store.read_chat_high_priority(id1));
    let shown = store.priority_path(id1);
    store.write_chat_high_priority(id1, true).unwrap();
    let inode = fs::metadata(&shown).unwrap().ino();
    assert!(store.read_chat_high_priority(id1));
    assert_eq!(fs::read(&shown).unwrap(), [CHAT_HIGH_PRIORITY_MARK]);
    store.write_chat_high_priority(id1, false).unwrap();
    assert!(!store.read_chat_high_priority(id1));
    store.write_chat_high_priority(id1, true).unwrap();
    assert_eq!(fs::metadata(&shown).unwrap().ino(), inode);
    store.write_chat_queue_place(id1, Some(42)).unwrap();
    assert_eq!(fs::read(&shown).unwrap(), b"10000000042");
    assert!(store.read_chat_high_priority(id1));
    store.write_chat_high_priority(id1, false).unwrap();
    assert_eq!(store.read_chat_queue_place(id1), Some(42));
    store.write_chat_queue_place(id1, None).unwrap();
    assert_eq!(fs::read(&shown).unwrap(), b"0----------");
    assert_eq!(store.read_chat_queue_place(id1), None);
    store.write_chat_high_priority(id1, true).unwrap();
    assert_eq!(fs::metadata(&shown).unwrap().ino(), inode);
    let unlisted = "0000000000000000000000000000cafe";
    store.write_chat_queue_place(unlisted, None).unwrap();
    assert!(!store.priority_path(unlisted).exists());
    store.write_chat_queue_place(unlisted, Some(3)).unwrap();
    assert_eq!(store.read_chat_queue_place(unlisted), Some(3));
    assert!(!store.read_chat_high_priority(unlisted));
    fs::remove_file(&shown).unwrap();
    fs::create_dir(&shown).unwrap();
    assert!(!store.read_chat_high_priority(id1));
    assert!(store.write_chat_high_priority(id1, true).is_err());
    assert!(store.write_chat_high_priority("not-a-chat", true).is_err());
    assert!(store.write_chat_queue_place(id1, Some(1)).is_err());
    assert!(store.write_chat_queue_place("not-a-chat", Some(1)).is_err());

    let (_dir2, store2) = test_chat_store();
    let shown2 = store2.priority_path(id1);
    store2.write_chat_queue_place(id1, Some(7)).unwrap();
    let inode2 = fs::metadata(&shown2).unwrap().ino();
    assert!(!store2.read_chat_carries_merge_repair(id1));
    store2.write_chat_carries_merge_repair(id1, true).unwrap();
    assert!(store2.read_chat_carries_merge_repair(id1));
    assert_eq!(fs::read(&shown2).unwrap(), b"\x000000000007M");
    store2.write_chat_high_priority(id1, true).unwrap();
    store2.write_chat_queue_place(id1, Some(3)).unwrap();
    assert_eq!(
        fs::read(&shown2).unwrap(),
        [
            &[CHAT_HIGH_PRIORITY_MARK][..],
            b"0000000003",
            &[CHAT_MERGE_REPAIR_MARK]
        ]
        .concat()
    );
    store2.write_chat_carries_merge_repair(id1, false).unwrap();
    assert_eq!(fs::read(&shown2).unwrap(), b"10000000003-");
    assert!(store2.read_chat_high_priority(id1));
    assert_eq!(store2.read_chat_queue_place(id1), Some(3));
    assert_eq!(fs::metadata(&shown2).unwrap().ino(), inode2);
    store2
        .write_chat_carries_merge_repair(unlisted, false)
        .unwrap();
    assert!(!store2.priority_path(unlisted).exists());
    store2
        .write_chat_carries_merge_repair(unlisted, true)
        .unwrap();
    assert!(
        store2.read_chat_carries_merge_repair(unlisted)
            && !store2.read_chat_high_priority(unlisted)
    );
    assert_eq!(store2.read_chat_queue_place(unlisted), None);
    assert!(store2
        .write_chat_carries_merge_repair("not-a-chat", true)
        .is_err());
}

#[test]
fn divider_cursors_header_layout_double_click_window_controls_and_web_requests() {
    let sidebar = DEFAULT_SIDEBAR_WIDTH;
    let band = sidebar_divider_band(sidebar, INITIAL_HEIGHT);
    assert!(band.contains(f64::from(sidebar - 1), 10.0) && band.contains(f64::from(sidebar), 10.0));
    assert!(
        band.width >= 8 && band.y == 0 && band.height == i32::try_from(INITIAL_HEIGHT).unwrap()
    );
    let sb = chat_list_scrollbar(
        sidebar,
        i32::try_from(INITIAL_HEIGHT).unwrap(),
        40,
        0,
        false,
    );
    assert!(sb.x + scrollbar_width() <= band.x);
    assert_eq!(
        test_sidebar_target(
            (f64::from(sidebar - 1), f64::from(chat_list_top(false) + 4)),
            &[0, 1],
            false
        ),
        None
    );

    let div_carry = Some(DragTarget::SidebarDivider(SidebarDividerDrag { grab: 4.0 }));
    let edge_carry = Some(DragTarget::MessageFieldEdge(MessageFieldEdgeDrag {
        grab: 2.0,
    }));
    for (name, icon, div_hover, edge_hover, drag, text, expected) in [
        (
            "default",
            PointerIcon::Default,
            false,
            false,
            None,
            false,
            Shape::Default,
        ),
        (
            "divider hover",
            PointerIcon::Hand,
            true,
            false,
            None,
            false,
            Shape::EwResize,
        ),
        (
            "button hand",
            PointerIcon::Hand,
            false,
            false,
            None,
            false,
            Shape::Pointer,
        ),
        (
            "text hover",
            PointerIcon::Default,
            false,
            false,
            None,
            true,
            Shape::Text,
        ),
        (
            "button over text",
            PointerIcon::Hand,
            false,
            false,
            None,
            true,
            Shape::Pointer,
        ),
        (
            "divider drag past limit",
            PointerIcon::Default,
            false,
            false,
            div_carry,
            false,
            Shape::EwResize,
        ),
        (
            "edge hover",
            PointerIcon::Default,
            false,
            true,
            None,
            false,
            Shape::NsResize,
        ),
        (
            "edge drag past limit",
            PointerIcon::Hand,
            false,
            false,
            edge_carry,
            false,
            Shape::NsResize,
        ),
    ] {
        assert_eq!(
            named_cursor(
                icon,
                sidebar_divider_is_taken(div_hover, drag),
                message_field_edge_is_taken(edge_hover, drag),
                text
            ),
            expected,
            "{name}"
        );
    }
    assert!(!sidebar_divider_is_taken(false, edge_carry));
    for elsewhere in [
        DragTarget::Transcript(None),
        DragTarget::MessageField(FieldSweep {
            pressed: (0.0, 0.0),
            word: None,
        }),
        DragTarget::Scrollbar(ScrollbarDrag {
            band: ScrollBand::Transcript,
            grip: 0.0,
        }),
    ] {
        assert_eq!(
            named_cursor(
                PointerIcon::Default,
                sidebar_divider_is_taken(false, Some(elsewhere)),
                message_field_edge_is_taken(false, Some(elsewhere)),
                false,
            ),
            Shape::Default
        );
    }

    let win = 1400;
    assert_eq!(
        dragged_sidebar_width(4.0, f64::from(sidebar) + 4.0, win),
        Some(sidebar)
    );
    assert_eq!(dragged_sidebar_width(4.0, 404.0, win), Some(400));
    assert_eq!(dragged_sidebar_width(-3.0, 400.0, win), Some(403));
    assert_eq!(dragged_sidebar_width(0.0, f64::NAN, win), None);
    assert_eq!(dragged_sidebar_width(0.0, f64::INFINITY, win), None);

    let (w, px_w, h, tall, top) = (1400_u32, 1400_i32, 900_u32, 900_i32, content_top());
    let (narrow, wide, moved) = (sidebar, sidebar + 150, 150);
    for (before, after) in [
        (new_app_button_area(narrow), new_app_button_area(wide)),
        (review_pr_button_area(narrow), review_pr_button_area(wide)),
        (
            crate::manager_row_area(narrow, h),
            crate::manager_row_area(wide, h),
        ),
        (
            archive_toggle_area(narrow, h, true),
            archive_toggle_area(wide, h, true),
        ),
        (usage_panel_area(narrow, h), usage_panel_area(wide, h)),
    ] {
        assert_eq!((after.width - before.width, after.x), (moved, before.x));
    }
    for (before, after) in [
        (
            chat_row_button_band(narrow, chat_list_top(false)),
            chat_row_button_band(wide, chat_list_top(false)),
        ),
        (
            chat_row_button_area(narrow, chat_list_top(false)),
            chat_row_button_area(wide, chat_list_top(false)),
        ),
        (
            archive_workspace_filter_band(narrow, h, true),
            archive_workspace_filter_band(wide, h, true),
        ),
        (
            sidebar_divider_band(narrow, h),
            sidebar_divider_band(wide, h),
        ),
    ] {
        assert_eq!((after.x - before.x, after.width), (moved, before.width));
    }
    assert_eq!(
        chat_list_scrollbar(wide, tall, 40, 0, false).x
            - chat_list_scrollbar(narrow, tall, 40, 0, false).x,
        moved
    );
    assert_eq!(
        chat_title_room(wide, false, false) - chat_title_room(narrow, false, false),
        moved
    );
    assert_eq!(
        chat_title_room(wide, true, true) - chat_title_room(narrow, true, true),
        moved
    );
    assert_eq!(rename_text_width(wide) - rename_text_width(narrow), moved);
    for (before, after) in [
        (header_drag_area(narrow, w), header_drag_area(wide, w)),
        (
            message_field_area(narrow, px_w, tall, 1),
            message_field_area(wide, px_w, tall, 1),
        ),
        (
            find_bar_layout(narrow, px_w, top).bar,
            find_bar_layout(wide, px_w, top).bar,
        ),
        (
            header_worktree_path_area(narrow, w, 0),
            header_worktree_path_area(wide, w, 0),
        ),
        (
            manager_body_area(narrow, px_w, tall, top),
            manager_body_area(wide, px_w, tall, top),
        ),
        (
            settings_layout(narrow, px_w, tall, top, 0, 0).body,
            settings_layout(wide, px_w, tall, top, 0, 0).body,
        ),
    ] {
        assert_eq!(
            (after.x - before.x, before.width - after.width),
            (moved, moved)
        );
    }

    let drag_area = header_drag_area(sidebar, INITIAL_WIDTH);
    assert!(drag_area.contains(f64::from(sidebar) + 40.0, 30.0));
    assert!(!drag_area.contains(f64::from(sidebar) - 1.0, 30.0));
    assert!(!drag_area.contains(
        f64::from(sidebar) + 40.0,
        f64::from(header_height(sidebar, INITIAL_WIDTH))
    ));
    let action = header_action_area(sidebar, INITIAL_WIDTH);
    assert!(drag_area.contains(f64::from(action.x) + 1.0, f64::from(action.y) + 1.0));
    for present in [false, true] {
        let stop = header_stop_area(sidebar, INITIAL_WIDTH, present);
        assert!(drag_area.contains(f64::from(stop.x) + 1.0, f64::from(stop.y) + 1.0));
    }

    let bar = PressPlace::TitleBar;
    let first = PointerPress {
        time: 10_000,
        position: (400.0, 30.0),
        place: bar.clone(),
    };
    let corner = DOUBLE_CLICK_DISTANCE / 2.0_f64.sqrt();
    let field = PressPlace::Target(Some(PressKey::Target(ClickTarget::MessageField)));
    let in_field = PointerPress {
        place: field.clone(),
        ..first.clone()
    };
    let nowhere = PressPlace::Target(None);
    let over_nothing = PointerPress {
        place: nowhere.clone(),
        ..first.clone()
    };
    let row =
        |id: &str| PressPlace::Target(Some(PressKey::ChatRow(ChatRowPart::Row, id.to_owned())));
    let on_row = PointerPress {
        place: row("a"),
        ..first.clone()
    };
    let before_wrap = PointerPress {
        time: u32::MAX - 5,
        ..first.clone()
    };
    for (name, prev, time, pos, place, expected) in [
        (
            "no prior press",
            None,
            10_020,
            (400.0, 30.0),
            bar.clone(),
            false,
        ),
        (
            "same spot",
            Some(&first),
            10_020,
            (400.0, 30.0),
            bar.clone(),
            true,
        ),
        (
            "exact interval",
            Some(&first),
            first.time + DOUBLE_CLICK_MILLIS,
            (400.0, 30.0),
            bar.clone(),
            true,
        ),
        (
            "past interval",
            Some(&first),
            first.time + DOUBLE_CLICK_MILLIS + 1,
            (400.0, 30.0),
            bar.clone(),
            false,
        ),
        (
            "diagonal distance limit",
            Some(&first),
            10_020,
            (400.0 + corner, 30.0 - corner),
            bar.clone(),
            true,
        ),
        (
            "too far",
            Some(&first),
            10_020,
            (400.0 + DOUBLE_CLICK_DISTANCE + 0.5, 30.0),
            bar.clone(),
            false,
        ),
        (
            "bar then field",
            Some(&first),
            10_020,
            (400.0, 30.0),
            field.clone(),
            false,
        ),
        (
            "field then field",
            Some(&in_field),
            10_020,
            (400.0, 30.0),
            field.clone(),
            true,
        ),
        (
            "field then bar",
            Some(&in_field),
            10_020,
            (400.0, 30.0),
            bar.clone(),
            false,
        ),
        (
            "nothing then nothing",
            Some(&over_nothing),
            10_020,
            (400.0, 30.0),
            nowhere,
            true,
        ),
        (
            "same row",
            Some(&on_row),
            10_020,
            (400.0, 30.0),
            row("a"),
            true,
        ),
        (
            "different row",
            Some(&on_row),
            10_020,
            (400.0, 30.0),
            row("b"),
            false,
        ),
        (
            "u32 clock wrap",
            Some(&before_wrap),
            20,
            (400.0, 30.0),
            bar.clone(),
            true,
        ),
        (
            "clock backwards",
            Some(&before_wrap),
            u32::MAX - 100,
            (400.0, 30.0),
            bar.clone(),
            false,
        ),
        (
            "nan pos",
            Some(&first),
            10_020,
            (f64::NAN, 30.0),
            bar,
            false,
        ),
    ] {
        assert_eq!(
            completes_double_click(prev, time, pos, &place),
            expected,
            "{name}"
        );
    }

    let original = seeddesk_ui::appearance::current();
    for size in seeddesk_ui::appearance::TextSize::CHECKED {
        let mut snapshot = original.clone();
        snapshot.preferences.text_size = size;
        seeddesk_ui::appearance::adopt(snapshot);
        for width in [640, INITIAL_WIDTH, 1600] {
            for preferred in [
                MIN_SIDEBAR_WIDTH,
                DEFAULT_SIDEBAR_WIDTH,
                crate::MAX_SIDEBAR_WIDTH,
            ] {
                let sb_w = crate::clamped_sidebar_width(preferred, width);
                let expected = crate::HeaderLayout::new(sb_w, width);
                for mask in 0..64 {
                    let yes = |bit| mask & (1 << bit) != 0;
                    let actual = [
                        header_action_area(sb_w, width),
                        header_stop_area(sb_w, width, yes(0)),
                        header_point_area(sb_w, width, yes(0), yes(1)),
                        header_takeover_area(sb_w, width, yes(0), yes(1)),
                        header_changes_area(sb_w, width, yes(0), yes(1)),
                        header_vm_area(sb_w, width, yes(0), yes(1), yes(2)),
                        header_watch_vm_area(sb_w, width, yes(0), yes(1), yes(2)),
                        header_settings_area(sb_w, width, yes(0), yes(1), yes(2), yes(3), yes(4)),
                    ];
                    assert_eq!(actual, expected.controls);
                    assert_eq!(header_height(sb_w, width), expected.bottom);
                    assert!(expected.bottom < 480, "{size:?} {width} {sb_w}");
                    for (i, area) in actual.iter().enumerate() {
                        assert!(area.x >= sb_w && area.x + area.width <= width as i32);
                        for other in actual.iter().skip(i + 1) {
                            assert!(
                                area.x + area.width <= other.x
                                    || other.x + other.width <= area.x
                                    || area.y + area.height <= other.y
                                    || other.y + other.height <= area.y
                            );
                        }
                    }
                }
            }
        }
    }
    seeddesk_ui::appearance::adopt(original);

    let wide_w = 1800;
    let controls = header_controls_space(sidebar, wide_w, true, true, true, true, true, true);
    let path = header_worktree_path_area(sidebar, wide_w, controls);
    let text = header_worktree_path_text_area(sidebar, wide_w, controls);
    assert_eq!(
        (path.x, path.y, path.height),
        (
            sidebar + 28,
            header_worktree_path_hit_top(),
            header_worktree_path_hit_height()
        )
    );
    assert_eq!((text.x, text.y, text.height), (path.x, path.y, path.height));
    assert_eq!(
        text.width,
        (path.width - HEADER_WORKTREE_PATH_RIGHT_PADDING).max(0)
    );
    for right_edge in [
        header_stop_area(sidebar, wide_w, true).x,
        header_action_area(sidebar, wide_w).x,
        header_changes_area(sidebar, wide_w, true, true).x,
        header_settings_area(sidebar, wide_w, true, true, true, true, true).x,
    ] {
        assert!(path.x + path.width <= right_edge);
    }
    assert!(header_drag_area(sidebar, wide_w)
        .contains(f64::from(path.x) + 1.0, f64::from(path.y) + 1.0));
    assert_eq!(
        press_outcome(Some(ClickTarget::OpenWorktree), true),
        PressOutcome::Click
    );
    assert!(!ClickTarget::OpenWorktree.is_button());

    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("not-a-directory");
    seeddesk_atomic_file::write(&file, b"file\n").unwrap();
    assert!(open_directory_in_file_explorer(&file)
        .unwrap_err()
        .to_string()
        .contains("not a directory"));
    assert!(open_directory_in_file_explorer(&root.path().join("missing")).is_err());

    for destination in [
        "/tmp/source.rs:8520",
        "AGENTS.md#L1",
        "mailto:someone@example.com",
        "file:///etc/shadow",
        "vscode://install?extension=x",
        "https://exa mple.com",
        "https://",
        "--version",
        "",
    ] {
        assert!(
            web_address_request(destination, Some("click-token"))
                .unwrap_err()
                .to_string()
                .contains("only http and https addresses are opened"),
            "{destination:?}"
        );
    }
    let req = web_address_request("https://example.com/a?b=c", Some("click-token")).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&req).unwrap(),
        serde_json::json!({
            "service": "open_web_address",
            "version": 1,
            "address": "https://example.com/a?b=c",
            "activation_token": "click-token",
        })
    );
    for token in [None, Some(""), Some("line\nbreak")] {
        let req = web_address_request("https://example.com", token).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&req).unwrap()["activation_token"],
            serde_json::Value::Null
        );
    }

    let minimize = window_control_area(INITIAL_WIDTH, WindowControl::Minimize);
    let maximize = window_control_area(INITIAL_WIDTH, WindowControl::Maximize);
    let close = window_control_area(INITIAL_WIDTH, WindowControl::Close);
    let point = header_point_area(sidebar, INITIAL_WIDTH, false, false);
    assert_eq!(close.x + close.width, point.x + point.width);
    assert_eq!(minimize.x + minimize.width + WINDOW_CONTROL_GAP, maximize.x);
    assert_eq!(maximize.x + maximize.width + WINDOW_CONTROL_GAP, close.x);
    for area in [minimize, maximize, close] {
        assert_eq!(
            (area.width, area.height),
            (WINDOW_CONTROL_SIZE, WINDOW_CONTROL_SIZE)
        );
        assert!(drag_area.contains(f64::from(area.x) + 1.0, f64::from(area.y) + 1.0));
        assert!(area.y + area.height < header_title_baseline() - header_warning_text_size() as i32);
        assert!(area.y + area.height < header_action_top());
    }
    assert!(window_control_area(640, WindowControl::Minimize).x > sidebar);

    for picker_open in [false, true] {
        for control in WindowControl::ALL {
            let area = window_control_area(INITIAL_WIDTH, control);
            assert_eq!(
                test_click_target(center_of(area), 0, &[0], false, picker_open, false),
                Some(ClickTarget::WindowControl(control))
            );
        }
    }
    let badge = attention_badge_area(INITIAL_WIDTH);
    assert_eq!(
        test_sidebar_click((f64::from(badge.x) - 20.0, f64::from(badge.y) + 2.0), &[0]),
        None
    );
}

#[test]
fn picker_card_and_new_app_form_layout_validation_and_painting() {
    let sidebar = DEFAULT_SIDEBAR_WIDTH;
    let plain = picker_layout(
        sidebar,
        INITIAL_WIDTH,
        INITIAL_HEIGHT,
        false,
        &PickerGrid::every_backend(),
    );
    assert!(plain.form.is_none());
    let picker_click = |pos| test_click_target(pos, 0, &[0, 1], false, true, false);
    for &(choice, area) in &plain.options {
        assert_eq!(
            picker_click(center_of(area)),
            Some(match choice {
                PickerChoice::Single(model) => ClickTarget::ChooseAgent(model),
                PickerChoice::Mixed => ClickTarget::ChooseMixed,
            })
        );
    }
    let manager = merge_manager_button_area(sidebar, INITIAL_HEIGHT, true);
    for (name, pos, expected) in [
        (
            "new chat dismisses",
            (40.0, 30.0),
            Some(ClickTarget::CancelPicker),
        ),
        (
            "sidebar row live",
            (40.0, f64::from(chat_list_top(true) + 10)),
            Some(ClickTarget::Chat(0)),
        ),
        (
            "row edge selects without hover control",
            (
                f64::from(sidebar - SIDEBAR_PADDING - 1),
                f64::from(chat_list_top(true) + 10),
            ),
            Some(ClickTarget::Chat(0)),
        ),
        (
            "merge manager live",
            (f64::from(manager.x + 10), f64::from(manager.y + 10)),
            Some(ClickTarget::MergeManager),
        ),
        (
            "archive toggle live",
            (
                40.0,
                f64::from(archive_toggle_area(sidebar, INITIAL_HEIGHT, true).y + 10),
            ),
            Some(ClickTarget::ArchiveToggle),
        ),
        (
            "inside card dead zone",
            (
                f64::from(plain.card.x + plain.card.width / 2),
                f64::from(plain.card.y + 4),
            ),
            None,
        ),
        (
            "above card",
            (
                f64::from(plain.card.x + plain.card.width / 2),
                f64::from(plain.card.y - 1),
            ),
            Some(ClickTarget::CancelPicker),
        ),
        (
            "left of card",
            (
                f64::from(plain.card.x - 1),
                f64::from(plain.card.y + plain.card.height / 2),
            ),
            Some(ClickTarget::CancelPicker),
        ),
        (
            "below card",
            (
                f64::from(plain.card.x + plain.card.width / 2),
                f64::from(plain.card.y + plain.card.height),
            ),
            Some(ClickTarget::CancelPicker),
        ),
        (
            "title bar corner",
            (f64::from(INITIAL_WIDTH - 4), 4.0),
            Some(ClickTarget::CancelPicker),
        ),
        (
            "sidebar empty gap",
            (40.0, f64::from(chat_list_top(true) - 4)),
            Some(ClickTarget::CancelPicker),
        ),
    ] {
        assert_eq!(picker_click(pos), expected, "{name}");
    }
    for control in WindowControl::ALL {
        assert_eq!(
            picker_click(center_of(window_control_area(INITIAL_WIDTH, control))),
            Some(ClickTarget::WindowControl(control))
        );
    }

    for (title, slug) in [
        ("Focus Timer", "focus-timer"),
        ("  Notes,   again!  ", "notes-again"),
        ("SeedDesk 2 Mail", "seeddesk-2-mail"),
        ("Wetter für Köln", "wetter-f-r-k-ln"),
        ("!!! ???", ""),
    ] {
        assert_eq!(app_directory_name(title), slug, "{title:?}");
    }
    let long = app_directory_name(&"pomodoro ".repeat(40));
    assert!(long.len() <= MAX_NEW_APP_SLUG_BYTES && !long.ends_with('-'));

    let full_inst = new_app_instruction(
        &NewAppLocation::SeedDesk,
        "focus-timer",
        "Focus Timer",
        "A timer that counts one work block down\nand rings once.",
        true,
    );
    for needle in [
        "`apps/focus-timer/`",
        "Title: Focus Timer",
        "Description:\nA timer that counts one work block down\nand rings once.",
        "AGENTS.md",
        "make check",
        "`docs/agents/reference/APPS.md`",
        "`seeddesk-app.toml`",
        "My Apps",
        "app ID is `focus-timer`",
        "do not install it through Linux",
        "own `Makefile`",
        "standard app recipe",
        "`make build` and `make test-all`",
        "`TestJobDefinitions.json` declaring its standard jobs",
        "`seeddesk-app-ui`",
        "standard hover tint",
        "pointing hand",
        "shared button state",
        "`seeddesk-app-gpu`",
        "3D, video, continuous animation",
        "large canvases",
        "do not choose CPU rendering merely",
        "mostly static forms",
    ] {
        assert!(
            full_inst.contains(needle),
            "missing {needle:?} in {full_inst}"
        );
    }

    let ask_loc = |loc: &NewAppLocation, interactive: bool| {
        new_app_instruction(
            loc,
            "focus-timer",
            "Focus Timer",
            "A timer that counts one work block down.",
            interactive,
        )
    };
    let sd_ask = ask_loc(&NewAppLocation::SeedDesk, true);
    let repo_ask = ask_loc(&NewAppLocation::Repository("our-apps".to_owned()), true);
    for needle in [
        "in the asset repository `our-apps`, not in SeedDesk itself",
        "`open_worktree` tool and the repository name `our-apps`",
        "the directory `focus-timer/` at the top of that worktree",
        "may not have a single commit yet",
        "`.gitignore` naming `target/`",
        "`seeddesk-app-repository.toml`",
        "`README.md`",
        "`tjm.json`",
        "`check-app-focus-timer`",
        "`osv-app-focus-timer`",
        "`scripts/asset_repository.py`",
        "own `AGENTS.md`",
        "\"What a repository holds\"",
        "only from the app interface",
    ] {
        assert!(repo_ask.contains(needle), "missing {needle:?}");
    }
    assert!(!repo_ask.contains("`apps/focus-timer/`"));
    fn contract_slice(s: &str) -> &str {
        let start = s.find("include `seeddesk-app.toml`").unwrap();
        let end = s[start..].find("describes.").unwrap();
        &s[start..start + end]
    }
    assert_eq!(contract_slice(&sd_ask), contract_slice(&repo_ask));
    for inst in [&sd_ask, &repo_ask] {
        for needle in [
            "Title: Focus Timer",
            "Description:\nA timer that counts one work block down.",
            "Ask about anything",
            "run `make check`; never use sudo",
        ] {
            assert!(inst.contains(needle));
        }
    }

    let deciding = ask_loc(&NewAppLocation::SeedDesk, false);
    assert!(sd_ask.contains("Ask about anything the description leaves genuinely open"));
    assert!(
        deciding.contains("Do not ask any questions in this run")
            && deciding.contains("make the judgement call yourself")
            && deciding.contains("go with your own recommendation")
            && !deciding.contains("Ask about anything")
    );
    assert_eq!(
        sd_ask.split("Follow AGENTS.md").next(),
        deciding.split("Follow AGENTS.md").next()
    );
    for inst in [&sd_ask, &deciding] {
        assert!(
            inst.contains("Follow AGENTS.md")
                && inst.contains("Commit the finished work on this chat's branch")
                && inst.contains("run `make check`; never use sudo")
        );
    }

    let mut form = NewAppForm::default();
    assert!(form.interactive && form.focus == NewAppField::Title);
    assert_eq!(form.locations, vec![NewAppLocation::SeedDesk]);
    assert_eq!(form.chosen_location(), &NewAppLocation::SeedDesk);
    form.offer_repositories(vec!["first".to_owned(), "second".to_owned()]);
    assert!(form.choose_location(2) && !form.choose_location(2) && !form.choose_location(3));
    form.location_list = Some(NewAppLocationList::default());
    form.offer_repositories(vec!["second".to_owned(), "third".to_owned()]);
    assert_eq!(
        form.chosen_location(),
        &NewAppLocation::Repository("second".to_owned())
    );
    assert!(form.location_list.is_none());
    form.offer_repositories(vec!["third".to_owned()]);
    assert_eq!(form.chosen_location(), &NewAppLocation::SeedDesk);

    let anchor = Area {
        x: 300,
        y: 200,
        width: 200,
        height: 34,
    };
    let roomy = new_app_location_list_layout(anchor, 5, 0, 1200, 900);
    assert_eq!(
        roomy.rows.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4]
    );
    assert!(roomy.card.y >= anchor.y + anchor.height);
    assert!(roomy
        .rows
        .iter()
        .all(|(_, r)| r.y >= roomy.card.y && r.y + r.height <= roomy.card.y + roomy.card.height));
    let (count, short_h) = (33, 300);
    let visible = new_app_location_list_rows(count, short_h);
    assert!((1..count).contains(&visible));
    let mut list = NewAppLocationList::default();
    list.highlight(20, visible);
    assert!(list.first <= 20 && 20 < list.first + visible);
    let loc_layout = new_app_location_list_layout(anchor, count, list.first, 1200, short_h);
    assert_eq!(loc_layout.rows.len(), visible);
    assert!(loc_layout.rows.iter().any(|(i, _)| *i == 20));
    assert!(loc_layout.card.y >= 0 && loc_layout.card.y + loc_layout.card.height <= short_h as i32);
    list.highlight(0, visible);
    assert_eq!(list.first, 0);
    assert_eq!(
        new_app_location_list_layout(anchor, count, count, 1200, short_h)
            .rows
            .last()
            .map(|(i, _)| *i),
        Some(count - 1)
    );

    let seeddesk = NewAppLocation::SeedDesk;
    let repository = NewAppLocation::Repository("our-apps".to_owned());
    for (title, slug, desc, expected) in [
        ("", "", "A timer", Some("empty_title")),
        ("???", "", "A timer", Some("untranslatable_title")),
        ("Focus Timer", "focus-timer", "", Some("empty_description")),
        ("Focus Timer", "focus-timer", "A timer", None),
    ] {
        assert_eq!(
            new_app_refusal(&seeddesk, title, slug, desc).map(|r| r.reason),
            expected
        );
    }
    for title in ["", "???"] {
        assert!(
            new_app_refusal(&seeddesk, title, &app_directory_name(title), "A timer")
                .unwrap()
                .message
                .contains("under `apps/`")
        );
        let msg = new_app_refusal(&repository, title, &app_directory_name(title), "A timer")
            .unwrap()
            .message;
        assert!(msg.contains("at the top of its repository") && !msg.contains("apps/"));
    }

    for (field, delta, expected) in [
        (NewAppField::Location, 1, NewAppField::Title),
        (NewAppField::Title, 1, NewAppField::Description),
        (NewAppField::Description, 1, NewAppField::Interactive),
        (NewAppField::Interactive, 1, NewAppField::Models),
        (NewAppField::Models, 1, NewAppField::Location),
        (NewAppField::Title, -1, NewAppField::Location),
        (NewAppField::Location, -1, NewAppField::Models),
        (NewAppField::Models, -1, NewAppField::Interactive),
    ] {
        assert_eq!(field.moved(delta), expected);
    }
    assert!(NewAppField::Title.is_text() && NewAppField::Description.is_text());
    assert!(
        !NewAppField::Models.is_text()
            && !NewAppField::Interactive.is_text()
            && !NewAppField::Location.is_text()
    );

    let font = test_font();
    let card = Area {
        x: 0,
        y: 0,
        width: 420,
        height: 48,
    };
    let i_area = Area {
        x: 12,
        y: 14,
        width: card.width - PICKER_PADDING * 2,
        height: new_app_interactive_height(),
    };
    let paint_i = |interactive, focused| {
        let f = NewAppForm {
            interactive,
            focus: if focused {
                NewAppField::Interactive
            } else {
                NewAppField::Title
            },
            ..NewAppForm::default()
        };
        painted_red_channel(card.width, card.height, |canvas| {
            render_new_app_interactive(canvas, &font, card, &f, i_area)
        })
    };
    let box_right = i_area.x + NEW_APP_INTERACTIVE_BOX;
    let in_box = |rows: &[Vec<u8>], tone: u8| {
        rows.iter()
            .flat_map(|row| {
                row.iter().enumerate().filter_map(|(x, v)| {
                    ((x as i32) >= i_area.x && (x as i32) < box_right).then_some(*v)
                })
            })
            .filter(|v| v.abs_diff(tone) <= 2)
            .count()
    };
    let (checked, cleared, focused) = (
        paint_i(true, false),
        paint_i(false, false),
        paint_i(false, true),
    );
    assert!(in_box(&checked, 96) > 100 && in_box(&cleared, 96) == 0);
    assert!(in_box(&focused, 150) > 20 && in_box(&cleared, 150) == 0);
    let beside = |rows: &[Vec<u8>]| {
        rows.iter()
            .map(|r| r[box_right as usize..].to_vec())
            .collect::<Vec<_>>()
    };
    assert_ne!(beside(&checked), beside(&cleared));

    let d_area = Area {
        x: 0,
        y: 0,
        width: 320,
        height: new_app_description_height(),
    };
    let d_rows = new_app_description_rows(d_area.height);
    let d_bar = new_app_description_scrollbar(d_area, d_rows + 4, 2);
    assert_eq!(
        (d_bar.visible, d_bar.total, d_bar.offset),
        (d_rows as i64, (d_rows + 4) as i64, 2)
    );
    assert!(
        d_bar.thumb().is_some()
            && new_app_description_scrollbar(d_area, d_rows, 0)
                .thumb()
                .is_none()
    );
    assert!(
        d_area.x + NEW_APP_TEXT_INSET + new_app_field_text_width(d_area, NewAppField::Description)
            <= d_bar.grip_area().x
    );
    assert!(
        d_bar.track_top >= d_area.y
            && d_bar.track_top + d_bar.track_height <= d_area.y + d_area.height
            && d_bar.grip_area().x >= d_area.x
            && d_bar.grip_area().x + d_bar.grip_area().width <= d_area.x + d_area.width
    );
    let mut ed = Editor::default();
    ed.try_insert_str("one\ntwo\nthree\nfour\nfive\nsix\nseven")
        .unwrap();
    let d_paint = painted_red_channel(d_area.width, d_area.height, |canvas| {
        render_new_app_description(
            canvas,
            &font,
            &NewAppForm {
                description: ed.clone(),
                description_scroll: 2,
                ..NewAppForm::default()
            },
            d_area,
            new_app_field_text_width(d_area, NewAppField::Description),
            false,
        );
    });
    let painted_bar = new_app_description_scrollbar(d_area, 7, 2);
    let (thumb_top, thumb_h) = painted_bar.thumb().unwrap();
    assert!(
        d_paint[(painted_bar.track_top + thumb_top + thumb_h.saturating_sub(1) / 2) as usize]
            [(painted_bar.x + scrollbar_width() / 2) as usize]
            > 0
    );

    let new_app_layout = picker_layout(
        sidebar,
        INITIAL_WIDTH,
        INITIAL_HEIGHT,
        true,
        &PickerGrid::every_backend(),
    );
    let f = new_app_layout.form.unwrap();
    let c = new_app_layout.card;
    for (area, expected) in [
        (f.location, ClickTarget::NewAppLocation),
        (f.title, ClickTarget::NewAppTitleField),
        (f.description, ClickTarget::NewAppDescriptionField),
        (f.interactive, ClickTarget::NewAppInteractive),
        (f.create, ClickTarget::CreateApp),
    ] {
        assert!(
            area.x >= c.x
                && area.y >= c.y
                && area.x + area.width <= c.x + c.width
                && area.y + area.height <= c.y + c.height
        );
        assert_eq!(
            test_click_target(center_of(area), 0, &[0, 1], false, true, true),
            Some(expected)
        );
    }
    assert!(
        f.location.y == f.title.y
            && f.location.height == f.title.height
            && f.location.x + f.location.width <= f.title.x
    );
    assert!(f.title.width * 2 >= f.location.width * 4);
    assert!(
        f.title.y + f.title.height <= f.description.y
            && f.description.y + f.description.height <= f.interactive.y
    );
    let first_row = new_app_layout
        .options
        .iter()
        .map(|(_, a)| a.y)
        .min()
        .unwrap();
    let last_row = new_app_layout
        .options
        .iter()
        .map(|(_, a)| a.y + a.height)
        .max()
        .unwrap();
    assert!(f.interactive.y + f.interactive.height <= first_row && f.create.y >= last_row);
    let (choice0, tile0) = new_app_layout.options[0];
    assert_eq!(
        test_click_target(center_of(tile0), 0, &[0, 1], false, true, true),
        Some(match choice0 {
            PickerChoice::Single(model) => ClickTarget::ChooseAgent(model),
            PickerChoice::Mixed => ClickTarget::ChooseMixed,
        })
    );
    assert_eq!(
        test_click_target(
            (40.0, f64::from(new_app_top() + new_app_height() / 2)),
            0,
            &[0, 1],
            false,
            true,
            true
        ),
        Some(ClickTarget::CancelPicker)
    );

    for height in [360, 240, 200, 120] {
        let squeezed = picker_layout(
            sidebar,
            INITIAL_WIDTH,
            height,
            true,
            &PickerGrid::every_backend(),
        );
        let sf = squeezed.form.unwrap();
        let top_tile = squeezed.options.iter().map(|(_, a)| a.y).min().unwrap();
        assert!(
            sf.location.height >= 1
                && sf.location.width >= 1
                && sf.title.height >= 1
                && sf.description.height >= 1
                && sf.interactive.height >= 1
        );
        assert!(
            sf.title.y + sf.title.height <= sf.description.y
                && sf.description.y + sf.description.height <= sf.interactive.y
                && sf.interactive.y + sf.interactive.height <= top_tile
        );
    }

    let grids = [
        BTreeSet::from(Backend::ALL),
        BTreeSet::from([Backend::Claude]),
        BTreeSet::from([Backend::Codex, Backend::Gemini]),
        BTreeSet::new(),
    ]
    .map(|enabled| PickerGrid::offering(&enabled));
    for grid in &grids {
        let layout = picker_layout(sidebar, 640, 480, false, grid);
        assert!(
            layout.card.x >= sidebar
                && layout.card.x + layout.card.width <= 640
                && layout.card.y >= 0
                && layout.card.y + layout.card.height <= 480
        );
        assert_eq!(
            layout.options.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            grid.choices().collect::<Vec<_>>()
        );
        assert_eq!(layout.row_headings.len(), grid.rows().len());
        for (i, &(choice, area)) in layout.options.iter().enumerate() {
            assert!(
                area.x >= layout.card.x
                    && area.x + area.width <= layout.card.x + layout.card.width
                    && area.y >= layout.card.y
                    && area.y + area.height <= layout.card.y + layout.card.height
                    && area.width > 0
                    && area.height > 0
            );
            let (row, col) = grid.cell(choice).unwrap();
            let (heading, baseline, _) = layout.row_headings[row];
            assert_eq!(heading, grid.rows()[row].heading);
            assert!(baseline > layout.card.y && baseline <= area.y);
            if col > 0 {
                let (_, left) = layout.options[i - 1];
                assert!(left.x + left.width <= area.x);
            }
            for (_, other) in layout.options.iter().take(i) {
                assert!(
                    other.x + other.width <= area.x
                        || area.x + area.width <= other.x
                        || other.y + other.height <= area.y
                        || area.y + area.height <= other.y
                );
            }
        }
    }
}

#[test]
fn headless_narrow_header_and_maintainer_review_pr() {
    seeddesk_test_seal::seal_test!();

    let mut narrow = crate::frontend::headless::HeadlessMutator::open_with_providers();
    narrow.focus();
    let idx = narrow.store_chat("00000000000000000000000000000058");
    narrow.mutator.transition_active_chat(Some(idx));
    narrow.resize(640, 480);
    narrow.draw();
    // The narrow header keeps Settings in the panel its compact control
    // opens, and the panel stays while the card dropped from it stands.
    let settings = narrow.mutator.chat_settings_control_area();
    assert_ne!(
        narrow.mutator.click_target(center_of(settings)),
        Some(ClickTarget::ChatSettings)
    );
    let toggle = narrow
        .mutator
        .header_toggle_area_now()
        .expect("a narrow header has a compact control");
    narrow.click_area(toggle);
    assert_eq!(
        narrow.mutator.click_target(center_of(settings)),
        Some(ClickTarget::ChatSettings)
    );
    narrow.click_area(settings);
    assert!(narrow.mutator.chat_settings_menu.is_some());
    assert!(narrow.mutator.header_panel_shown());
    narrow.press_key(Keysym::Escape, None);
    assert!(narrow.mutator.chat_settings_menu.is_none());
    narrow.press_key(Keysym::Escape, None);
    assert!(!narrow.mutator.header_panel_shown());
    let new_app = new_app_button_area(narrow.mutator.sidebar_width);
    assert_eq!(
        narrow.mutator.click_target(center_of(new_app)),
        Some(ClickTarget::NewApp)
    );
    narrow.click_area(new_app);
    assert!(narrow.mutator.new_app.is_some());
    narrow.keep_frame("wrapped header keeps sidebar New App reachable");

    let mut maintainer = crate::frontend::headless::HeadlessMutator::open_with_providers();
    maintainer.focus();
    maintainer.turn_on_maintainer_mode();
    maintainer.resize(1920, 1080);
    let idx2 = maintainer.store_chat("00000000000000000000000000000059");
    maintainer.mutator.transition_active_chat(Some(idx2));
    maintainer.draw();
    assert_eq!(maintainer.mutator.sidebar_width, DEFAULT_SIDEBAR_WIDTH);
    let review_pr = review_pr_button_area(maintainer.mutator.sidebar_width);
    assert!(maintainer
        .mutator
        .window_inventory()
        .nodes
        .iter()
        .any(|node| node.role == "button" && node.label == "Review PR…"));
    let drawn: Vec<_> = maintainer
        .mutator
        .shown_text
        .shown
        .lines()
        .iter()
        .filter(|line| review_pr.contains(f64::from(line.left), f64::from(line.baseline) - 1.0))
        .map(|line| (line.text.to_string(), line.whole.is_some()))
        .collect();
    assert_eq!(drawn, [("Review PR…".to_owned(), false)]);
    assert!(chat_list_top(true) > review_pr.y + review_pr.height);
    let first_row = (
        f64::from(maintainer.mutator.sidebar_width / 2),
        f64::from(chat_list_row_top(0, 0, true) + chat_row_height() / 2),
    );
    assert_eq!(
        maintainer.mutator.click_target(first_row),
        Some(ClickTarget::Chat(idx2))
    );
    maintainer.click_area(review_pr);
    assert!(maintainer.mutator.review_pr.is_some());
    maintainer.keep_frame("Review PR… stands whole under New App in Maintainer Mode");
}

#[test]
fn every_open_question_or_confirmation_card_shows_the_yellow_sidebar_sign() {
    seeddesk_test_seal::seal_test!();
    use crate::questions::{
        Question, QuestionCard, QuestionOption, QuestionOrigin, QuestionRouting, QuestionState,
    };

    let mut window = crate::frontend::headless::HeadlessMutator::open();
    let active_id = "0000000000000000000000000000009a";
    let other_id = "0000000000000000000000000000009b";
    let parent_id = "0000000000000000000000000000009c";
    let active = window.store_chat(active_id);
    let other = window.store_chat(other_id);
    window.mutator.select_chat(active);
    window.resize(INITIAL_WIDTH, 700);
    window.draw();

    let leading_yellow_pixels = |window: &mut crate::frontend::headless::HeadlessMutator,
                                 index: usize| {
        window.mutator.frames.invalidate();
        window.draw();
        let top = window
            .mutator
            .chat_row_top(index)
            .expect("the chat row is painted in the sidebar");
        let slot = Area {
            x: SIDEBAR_PADDING,
            y: top,
            width: CHAT_ROW_TEXT_LEFT,
            height: chat_row_height(),
        };
        window
            .window_frame()
            .count_color(Some(slot), pending_confirmation_color(), 0)
    };
    let leading_fact = |window: &crate::frontend::headless::HeadlessMutator, index: usize| {
        let entry = &window.mutator.chats[index];
        let leading = chat_leading_indicator(
            entry.awaits_person_card(),
            window.mutator.archive_open,
            entry.chat.archived,
            entry.workspace_is_unreclaimed(),
            entry.candidate_advisory().is_some(),
            entry.chat.excuse.is_some(),
        );
        crate::chat_row_facts(entry, None, None, leading, now_unix_ms(), None)
            .into_iter()
            .next()
            .map(|fact| fact.text)
    };

    assert_eq!(leading_yellow_pixels(&mut window, active), 0);
    assert_eq!(leading_yellow_pixels(&mut window, other), 0);

    let plain_question = || Question {
        id: "choice".to_owned(),
        header: "Choice".to_owned(),
        text: "Keep the existing layout?".to_owned(),
        options: vec![QuestionOption {
            label: "Yes".to_owned(),
            description: "Keep it as is.".to_owned(),
        }],
    };
    let provider_question = |origin: QuestionOrigin| QuestionCard {
        key: "provider-q".to_owned(),
        connection: "conn".to_owned(),
        thread: "thread".to_owned(),
        turn: "turn".to_owned(),
        item: "item".to_owned(),
        delegated: false,
        origin,
        questions: vec![plain_question()],
        state: QuestionState::Pending,
        reply: None,
        replied_at_unix_ms: None,
        routing: QuestionRouting::default(),
        wishlist: None,
        dependency_approval: None,
    };
    let wishlist_entry = crate::harness_wishlist::WishlistStore::open(
        &window.mutator.chat_store.shared_state_directory,
    )
    .unwrap()
    .add(
        crate::harness_wishlist::Contributor::chat(parent_id),
        "Show sidebar badge for open questions",
        "Open questions were easy to miss in the sidebar.",
        "Show the yellow exclamation badge for every open question card.",
        "Every question card kind raises the sidebar badge.",
    )
    .unwrap();
    let wishlist_card = QuestionCard::asked_for_wishlist_entry(
        &wishlist_entry,
        "Show the yellow badge for every open question card.",
        1,
    )
    .unwrap();
    let dependency_card =
        QuestionCard::asked_for_dependency(crate::dependency_approvals::Release {
            name: "alpha".to_owned(),
            version: "1.2.3".to_owned(),
            checksum: "a".repeat(64),
            criteria: "safe-to-run".to_owned(),
            reason: "Reviewed all files in the fixture archive.".to_owned(),
        })
        .unwrap();
    let mut escalated =
        QuestionCard::asked_with_tool(vec![plain_question()], false, Some(parent_id.to_owned()))
            .unwrap();
    escalated.routing.holder = None;

    for (label, card) in [
        (
            "ask_question",
            QuestionCard::asked_with_tool(vec![plain_question()], false, None).unwrap(),
        ),
        ("escalated ask_question", escalated),
        (
            "provider blocking request",
            provider_question(QuestionOrigin::Request {
                request_id: serde_json::json!(1),
                blocking: true,
            }),
        ),
        (
            "provider non-blocking request",
            provider_question(QuestionOrigin::Request {
                request_id: serde_json::json!(2),
                blocking: false,
            }),
        ),
        (
            "provider async question",
            provider_question(QuestionOrigin::AsyncMessage),
        ),
        ("wishlist implementation card", wishlist_card),
        ("dependency approval card", dependency_card),
    ] {
        for index in [other, active] {
            window.mutator.chats[index].shared.questions = vec![card.clone()];
            assert!(
                leading_yellow_pixels(&mut window, index) > 40,
                "{label} on chat {index} must draw the yellow (!) leading indicator"
            );
            assert_eq!(
                leading_fact(&window, index).as_deref(),
                Some("A card in this chat is waiting for your answer"),
                "{label} hover card explains the waiting question card"
            );
            window.mutator.chats[index].shared.questions.clear();
            assert_eq!(
                leading_yellow_pixels(&mut window, index),
                0,
                "clearing {label} on chat {index} removes the yellow (!) leading indicator"
            );
        }
    }

    // A question held by another chat waits on that chat, not the person.
    window.mutator.chats[other].shared.questions = vec![QuestionCard::asked_with_tool(
        vec![plain_question()],
        false,
        Some(parent_id.to_owned()),
    )
    .unwrap()];
    assert_eq!(leading_yellow_pixels(&mut window, other), 0);

    // Every closed question state clears the yellow (!).
    let mut closing = QuestionCard::asked_with_tool(vec![plain_question()], false, None).unwrap();
    for state in [
        QuestionState::Sending,
        QuestionState::Answered,
        QuestionState::Cancelled,
        QuestionState::Withdrawn,
        QuestionState::Disconnected,
        QuestionState::Unconfirmed,
    ] {
        closing.state = state;
        window.mutator.chats[other].shared.questions = vec![closing.clone()];
        assert_eq!(
            leading_yellow_pixels(&mut window, other),
            0,
            "non-pending question state {:?} must not keep the yellow (!)",
            window.mutator.chats[other].shared.questions[0].state
        );
    }

    // An excused chat with a waiting question still raises the yellow (!).
    window.mutator.chats[other].chat.excuse = Some(ChatExcuse::Forever);
    window.mutator.chats[other].shared.questions =
        vec![QuestionCard::asked_with_tool(vec![plain_question()], false, None).unwrap()];
    assert!(leading_yellow_pixels(&mut window, other) > 40);
    window.mutator.chats[other].chat.excuse = None;

    // Archived or deleting chats do not raise the yellow (!) for stale questions,
    // leaving Archive view's unreclaimed-workspace warning visible.
    window.mutator.chats[other].chat.archived = true;
    assert!(!window.mutator.chats[other].awaits_person_card());
    assert_eq!(
        chat_leading_indicator(
            window.mutator.chats[other].awaits_person_card(),
            true,
            window.mutator.chats[other].chat.archived,
            true,
            false,
            false,
        ),
        ChatLeadingIndicator::ArchivedWorkspaceWarning
    );
    window.mutator.chats[other].chat.archived = false;
    window.mutator.chats[other].chat.deleting = true;
    assert!(!window.mutator.chats[other].awaits_person_card());
    window.mutator.chats[other].chat.deleting = false;
    window.mutator.chats[other].shared.questions.clear();

    // Window-control confirmation cards also raise the yellow (!) until confirmed or dismissed.
    window.mutator.chats[other].shared.window_control = Some(
        super::headless::window_awaiting_confirmation("0000000000000000000000000000d001", 11, 2),
    );
    assert!(leading_yellow_pixels(&mut window, other) > 40);
    assert_eq!(
        leading_fact(&window, other).as_deref(),
        Some("A card in this chat is waiting for your press")
    );
    window.mutator.chats[other]
        .shared
        .window_control
        .as_mut()
        .unwrap()
        .pending = None;
    assert_eq!(leading_yellow_pixels(&mut window, other), 0);
}

#[test]
fn the_changes_card_and_the_picker_keep_their_lines_apart_at_every_text_size() {
    let font = test_font();
    // Where a line's glyphs reach, from its baseline: no glyph of the
    // interface face is taller than its size or deeper than a third of it.
    let reach = |size: f32, baseline: i32| {
        (
            baseline - size.ceil() as i32,
            baseline + (size / 3.0).ceil() as i32,
        )
    };
    let mut painted = Vec::new();
    for size in seeddesk_ui::appearance::TextSize::CHECKED {
        let _restore = crate::frontend::headless::RestoreAppearance::with_text_size(size);
        let scale = size.percent() as f32 / 100.0;
        let panel = test_changed_files_panel();
        let layout = changed_files_layout(DEFAULT_SIDEBAR_WIDTH, 1400, 900);
        let lines = changed_files_drawn_lines(&font, layout, &panel);
        assert_eq!(lines.len(), 5);
        for (line, sizes) in lines.iter().zip([
            &[21.0, 13.0, 13.0][..],
            &[13.0],
            &[12.0, 13.0, 12.0, 12.0],
            &[12.0, 13.0, 12.0, 12.0],
            &[12.0, 13.0, 12.0],
        ]) {
            for (cell, designed) in line.cells.iter().zip(sizes) {
                assert!(
                    (cell.size - designed * scale).abs() < 0.01,
                    "{:?} is written at {} at {}",
                    cell.drawn,
                    cell.size,
                    size.label()
                );
                let (_, bottom) = reach(cell.size, line.baseline());
                assert!(
                    bottom <= line.band.y + line.band.height,
                    "{cell:?} {line:?}"
                );
            }
            for pair in line.cells.windows(2) {
                assert!(
                    pair[0].x as f32 + text_width(&font, &pair[0].drawn, pair[0].size)
                        <= pair[1].x as f32,
                    "{:?} runs into {:?} at {}",
                    pair[0].drawn,
                    pair[1].drawn,
                    size.label()
                );
            }
        }
        painted.push(
            lines[0]
                .cells
                .iter()
                .map(|cell| cell.drawn.clone())
                .collect::<Vec<_>>(),
        );

        for height in 1..=crate::frontend::headless::DESK_WINDOW_SIZE.1 as i32 / 4 {
            let tile = picker_tile_text(height);
            let mut above = tile.dots_top.map_or(0, |top| top + 10);
            for (size, baseline) in [Some(tile.headline), tile.subhead, tile.description]
                .into_iter()
                .flatten()
            {
                // Capitals stand seven tenths of the size over the baseline.
                assert!(
                    baseline - (size * 0.7) as i32 >= above && baseline <= height,
                    "{height}: {tile:?}"
                );
                above = baseline;
            }
        }
        let tall = picker_tile_text(seeddesk_ui::appearance::metric(90));
        assert!(tall.description.is_some() && tall.dots_top.is_some());
        assert!((tall.headline.0 - 17.0 * scale).abs() < 0.01);
        assert_eq!(tall.headline.1, seeddesk_ui::appearance::metric(42));
    }
    for heading in painted {
        assert_eq!(heading, ["3 changed files", "+1058", "-22"]);
    }

    let mut panel = test_changed_files_panel();
    panel.files.retain(|file| file.lines.is_none());
    assert_eq!(
        changed_files_line_text(&panel, 0).as_deref(),
        Some("1 changed file"),
        "a card of binary files alone has no lines to add up"
    );
}

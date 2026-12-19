use super::*;
use crate::frontend::chat_catalog::HeldHistoryReads;
use crate::frontend::headless::HeadlessMutator;

const IDENTITY: &str = "0000000000000000000000000000003c";

fn answer(turn: usize, prefix: &str) -> TranscriptRecord {
    test_final_record(
        format!("{prefix}-{turn}"),
        format!("{prefix} answer {turn:04} {}", "x".repeat(1024)),
        Some(turn as u64 + 2),
    )
}

fn long_chat(window: &mut HeadlessMutator) -> usize {
    let mut records = vec![test_user_record(
        Some("original-opening"),
        "This is the original opening, before every later answer.",
        Some(1),
    )];
    records.extend((0..1224).map(|turn| answer(turn, "initial")));
    window.store_recorded_chat(&test_created_record(IDENTITY, 1), &records)
}

fn complete_read(window: &mut HeadlessMutator, held: &HeldHistoryReads) {
    let mut completed = false;
    loop {
        window.mutator.poll_transcript_restores();
        let Some(read) = held.try_take() else {
            break;
        };
        read.complete();
        completed = true;
    }
    assert!(completed, "the window admitted a durable history read");
}

fn layout_chat(window: &HeadlessMutator, chat: &Chat) -> std::sync::Arc<TranscriptLayout> {
    layout_transcript(
        &window.mutator.font,
        chat,
        window.mutator.sidebar_width,
        window.mutator.transcript_width(),
        window.mutator.question_transcript_height(),
        window.mutator.transcript_top(),
        false,
        None,
        window.mutator.field_rows(),
        window.mutator.scale,
    )
}

fn layout(window: &HeadlessMutator, index: usize) -> std::sync::Arc<TranscriptLayout> {
    layout_chat(window, &window.mutator.chats[index].chat)
}

fn visible_message(window: &HeadlessMutator, index: usize) -> (Option<String>, String) {
    let chat = &window.mutator.chats[index].chat;
    let layout = layout(window, index);
    let (first, _) = layout
        .visible_blocks(layout.offset_from_end(chat.scroll))
        .find(|(block, _)| *block < layout.blocks.len())
        .unwrap();
    let block = &layout.blocks[first];
    assert!(
        !block
            .lines
            .iter()
            .any(|line| line.text.contains("Loading message")),
        "the requested message is actually laid out"
    );
    (block.message.item_id.clone(), block.message.text.clone())
}

#[track_caller]
fn drain_shared_tail(window: &mut HeadlessMutator, index: usize) {
    while window.mutator.chats[index]
        .shared
        .tail
        .has_immediate_work()
        .unwrap()
    {
        window.mutator.poll_shared_tail_at(index);
        window.mutator.chats[index].chat.reconcile_core_projection();
    }
}

fn append(window: &mut HeadlessMutator, index: usize, prefix: &str, count: usize) {
    let mut recorder = window.mutator.chat_store.open_recorder(IDENTITY).unwrap();
    for turn in 0..count {
        recorder.record(&answer(turn, prefix)).unwrap();
    }
    drop(recorder);
    drain_shared_tail(window, index);
}

pub(super) fn check_opening_and_middle_stay_visible() {
    let held = HeldHistoryReads::enter();
    let mut window = HeadlessMutator::open();
    let index = long_chat(&mut window);
    window.mutator.select_chat(index);
    window.mutator.jump_transcript(TranscriptEnd::Top);
    complete_read(&mut window, &held);
    let opening = visible_message(&window, index);
    assert_eq!(opening.0.as_deref(), Some("original-opening"));
    assert_eq!(
        opening.1,
        "This is the original opening, before every later answer."
    );
    let core_base = window.mutator.chats[index].chat.core.transcript_base;
    assert!(core_base > 0);
    window.mutator.chats[index].chat.selection =
        Some(LineSelection::begin(TextPosition { line: 0, byte: 0 }));
    append(
        &mut window,
        index,
        "later-top",
        crate::conversation::MAX_RETAINED_TRANSCRIPT_MESSAGES + 16,
    );
    assert_eq!(visible_message(&window, index), opening);
    assert!(window.mutator.chats[index].chat.selection.is_some());
    assert!(window.mutator.chats[index].chat.core.transcript_base > core_base);

    window.mutator.request_history_window(
        index,
        crate::HistoryAnchor {
            message: 560,
            byte: 0,
        },
    );
    complete_read(&mut window, &held);
    window.mutator.scroll_transcript(33);
    let middle = visible_message(&window, index);
    let scroll = window.mutator.chats[index].chat.scroll;
    assert_eq!(middle.0.as_deref(), Some("initial-559"));
    append(&mut window, index, "later-middle", 8);
    assert_eq!(visible_message(&window, index), middle);
    assert_eq!(window.mutator.chats[index].chat.scroll, scroll);
    window.mutator.jump_transcript(TranscriptEnd::Bottom);
    let chat = &window.mutator.chats[index].chat;
    assert_eq!(chat.scroll, TranscriptScroll::Newest);
    assert!(chat.history_navigation.is_some() && chat.history_window.is_none());
    let layout = layout(&window, index);
    assert!(layout
        .visible_blocks(layout.offset_from_end(chat.scroll))
        .any(|(block, _)| layout
            .blocks
            .get(block)
            .is_some_and(|b| b.message.text.starts_with("later-middle answer 0007"))));
}

#[test]
fn history_paging_opening_middle_edges_thumb_and_search() {
    seeddesk_test_seal::seal_test!();
    {
        let held = HeldHistoryReads::enter();
        let mut window = HeadlessMutator::open();
        let index = long_chat(&mut window);
        window.mutator.select_chat(index);

        complete_read(&mut window, &held);
        let chat = &window.mutator.chats[index].chat;
        assert_eq!(chat.scroll, TranscriptScroll::Newest);
        assert!(chat.history_window.is_none());
        assert_eq!(chat.history_navigation.as_ref().unwrap().rows.len(), 1225);
        let total = window
            .mutator
            .scrollbar(ScrollBand::Transcript)
            .unwrap()
            .total;

        // 2. Scrolling inside already-retained recent text admits no history read.
        let initial = layout(&window, index);
        let recent_top = initial.held_at(initial.maximum_scroll() - 80);
        window.mutator.chats[index].chat.scroll = recent_top;
        for _ in 0..8 {
            window.mutator.scroll_transcript(-33);
            assert!(window.mutator.chats[index].chat.history_request.is_none());
            assert!(held.try_take().is_none());
            assert_eq!(
                window
                    .mutator
                    .scrollbar(ScrollBand::Transcript)
                    .unwrap()
                    .total,
                total
            );
        }
        for _ in 0..8 {
            window.mutator.scroll_transcript(33);
        }
        assert_eq!(window.mutator.chats[index].chat.scroll, recent_top);

        window.mutator.jump_transcript(TranscriptEnd::Top);
        complete_read(&mut window, &held);
        let bar = window.mutator.scrollbar(ScrollBand::Transcript).unwrap();
        assert_eq!(bar.total, total);
        window.mutator.drag_scrollbar(
            ScrollbarDrag {
                band: ScrollBand::Transcript,
                grip: 0.0,
            },
            (
                f64::from(bar.x),
                f64::from(bar.track_top) + f64::from(bar.track_height) * 0.5,
            ),
        );
        complete_read(&mut window, &held);
        let message = match window.mutator.chats[index].chat.scroll {
            TranscriptScroll::Held { message, .. } => message,
            TranscriptScroll::Newest => panic!("midpoint must be historical"),
        };
        assert!((500..750).contains(&message), "{message}");
        window
            .mutator
            .request_history_window(index, crate::HistoryAnchor { message, byte: 500 });
        assert!(held.try_take().is_none());
        assert!(matches!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Held { pixels, .. } if pixels > 0
        ));
        assert_eq!(
            window
                .mutator
                .scrollbar(ScrollBand::Transcript)
                .unwrap()
                .total,
            total
        );

        // 4. Crossing lower/upper page edges preserves exact wheel step; Find jumps to durable opening.
        window.mutator.request_history_window(
            index,
            crate::HistoryAnchor {
                message: 64,
                byte: 0,
            },
        );
        complete_read(&mut window, &held);
        let page = layout(&window, index);
        let before = page.held_at(page.maximum_scroll() - 10);
        window.mutator.chats[index].chat.scroll = before;
        let expected = page.held_at(page.maximum_scroll() + 30);
        window.mutator.scroll_transcript(40);
        assert!(window.mutator.chats[index].chat.history_request.is_some());
        complete_read(&mut window, &held);
        assert_eq!(window.mutator.chats[index].chat.scroll, expected);
        assert_eq!(
            window
                .mutator
                .scrollbar(ScrollBand::Transcript)
                .unwrap()
                .total,
            total
        );
        window.mutator.scroll_transcript(-40);
        assert_eq!(window.mutator.chats[index].chat.scroll, before);

        let current = layout(&window, index);
        let top = current.base;
        window.mutator.chats[index].chat.scroll = current.held_at(0);
        assert!(
            window
                .mutator
                .scrollbar(ScrollBand::Transcript)
                .unwrap()
                .offset
                > 0
        );
        window.mutator.scroll_transcript(-37);
        window.mutator.scroll_transcript(-41);
        complete_read(&mut window, &held);
        assert_eq!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Held {
                message: top,
                pixels: -78
            }
        );
        window.mutator.scroll_transcript(78);
        assert_eq!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Held {
                message: top,
                pixels: 0
            }
        );

        window.mutator.find_jump = Some(crate::frontend::chat_search::FindJump {
            identity: IDENTITY.to_owned(),
            query: "original opening".to_owned(),
            ordinal: 0,
            byte: 0,
        });
        window.mutator.finish_find_jump();
        complete_read(&mut window, &held);
        window.mutator.finish_find_jump();
        assert_eq!(
            visible_message(&window, index).0.as_deref(),
            Some("original-opening")
        );
        assert!(window.mutator.find.as_ref().unwrap().current().is_some());
    }

    // 5. Opening and middle remain pinned across live appends past MAX_RETAINED_TRANSCRIPT_MESSAGES.
    check_opening_and_middle_stay_visible();
}

#[test]
fn history_read_fencing_supersession_failure_and_corrupt_cache() {
    use std::io::Write as _;
    seeddesk_test_seal::seal_test!();

    // 1. Default headless reads wait for explicit completion; superseded read returns index;
    //    failures are cached until source changes or Top retries.
    {
        let mut window = HeadlessMutator::open();
        let index = long_chat(&mut window);
        window.mutator.select_chat(index);
        window.mutator.jump_transcript(TranscriptEnd::Top);
        window.mutator.poll_transcript_restores();
        let read = window.history_read().expect("queued read");
        for _ in 0..3 {
            window.settle();
        }
        assert!(window.mutator.chats[index].chat.history_window.is_none());
        window.mutator.request_history_window(
            index,
            crate::HistoryAnchor {
                message: 700,
                byte: 0,
            },
        );
        read.complete();
        window.mutator.poll_transcript_restores();
        assert!(window.mutator.chats[index].chat.history_window.is_none());
        let newer = window.history_read().unwrap();
        assert!(newer.cached_horizon().is_some_and(|horizon| horizon > 0));
        newer.complete();
        window.mutator.poll_transcript_restores();
        assert_eq!(
            window.mutator.chats[index]
                .chat
                .history_window
                .as_ref()
                .unwrap()
                .anchor
                .message,
            700
        );
        while let Some(r) = window.history_read() {
            r.complete();
            window.mutator.poll_transcript_restores();
        }

        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        window.mutator.jump_transcript(TranscriptEnd::Top);
        window.mutator.poll_transcript_restores();
        window
            .history_read()
            .unwrap()
            .fail("persistent read refusal");
        window.mutator.poll_transcript_restores();
        let notice = window.mutator.notice.clone();
        assert!(window.mutator.chats[index].chat.history_failure.is_some());
        for pixels in [-20, -40, -60] {
            window.mutator.scroll_transcript(pixels);
            window.mutator.poll_transcript_restores();
            assert!(window.history_read().is_none());
            assert_eq!(window.mutator.notice, notice);
        }
        window.mutator.chats[index].shared.tail.committed_position += 1;
        window.mutator.scroll_transcript(-20);
        window.mutator.poll_transcript_restores();
        window.history_read().unwrap().fail("still refused");
        window.mutator.poll_transcript_restores();
        window.mutator.jump_transcript(TranscriptEnd::Top);
        window.mutator.poll_transcript_restores();
        assert!(window.history_read().is_some());
    }

    // 2. Top preempts whole-chat measurement, redraws while agent streams, rejects stale/failed/
    //    other-chat/replaced-inode replies without mutating view or file.
    {
        let held = HeldHistoryReads::enter();
        let mut window = HeadlessMutator::open();
        let index = long_chat(&mut window);
        let other = window.store_recorded_chat(
            &test_created_record("0000000000000000000000000000004c", 1),
            &[test_user_record(
                Some("other"),
                "another conversation",
                Some(1),
            )],
        );
        window.attach_host(index);
        window.mutator.select_chat(index);
        window.mutator.poll_transcript_restores();
        let measuring = held.try_take().expect("initial whole-chat measurement");
        assert!(measuring.measures_whole_chat());

        // Top interrupts measurement without error, loads page first, then re-measures whole chat.
        window.mutator.jump_transcript(TranscriptEnd::Top);
        window.mutator.poll_transcript_restores();
        measuring.complete();
        window.mutator.poll_transcript_restores();
        assert!(window.mutator.notice.is_none());
        assert_eq!(window.mutator.chats[index].chat.history_failure, None);
        let page = held.try_take().expect("Top page read");
        assert!(!page.measures_whole_chat());
        page.complete();
        window.mutator.poll_transcript_restores();
        assert_eq!(
            visible_message(&window, index).0.as_deref(),
            Some("original-opening")
        );
        window.mutator.poll_transcript_restores();
        let again = held.try_take().expect("re-measure whole chat");
        assert!(again.measures_whole_chat());
        again.complete();
        window.mutator.poll_transcript_restores();
        assert!(window.mutator.chats[index]
            .chat
            .history_navigation
            .is_some());

        // Streaming agent with thinking_step still dirties frames on Top, mark, and cached Top jumps.
        window.mutator.chats[index].chat.status = ChatStatus::Streaming;
        window.mutator.animate_thinking();
        assert!(window.mutator.thinking_step.is_some());
        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        window.draw();
        let mark = window.mutator.chats[index]
            .chat
            .core
            .transcript_mark_entries()
            .map(|(m, _)| m)
            .next()
            .unwrap();
        let before_scroll = window.mutator.chats[index].chat.scroll;
        window.mutator.show_transcript_message(mark);
        window.draw();
        complete_read(&mut window, &held);
        assert_ne!(window.mutator.chats[index].chat.scroll, before_scroll);
        assert!(window.mutator.frames.is_dirty());
        window.draw();
        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        window.draw();
        window.mutator.jump_transcript(TranscriptEnd::Top);
        window.mutator.poll_transcript_restores();
        assert!(window.mutator.frames.is_dirty());
        window.mutator.chats[index].chat.status = ChatStatus::Ready;

        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        window.mutator.chats[index].chat.history_window = None;
        window.mutator.jump_transcript(TranscriptEnd::Top);
        window.mutator.poll_transcript_restores();
        let old_top = held.take();
        old_top.complete();
        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        window.mutator.poll_transcript_restores();
        assert_eq!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Newest
        );
        assert!(window.mutator.chats[index].chat.history_window.is_none());

        window.mutator.jump_transcript(TranscriptEnd::Top);
        complete_read(&mut window, &held);
        let before = visible_message(&window, index);
        window.mutator.request_history_window(
            index,
            crate::HistoryAnchor {
                message: 700,
                byte: 0,
            },
        );
        window.mutator.poll_transcript_restores();
        held.take().complete();
        window.mutator.find_jump = Some(crate::frontend::chat_search::FindJump {
            identity: IDENTITY.to_owned(),
            query: "original opening".to_owned(),
            ordinal: 0,
            byte: 0,
        });
        window.mutator.finish_find_jump();
        window.mutator.poll_transcript_restores();
        assert_eq!(visible_message(&window, index), before);

        let bytes = std::fs::read(window.mutator.chat_store.log_path(IDENTITY)).unwrap();
        window.mutator.request_history_window(
            index,
            crate::HistoryAnchor {
                message: 700,
                byte: 0,
            },
        );
        window.mutator.poll_transcript_restores();
        held.take().fail("injected history read failure");
        window.mutator.poll_transcript_restores();
        assert_eq!(visible_message(&window, index), before);
        assert!(window
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .contains("injected history read failure"));
        assert_eq!(
            std::fs::read(window.mutator.chat_store.log_path(IDENTITY)).unwrap(),
            bytes
        );

        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        window.mutator.jump_transcript(TranscriptEnd::Top);
        window.mutator.poll_transcript_restores();
        held.take().complete();
        window.mutator.select_chat(other);
        window.mutator.poll_transcript_restores();
        assert_eq!(window.mutator.active_chat, Some(other));
        assert!(window.mutator.chats[index].chat.history_lifetime.is_none());

        window.mutator.select_chat(index);
        window.mutator.jump_transcript(TranscriptEnd::Top);
        window.mutator.poll_transcript_restores();
        held.take().complete();
        window.mutator.chats[index].shared.tail.inode += 1;
        window.mutator.poll_transcript_restores();
        assert!(window.mutator.chats[index].chat.history_window.is_none());
    }

    // 3. Second Top on unchanged corrupt history parses no records again; file growth re-parses.
    {
        let mut window = HeadlessMutator::open();
        let index = window.store_recorded_chat(
            &test_created_record(IDENTITY, 1),
            &[test_user_record(
                Some("opening"),
                "The opening remains readable.",
                Some(1),
            )],
        );
        let path = window.mutator.chat_store.log_path(IDENTITY);
        let mut writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writer.write_all(b"{broken}\n").unwrap();
        window.mutator.select_chat(index);
        let settle = |window: &mut HeadlessMutator| {
            for _ in 0..4 {
                window.mutator.poll_transcript_restores();
                let Some(read) = window.history_read() else {
                    return;
                };
                read.complete();
            }
            panic!("reads never settled");
        };
        window.mutator.jump_transcript(TranscriptEnd::Top);
        settle(&mut window);
        assert!(window.mutator.chats[index]
            .chat
            .history_index
            .as_ref()
            .unwrap()
            .corrupt_at
            .is_some());
        let parsed = crate::history_records_parsed_for_test();
        window.mutator.jump_transcript(TranscriptEnd::Top);
        window.mutator.poll_transcript_restores();
        let retry = window.history_read().unwrap();
        assert!(retry.cached_horizon().is_some());
        retry.complete();
        settle(&mut window);
        assert_eq!(crate::history_records_parsed_for_test(), parsed);
        assert_eq!(
            window.mutator.chats[index].chat.reader_messages()[0].text,
            "The opening remains readable."
        );
        writer.write_all(b"\n").unwrap();
        window.mutator.jump_transcript(TranscriptEnd::Top);
        window.mutator.poll_transcript_restores();
        window.history_read().unwrap().complete();
        settle(&mut window);
        assert!(crate::history_records_parsed_for_test() > parsed);
    }
}

#[test]
fn large_message_portions_utf8_copy_and_live_streaming_growth() {
    seeddesk_test_seal::seal_test!();
    // 1. Long UTF-8 opening (> MAX_RETAINED_MESSAGE_BYTES) can be found & copied accurately.
    {
        let held = HeldHistoryReads::enter();
        let mut window = HeadlessMutator::open();
        let selected = "original bytes 猫🚀";
        let opening = format!("{}\n{selected}\n", "é猫".repeat(60000));
        let byte = opening.find(selected).unwrap();
        assert!(byte > MAX_RETAINED_MESSAGE_BYTES);
        let index = window.store_recorded_chat(
            &test_created_record(IDENTITY, 1),
            &[test_user_record(
                Some("long-opening"),
                opening.clone(),
                Some(1),
            )],
        );
        window.mutator.select_chat(index);
        window.mutator.find_jump = Some(crate::frontend::chat_search::FindJump {
            identity: IDENTITY.to_owned(),
            query: selected.to_owned(),
            ordinal: 0,
            byte,
        });
        window.mutator.finish_find_jump();
        complete_read(&mut window, &held);
        window.mutator.finish_find_jump();
        let layout = layout(&window, index);
        let portion = &window.mutator.chats[index]
            .chat
            .history_window
            .as_ref()
            .unwrap()
            .portions[0];
        assert_eq!(layout.blocks[0].message.text, opening[portion.clone()]);
        assert!(portion.start <= byte && portion.end > byte);
        let line = layout
            .text_lines()
            .position(|line| line.text.contains(selected))
            .unwrap();
        let mut selection = LineSelection::begin(TextPosition { line, byte: 0 });
        selection.drag_to(TextPosition {
            line,
            byte: selected.len(),
        });
        assert_eq!(
            try_selected_transcript_text(selection, &layout, usize::MAX).unwrap(),
            selected
        );
        assert!(!layout.blocks[0]
            .message
            .text
            .contains("earlier text omitted"));
    }

    // 2. Wheel steps across large message portions move visible lines by the exact step & restore.
    {
        let held = HeldHistoryReads::enter();
        let mut window = HeadlessMutator::open();
        let text = (0..3000)
            .map(|row| format!("{row:06} {}\n", "x".repeat(120)))
            .collect::<String>();
        let index = window.store_recorded_chat(
            &test_created_record(IDENTITY, 1),
            &[test_final_record("large-answer", text, Some(2))],
        );
        window.mutator.select_chat(index);
        window.mutator.jump_transcript(TranscriptEnd::Top);
        complete_read(&mut window, &held);
        let initial = layout(&window, index);
        window.mutator.chats[index].chat.scroll = initial.held_at(initial.maximum_scroll() - 10);
        let visible = |window: &HeadlessMutator| {
            let chat = &window.mutator.chats[index].chat;
            let layout = layout(window, index);
            placed_transcript_lines(
                &layout,
                window.mutator.sidebar_width,
                window.mutator.transcript_width(),
                layout.offset_from_end(chat.scroll),
            )
            .into_iter()
            .map(|line| (line.line.text.clone(), line.top))
            .collect::<Vec<_>>()
        };
        let before: Vec<_> = visible(&window)
            .into_iter()
            .filter(|(text, _)| !text.is_empty())
            .collect();
        let bar = window.mutator.scrollbar(ScrollBand::Transcript).unwrap();
        window.mutator.scroll_transcript(40);
        complete_read(&mut window, &held);
        assert!(
            window.mutator.chats[index]
                .chat
                .history_window
                .as_ref()
                .unwrap()
                .portions[0]
                .start
                > 0
        );
        let after = visible(&window);
        for (text, y) in &before {
            if *y - 40 >= initial.band_top {
                assert!(after
                    .iter()
                    .any(|(shown, top)| shown == text && *top == *y - 40));
            }
        }
        window.mutator.scroll_transcript(-40);
        assert!(visible(&window).starts_with(&before));
        assert_eq!(
            window
                .mutator
                .scrollbar(ScrollBand::Transcript)
                .unwrap()
                .total,
            bar.total
        );
    }

    // 3. Streaming answer keeps growing below a held reader near its end without jumping to Newest.
    {
        let _held = HeldHistoryReads::enter();
        let mut window = HeadlessMutator::open();
        let lines = |range: std::ops::Range<usize>| {
            range
                .map(|line| format!("streamed line {line:04}\n\n"))
                .collect::<String>()
        };
        let delta = |text: String| TranscriptRecord::Delta {
            item: "streaming-answer".to_owned(),
            text,
            model: None,
            at_unix_ms: Some(2),
        };
        let index = window.store_recorded_chat(
            &test_created_record(IDENTITY, 1),
            &[
                test_user_record(Some("opening"), "Write a long answer.", Some(1)),
                delta(lines(0..200)),
            ],
        );
        window.mutator.select_chat(index);
        assert_eq!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Newest
        );
        window.mutator.scroll_transcript(-33);
        let held = window.mutator.chats[index].chat.scroll;
        assert!(matches!(held, TranscriptScroll::Held { .. }));
        assert_eq!(
            visible_message(&window, index).0.as_deref(),
            Some("streaming-answer")
        );
        let mut recorder = window.mutator.chat_store.open_recorder(IDENTITY).unwrap();
        recorder.record(&delta(lines(200..400))).unwrap();
        drop(recorder);
        drain_shared_tail(&mut window, index);
        assert_eq!(window.mutator.chats[index].chat.scroll, held);
        assert!(visible_message(&window, index)
            .1
            .contains("streamed line 0399"));
        window.mutator.scroll_transcript(33);
        let back = window.mutator.chats[index].chat.scroll;
        assert_ne!(back, TranscriptScroll::Newest);
        let layout = layout(&window, index);
        assert_eq!(
            layout.offset_from_top(back),
            layout.offset_from_top(held) + 33
        );
        assert!(layout.offset_from_end(back) > 33);
    }
}

#[test]
fn whole_chat_geometry_attachments_diagnostics_and_transcript_marks() {
    seeddesk_test_seal::seal_test!();
    // 1. Alternating heights produce exact whole-chat wrapped geometry across pages & Bottom.
    {
        let held = HeldHistoryReads::enter();
        let mut window = HeadlessMutator::open();
        let records: Vec<_> = (0..192)
            .map(|turn| {
                let text = if turn % 2 == 0 {
                    "one\ntwo\nthree\nfour\nfive\nsix"
                } else {
                    "A short single line of text."
                };
                test_user_record(Some(&format!("user-{turn}")), text, Some(turn + 1))
            })
            .collect();
        let index = window.store_recorded_chat(&test_created_record(IDENTITY, 1), &records);
        window.mutator.select_chat(index);
        window.mutator.jump_transcript(TranscriptEnd::Top);
        complete_read(&mut window, &held);
        let mut reference = Chat::new(window.mutator.chats[index].chat.agent);
        for record in &records {
            if let TranscriptRecord::User { text, item, .. } = record {
                reference.push_user_message_with_item(item.as_deref(), text);
            }
        }
        let reference = layout_chat(&window, &reference);
        let bar = window.mutator.scrollbar(ScrollBand::Transcript).unwrap();
        assert_eq!(bar.total, i64::from(reference.total_height));
        window.mutator.request_history_window(
            index,
            crate::HistoryAnchor {
                message: 130,
                byte: 0,
            },
        );
        complete_read(&mut window, &held);
        assert_eq!(
            visible_message(&window, index).0.as_deref(),
            Some("user-130")
        );
        assert_eq!(
            window
                .mutator
                .scrollbar(ScrollBand::Transcript)
                .unwrap()
                .total,
            bar.total
        );
        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        let newest = window.mutator.scrollbar(ScrollBand::Transcript).unwrap();
        assert_eq!(newest.total, bar.total);
        assert_eq!(newest.offset, newest.travel());
        window
            .mutator
            .request_history_window(index, crate::HistoryAnchor::default());
        complete_read(&mut window, &held);
        assert_eq!(visible_message(&window, index).0.as_deref(), Some("user-0"));
    }

    // 2. Attachments are measured in whole-chat geometry and unchanged rows reuse Arc geometry.
    {
        let held = HeldHistoryReads::enter();
        let mut window = HeadlessMutator::open();
        let temporary = tempfile::tempdir().unwrap();
        let picture = attached_picture(temporary.path(), "agent-picture-1.png");
        let index = window.store_recorded_chat(
            &test_created_record(IDENTITY, 1),
            &[
                test_user_record(
                    Some("opening"),
                    format!("Inspect {}", picture.display()),
                    Some(1),
                ),
                answer(0, "initial"),
            ],
        );
        window.mutator.select_chat(index);
        window.mutator.jump_transcript(TranscriptEnd::Top);
        complete_read(&mut window, &held);
        let drawn = crate::read_transcript_picture(&picture).unwrap();
        window.mutator.chats[index]
            .chat
            .picture_cache
            .borrow_mut()
            .prime(&picture, drawn);
        window.mutator.chats[index].chat.invalidate_geometry();
        let rendered = layout(&window, index);
        assert_eq!(rendered.blocks[0].inlays.len(), 1);
        let total = window
            .mutator
            .scrollbar(ScrollBand::Transcript)
            .unwrap()
            .total;
        assert_eq!(total, i64::from(rendered.total_height));
        let before = visible_message(&window, index);
        let old_navigation = window.mutator.chats[index]
            .chat
            .history_navigation
            .clone()
            .unwrap();
        append(&mut window, index, "later", 12);
        complete_read(&mut window, &held);
        assert_eq!(visible_message(&window, index), before);
        let navigation = window.mutator.chats[index]
            .chat
            .history_navigation
            .as_ref()
            .unwrap();
        assert_eq!(navigation.rows.len(), 14);
        assert!(std::sync::Arc::ptr_eq(
            &navigation.rows[0],
            &old_navigation.rows[0]
        ));
        assert!(navigation.total() > total);
        let (anchor, pixels) = navigation.position(navigation.offsets[8] + 33);
        assert_eq!(
            anchor,
            crate::HistoryAnchor {
                message: 8,
                byte: 0
            }
        );
        assert_eq!(pixels, 33);
    }

    // 3. Shared diagnostic renders as one compact bubble across whole geometry and deep portions.
    {
        let held = HeldHistoryReads::enter();
        let mut window = HeadlessMutator::open();
        let item = crate::diagnostic_continuation_item("8e2d6f81-92a3-4b4c-8d5e-6f708192a3b5");
        let shared = format!(
            "[Trusted Mutator diagnostic outcome for the SeedDesk journal snapshot. The person chose Share once for these exact frozen bytes.]\n\n{}",
            crate::vm_bridge::base64(&[b'j'; 256 * 1024])
        );
        assert!(shared.len() > 4 * crate::HISTORY_PORTION_BYTES);
        const AROUND: usize = 40;
        let question = |turn: usize| (format!("user-{turn}"), format!("Question {turn}."));
        let mut records: Vec<_> = (0..AROUND)
            .map(|turn| {
                let (item, text) = question(turn);
                test_user_record(Some(&item), text, Some(turn as u64 + 1))
            })
            .collect();
        records.push(TranscriptRecord::Instruction {
            item: Some(item.clone()),
            text: shared.clone(),
            at_unix_ms: Some(AROUND as u64 + 1),
            solo_catch_up: false,
        });
        records.extend((AROUND..2 * AROUND).map(|turn| {
            let (item, text) = question(turn);
            test_user_record(Some(&item), text, Some(turn as u64 + 2))
        }));
        let index = window.store_recorded_chat(&test_created_record(IDENTITY, 1), &records);
        window.mutator.select_chat(index);
        window.mutator.jump_transcript(TranscriptEnd::Top);
        complete_read(&mut window, &held);
        let mut reference = Chat::new(window.mutator.chats[index].chat.agent);
        for turn in 0..2 * AROUND {
            if turn == AROUND {
                reference.push_instruction_message_with_item(Some(&item), &shared);
            }
            let (item, text) = question(turn);
            reference.push_user_message_with_item(Some(&item), &text);
        }
        let reference = layout_chat(&window, &reference);
        assert!(reference.blocks[AROUND].shortened);
        let bar = window.mutator.scrollbar(ScrollBand::Transcript).unwrap();
        assert!(i64::from(reference.total_height) > bar.visible);
        assert_eq!(bar.total, i64::from(reference.total_height));

        window.mutator.request_history_window(
            index,
            crate::HistoryAnchor {
                message: AROUND,
                byte: 3 * crate::HISTORY_PORTION_BYTES,
            },
        );
        complete_read(&mut window, &held);
        let page = window.mutator.chats[index]
            .chat
            .history_window
            .as_ref()
            .unwrap();
        assert!(page.portions[AROUND - page.base].start > 0);
        let drawn = layout(&window, index);
        let block = drawn
            .blocks
            .iter()
            .find(|b| b.message.item_id.as_deref() == Some(item.as_str()))
            .unwrap();
        assert!(block.shortened);
        assert!(!block.lines.iter().any(|line| line.text.contains("ampq")));
        assert_eq!(
            window
                .mutator
                .scrollbar(ScrollBand::Transcript)
                .unwrap()
                .total,
            bar.total
        );
    }

    // 4. Transcript marks survive paging, superseded/failed reads, eviction, growth, and reopen.
    {
        let held = HeldHistoryReads::enter();
        let mut window = HeadlessMutator::open();
        let mut records = Vec::new();
        let mut expected = Vec::new();
        for turn in 0..12 {
            expected.push((records.len(), TranscriptMarkKind::Written));
            records.push(test_user_record(
                Some(&format!("ask-{turn}")),
                format!("Question {turn}"),
                Some(turn + 1),
            ));
            records.extend((0..100).map(|row| answer(row, &format!("turn-{turn}"))));
            expected.push((
                records.len(),
                TranscriptMarkKind::Gate(crate::GateBubbleKind::Succeeded),
            ));
            records.push(TranscriptRecord::Notice {
                item: format!(
                    "{}{:032x}:succeeded",
                    crate::AUTHORITATIVE_GATE_NOTICE_PREFIX,
                    turn
                ),
                text: format!("Gate {turn} passed."),
                at_unix_ms: Some(turn + 1),
            });
        }
        let index = window.store_recorded_chat(&test_created_record(IDENTITY, 1), &records);
        window.mutator.select_chat(index);
        let original = window.mutator.transcript_marks_of_open_chat();
        assert_eq!(
            original
                .iter()
                .map(|m| (m.block, m.kind))
                .collect::<Vec<_>>(),
            expected
        );
        assert!(window.mutator.chats[index].chat.core.transcript_base > 0);

        let assert_rail = |window: &mut HeadlessMutator, expected: &[crate::TranscriptMark]| {
            assert_eq!(window.mutator.transcript_marks_of_open_chat(), expected);
            window.draw();
            let frame = window.window_frame();
            let measured = window.mutator.conversation_geometry();
            let conversation = window.mutator.open_conversation(&measured).unwrap();
            for mark in expected {
                let area = crate::transcript_mark_area(window.mutator.sidebar_width, *mark, false);
                let x = area.x + area.width / 2;
                assert_ne!(
                    frame.pixel(x as u32, mark.y as u32).0,
                    crate::window_background_color(),
                    "missing painted marker for block {}",
                    mark.block
                );
                assert_eq!(
                    window
                        .mutator
                        .transcript_mark_at((f64::from(x), f64::from(mark.y)), &conversation),
                    Some(mark.block)
                );
            }
        };

        for rank in [0, 11, 22, 1] {
            let mark = original[rank];
            let area = crate::transcript_mark_area(window.mutator.sidebar_width, mark, false);
            window.click_area(area);
            assert_eq!(window.mutator.transcript_marks_of_open_chat(), original);
            complete_read(&mut window, &held);
            let chat = &window.mutator.chats[index].chat;
            let page = chat.history_window.as_ref().unwrap();
            assert!(page.messages.len() < records.len());
            let message = &page.messages[mark.block - page.base];
            assert_eq!(
                message.item_id.as_deref(),
                match &records[mark.block] {
                    TranscriptRecord::User { item, .. } => item.as_deref(),
                    TranscriptRecord::Notice { item, .. } => Some(item.as_str()),
                    _ => unreachable!(),
                }
            );
            assert!(matches!(
                chat.scroll,
                TranscriptScroll::Held { message, .. } if message == mark.block
            ));
            window.mutator.scroll_transcript(30);
            assert_rail(&mut window, &original);
        }

        window.mutator.show_transcript_message(original[12].block);
        window.mutator.poll_transcript_restores();
        let stale = held.take();
        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        stale.complete();
        window.mutator.poll_transcript_restores();
        assert_rail(&mut window, &original);

        window.mutator.show_transcript_message(original[12].block);
        window.mutator.poll_transcript_restores();
        held.take().fail("injected marker history read failure");
        window.mutator.poll_transcript_restores();
        assert_eq!(
            window
                .mutator
                .transcript_marks_of_open_chat()
                .iter()
                .map(|m| (m.block, m.kind))
                .collect::<Vec<_>>(),
            expected
        );
        window.mutator.notice = None;
        window.mutator.jump_transcript(TranscriptEnd::Bottom);

        window.mutator.show_transcript_message(original[0].block);
        complete_read(&mut window, &held);
        append(
            &mut window,
            index,
            "later",
            crate::conversation::MAX_RETAINED_TRANSCRIPT_MESSAGES + 16,
        );
        assert!(window.mutator.chats[index]
            .chat
            .core
            .messages
            .iter()
            .all(|m| TranscriptMarkKind::of(m).is_none()));
        assert_rail(&mut window, &original);

        let mut recorder = window.mutator.chat_store.open_recorder(IDENTITY).unwrap();
        recorder
            .record(&test_user_record(
                Some("new-question"),
                "Another question",
                Some(999),
            ))
            .unwrap();
        recorder
            .record(&TranscriptRecord::Notice {
                item: format!(
                    "{}{:032x}:failed",
                    crate::AUTHORITATIVE_GATE_NOTICE_PREFIX,
                    99
                ),
                text: "The new gate failed.".to_owned(),
                at_unix_ms: Some(1000),
            })
            .unwrap();
        drop(recorder);
        drain_shared_tail(&mut window, index);
        let grown = window.mutator.transcript_marks_of_open_chat();
        assert_eq!(grown.len(), original.len() + 2);
        assert_eq!(
            grown[..original.len()]
                .iter()
                .map(|m| (m.block, m.kind))
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(grown[original.len()].kind, TranscriptMarkKind::Written);
        assert_eq!(
            grown[original.len() + 1].kind,
            TranscriptMarkKind::Gate(crate::GateBubbleKind::Failed)
        );
        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        assert_rail(&mut window, &grown);

        let log = open_chat_log(&window.mutator.chat_store.log_path(IDENTITY))
            .unwrap()
            .unwrap();
        let reopened =
            crate::frontend::chat_catalog::shared_entry_from_log(&window.mutator.chat_store, log);
        assert_eq!(
            reopened
                .chat
                .core
                .transcript_mark_entries()
                .collect::<Vec<_>>(),
            grown.iter().map(|m| (m.block, m.kind)).collect::<Vec<_>>()
        );
    }
}

#[test]
fn sending_messages_preserves_scrolled_position_and_follows_when_at_bottom() {
    seeddesk_test_seal::seal_test!();

    let short_answer = |turn: usize, prefix: &str| {
        test_final_record(
            format!("{prefix}-{turn}"),
            format!("{prefix} answer {turn:04}"),
            Some(turn as u64 + 2),
        )
    };

    let mut window = HeadlessMutator::open_with_guardian_and_providers();
    window.focus();

    // 1. Single chat: scrolled up near tail stays held across queue + tailing;
    //    scrolled to bottom continues following Newest.
    {
        let id = "00000000000000000000000000000a01";
        let mut records = vec![test_user_record(Some("opening"), "Start", Some(1))];
        records.extend((0..30).map(|turn| short_answer(turn, "reply")));
        let index = window.store_recorded_chat(&test_created_record(id, 1), &records);
        window.mutator.select_chat(index);
        window.draw();

        window.mutator.scroll_transcript(-240);
        let held = window.mutator.chats[index].chat.scroll;
        assert!(matches!(held, TranscriptScroll::Held { .. }));
        let before_offset = layout(&window, index).offset_from_top(held);
        let before_end = layout(&window, index).offset_from_end(held);
        assert!(before_end > 0);
        let before_visible = visible_message(&window, index);

        window.type_text("Follow up while reading earlier");
        window.press_key(Keysym::Return, None);
        assert_eq!(
            window.mutator.chats[index]
                .shared
                .pending_submission
                .as_ref()
                .map(|pending| pending.text.as_str()),
            Some("Follow up while reading earlier")
        );
        assert_eq!(window.mutator.chats[index].chat.scroll, held);
        assert_eq!(layout(&window, index).offset_from_top(held), before_offset);
        assert_eq!(visible_message(&window, index), before_visible);

        let mut recorder = window.mutator.chat_store.open_recorder(id).unwrap();
        recorder
            .record(&test_user_record(
                Some("sent-1"),
                "Follow up while reading earlier",
                Some(100),
            ))
            .unwrap();
        recorder.record(&short_answer(30, "reply")).unwrap();
        drop(recorder);
        window.mutator.chats[index].shared.pending_submission = None;
        drain_shared_tail(&mut window, index);
        assert_eq!(window.mutator.chats[index].chat.scroll, held);
        assert_eq!(visible_message(&window, index), before_visible);

        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        assert_eq!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Newest
        );
        window.type_text("Follow up from bottom");
        window.press_key(Keysym::Return, None);
        assert_eq!(
            window.mutator.chats[index]
                .shared
                .pending_submission
                .as_ref()
                .map(|pending| pending.text.as_str()),
            Some("Follow up from bottom")
        );
        assert_eq!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Newest
        );
        assert_eq!(
            layout(&window, index).offset_from_end(window.mutator.chats[index].chat.scroll),
            0
        );
    }

    // 2. Visually at the bottom while Held (e.g. after selecting text in a short chat):
    //    sending resumes Newest so the sent message and reply continue scrolling down.
    {
        let id = "00000000000000000000000000000a02";
        let index = window.store_recorded_chat(
            &test_created_record(id, 1),
            &[
                test_user_record(Some("q1"), "Short question", Some(1)),
                test_final_record("a1", "Short answer on one screen", Some(2)),
            ],
        );
        window.mutator.select_chat(index);
        window.draw();
        let initial = layout(&window, index);
        assert_eq!(initial.maximum_scroll(), 0);
        window.mutator.chats[index].chat.scroll = initial.held_at(0);
        assert!(matches!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Held { .. }
        ));

        window.type_text("Next question");
        window.press_key(Keysym::Return, None);
        assert_eq!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Newest
        );
    }

    // 3. Prepared opening: Prepare and Start preserve scrolled-up position and follow when at bottom.
    {
        let index = window.store_chat("00000000000000000000000000000a03");
        window.mutator.select_chat(index);
        for piece in 0..20 {
            window.type_text(&format!("p{piece}"));
            window.press_key(Keysym::Return, None);
            window.settle_filesystem();
        }
        window.draw();
        assert!(layout(&window, index).maximum_scroll() > 0);
        assert_eq!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Newest
        );

        window.mutator.scroll_transcript(-300);
        let held = window.mutator.chats[index].chat.scroll;
        assert!(matches!(held, TranscriptScroll::Held { .. }));

        window.type_text("more");
        window.press_key(Keysym::Return, None);
        window.settle_filesystem();
        assert_eq!(window.mutator.chats[index].chat.scroll, held);

        window.press_key(Keysym::Return, None);
        assert!(window.mutator.chats[index]
            .shared
            .pending_submission
            .is_some());
        assert_eq!(window.mutator.chats[index].chat.scroll, held);
    }

    // 4. Multi-selection broadcast: a scrolled-up pane stays held while a bottom pane stays Newest.
    {
        let id_held = "00000000000000000000000000000a04";
        let id_bottom = "00000000000000000000000000000a05";
        let records = || {
            let mut list = vec![test_user_record(Some("opening"), "Start", Some(1))];
            list.extend((0..30).map(|turn| short_answer(turn, "pane")));
            list
        };
        let held_chat = window.store_recorded_chat(&test_created_record(id_held, 1), &records());
        let bottom_chat =
            window.store_recorded_chat(&test_created_record(id_bottom, 2), &records());
        window.mutator.show_selected_chats(ChatSelection {
            chats: vec![id_held.to_owned(), id_bottom.to_owned()],
            anchor: Some(id_held.to_owned()),
        });
        window.settle_filesystem();
        window.draw();

        let (_, pane) = window.mutator.chat_pane(held_chat).expect("pane shown");
        let center = (
            f64::from(pane.layout.transcript.x + pane.layout.transcript.width / 2),
            f64::from(pane.layout.transcript.y + pane.layout.transcript.height / 2),
        );
        assert!(window.mutator.scroll_pane(center, -240));
        let held = window.mutator.chats[held_chat].chat.scroll;
        assert!(matches!(held, TranscriptScroll::Held { .. }));
        assert_eq!(
            window.mutator.chats[bottom_chat].chat.scroll,
            TranscriptScroll::Newest
        );

        window.type_text("Broadcast to both");
        window.press_key(Keysym::Return, None);
        window.settle_filesystem();
        for index in [held_chat, bottom_chat] {
            assert_eq!(
                window.mutator.chats[index]
                    .shared
                    .pending_submission
                    .as_ref()
                    .map(|pending| pending.text.as_str()),
                Some("Broadcast to both")
            );
        }
        assert_eq!(window.mutator.chats[held_chat].chat.scroll, held);
        assert_eq!(
            window.mutator.chats[bottom_chat].chat.scroll,
            TranscriptScroll::Newest
        );
    }

    // 5. Mixed chat handover preserves scrolled-up position and follows when at bottom.
    {
        let id = "00000000000000000000000000000a06";
        let mut created = test_created_record(id, 1);
        if let TranscriptRecord::Created { agent, .. } = &mut created {
            *agent = Some(ChatAgent::Mixed);
        }
        let mut records = vec![test_user_record(Some("opening"), "Start mixed", Some(1))];
        records.extend((0..30).map(|turn| short_answer(turn, "mixed")));
        let index = window.store_recorded_chat(&created, &records);
        window.mutator.select_chat(index);
        window.draw();

        window.mutator.scroll_transcript(-240);
        let held = window.mutator.chats[index].chat.scroll;
        assert!(matches!(held, TranscriptScroll::Held { .. }));

        window.mutator.hand_turn_to_model(AgentModel::ClaudeOpus);
        assert_eq!(window.mutator.chats[index].chat.scroll, held);

        window.mutator.jump_transcript(TranscriptEnd::Bottom);
        window.mutator.chats[index]
            .shared
            .pending_host_operations
            .clear();
        window.settle_filesystem();
        assert_eq!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Newest
        );
        window.mutator.hand_turn_to_model(AgentModel::ClaudeOpus);
        assert_eq!(
            window.mutator.chats[index].chat.scroll,
            TranscriptScroll::Newest
        );
    }

    // 6. Single chat reading older durable history keeps the history window and anchor on send.
    {
        let held_reads = HeldHistoryReads::enter();
        let mut window = HeadlessMutator::open_with_guardian_and_providers();
        let id = "00000000000000000000000000000a07";
        let mut records = vec![test_user_record(
            Some("original-opening"),
            "This is the original opening, before every later answer.",
            Some(1),
        )];
        records.extend(
            (0..crate::conversation::MAX_RETAINED_TRANSCRIPT_MESSAGES + 32)
                .map(|turn| short_answer(turn, "hist")),
        );
        let index = window.store_recorded_chat(&test_created_record(id, 1), &records);
        window.focus();
        window.mutator.select_chat(index);
        window.mutator.jump_transcript(TranscriptEnd::Top);
        complete_read(&mut window, &held_reads);
        let opening = visible_message(&window, index);
        assert_eq!(opening.0.as_deref(), Some("original-opening"));
        let held = window.mutator.chats[index].chat.scroll;
        assert!(window.mutator.chats[index].chat.history_window.is_some());

        window.type_text("Note while reading the opening");
        window.press_key(Keysym::Return, None);
        assert_eq!(
            window.mutator.chats[index]
                .shared
                .pending_submission
                .as_ref()
                .map(|pending| pending.text.as_str()),
            Some("Note while reading the opening")
        );
        assert_eq!(window.mutator.chats[index].chat.scroll, held);
        assert!(window.mutator.chats[index].chat.history_window.is_some());
        assert_eq!(visible_message(&window, index), opening);
    }
}

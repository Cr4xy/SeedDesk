use super::*;
use crate::frontend::headless::HeadlessMutator;

fn shows_placeholder(block: &MessageBlock) -> bool {
    block
        .lines
        .iter()
        .any(|l| l.text.contains("Loading message"))
}

fn agent_message(text: String) -> ChatMessage {
    test_message(Speaker::Agent, text)
}

fn settled_transcript(chat: &Chat, font: &Font) -> Arc<TranscriptLayout> {
    loop {
        let layout = transcript_of(chat, font);
        if !chat.markdown_cache.borrow().active_pending() {
            return layout;
        }
        chat.markdown_cache.borrow().active.wait_for_work().unwrap();
        chat.invalidate_geometry();
    }
}

fn paint_conversation(
    font: &Font,
    chat: &Chat,
    width: i32,
    height: i32,
    find: Option<FindView<'_>>,
) -> Vec<u8> {
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
    fill(&mut canvas, window_background_color());
    render_conversation(
        &mut canvas,
        DEFAULT_SIDEBAR_WIDTH,
        width,
        height,
        font,
        chat,
        None,
        1,
        None,
        &[],
        "Message Claude…",
        content_top(),
        find.is_some(),
        find.is_some(),
        None,
        None,
        false,
        &handover_models(
            &BTreeSet::from(Backend::ALL),
            crate::SecurityOffer::default(),
            None,
        ),
        None,
        None,
        None,
        CodeCopyView::default(),
        find,
        &[],
        None,
    );
    pixels
}

fn count_bgra(pixels: &[u8], color: Color) -> usize {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[..3] == [color.2, color.1, color.0])
        .count()
}

fn answer_queue_snapshot(
    desk: &mut HeadlessMutator,
    index: usize,
    revision: u64,
    status: &str,
    queued: &[QueuedMessage],
) {
    desk.mutator.chats[index].shared.probe_requested = true;
    desk.mutator.probe_shared_chat_at(index);
    let req = desk.host_request().expect("snapshot request");
    assert!(
        matches!(req.command, ChatHostWireCommand::Snapshot { .. }),
        "{:?}",
        req.command
    );
    let mut resp = test_snapshot_response(String::new());
    resp.request_id = Some(req.request_id.clone());
    resp.guardian_epoch = req.host.guardian_epoch.clone();
    resp.revision = revision;
    let Some(ChatHostWirePayload::Snapshot { snapshot }) = resp.payload.as_mut() else {
        unreachable!()
    };
    snapshot.identity = req.identity.clone();
    snapshot.host_pid = req.host.host_pid;
    snapshot.revision = revision;
    snapshot.status = status.to_owned();
    snapshot.retained_messages = Vec::new();
    snapshot.transcript_messages_total = 0;
    snapshot.queued_messages = queued
        .iter()
        .map(|m| ChatHostQueuedMessageWire {
            refused: None,
            item: m.item.clone(),
            text: m.text.clone(),
        })
        .collect();
    answer_host_and_poll(desk, req, resp);
}

fn accept_submission(desk: &mut HeadlessMutator, revision: u64, text: &str) -> String {
    desk.mutator.draft_checkpoint = desk.mutator.current_draft_checkpoint().unwrap();
    desk.mutator.dispatch_durable_submissions();
    let submit = desk.host_request().expect("submit request");
    assert!(
        matches!(&submit.command, ChatHostWireCommand::Submit { text: s, .. } if s == text),
        "{:?}",
        submit.command
    );
    let item = format!("{}0001", submitted_item_prefix(&submit.request_id));
    let mut accepted = crate::frontend::headless::accepted_host_command(&submit, "accepted");
    accepted.revision = revision;
    answer_host_and_poll(desk, submit, accepted);
    item
}

#[test]
fn transcript_themes_markdown_notices_tables_and_selection() {
    let font = test_font();

    {
        use seeddesk_ui::appearance::{self as visual, theme, Ink};
        let previous = visual::current();
        for name in ["original", "conversation-pit", "paper", "sci-fi"] {
            for high_contrast in [false, true] {
                let mut snapshot = visual::Snapshot::default();
                snapshot.preferences.theme = theme::ThemeName::new(name).unwrap();
                snapshot.preferences.high_contrast = high_contrast;
                visual::adopt(snapshot);
                let palette = theme::current().palette.mutator.transcript.clone();
                for bubble in [
                    palette.user_bubble,
                    palette.answer_bubble,
                    palette.system_bubble,
                    palette.failure_bubble,
                ] {
                    let bubble = Color::from_theme(bubble);
                    let (ink, ground) = (code_text_color(), code_fill(bubble));
                    if visual::scheme() == theme::Scheme::Light {
                        assert_eq!(
                            (ink, ground),
                            (
                                Color::from_theme(palette.message_text),
                                Color::from_theme(palette.system_bubble)
                            )
                        );
                        let (pi, pg) = (ink.presented(Ink::Text), ground.presented(Ink::Fill));
                        assert!(
                            visual::contrast_ratio([pi.0, pi.1, pi.2], [pg.0, pg.1, pg.2]) >= 4.5,
                            "{name} hc={high_contrast}"
                        );
                    } else {
                        assert_eq!(
                            (ink, ground),
                            (CODE_TEXT_COLOR, mixed(bubble, Color(0, 0, 0), 96))
                        );
                    }
                }
            }
        }
        visual::adopt(previous);
    }

    {
        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        let notice = "Could not prepare preview: the controller rejected the frozen copied generation bundle because its artifact probe could not enter the requested namespace; the complete diagnostic must remain visible for investigation.";
        let lines = notice_lines(&font, notice, DEFAULT_SIDEBAR_WIDTH, width);
        assert!(lines.len() > 1 && lines.join(" ") == notice);
        let max_w = (width - DEFAULT_SIDEBAR_WIDTH - NOTICE_HORIZONTAL_INSET * 2) as f32;
        assert!(lines
            .iter()
            .all(|l| text_width(&font, l, notice_text_size()) <= max_w));
        assert_eq!(
            conversation_top(&font, Some(notice), DEFAULT_SIDEBAR_WIDTH, width),
            content_top() + notice_height_for_lines(lines.len())
        );

        let msg = test_message(Speaker::Agent, "thinking about it");
        let working = layout_with_message(&msg, 78, true);
        let placed = placed_transcript_lines(
            &working,
            DEFAULT_SIDEBAR_WIDTH,
            width,
            working.offset_from_end(TranscriptScroll::Newest),
        );
        assert_eq!(placed.len(), 1);
        let answered = layout_with_message(&msg, 78, false);
        let unlifted = placed_transcript_lines(
            &answered,
            DEFAULT_SIDEBAR_WIDTH,
            width,
            answered.offset_from_end(TranscriptScroll::Newest),
        );
        assert_eq!(unlifted[0].top - placed[0].top, thinking_block_height());
    }

    {
        let payload = "VGhpcyBpcyByYXcgZGlhZ25vc3RpYyBldmlkZW5jZS4=".repeat(64);
        let source = format!("[Trusted Mutator diagnostic outcome for the SeedDesk journal snapshot. The person chose Share once for these exact frozen bytes.]\n\n{payload}");
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        chat.messages.push(ChatMessage {
            speaker: Speaker::Instruction,
            text: source.clone(),
            item_id: Some(diagnostic_continuation_item(
                "8e2d6f81-92a3-4b4c-8d5e-6f708192a3b4",
            )),
            model: None,
            at_unix_ms: None,
        });
        let layout = transcript_of(&chat, &font);
        let block = &layout.blocks[0];
        let words = block
            .lines
            .iter()
            .flat_map(|l| l.text.split_whitespace())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            block.shortened
                && words.contains("shared with the agent")
                && words.contains("hidden here")
        );
        assert!(!block.lines.iter().any(|l| l.text.contains("VGhpcy")));
        assert_eq!(
            (block.message.text.as_str(), chat.messages[0].text.as_str()),
            (source.as_str(), source.as_str())
        );
        drop(layout);

        chat.messages[0].item_id = Some("instruction:not-a-diagnostic".into());
        chat.invalidate_layout();
        let ord = transcript_of(&chat, &font);
        assert!(
            !ord.blocks[0].shortened
                && ord.blocks[0]
                    .lines
                    .iter()
                    .any(|l| l.text.contains("VGhpcy"))
        );
        drop(ord);

        chat.messages[0].item_id = Some(diagnostic_continuation_item(
            "8e2d6f81-92a3-4b4c-8d5e-6f708192a3b4",
        ));
        chat.messages[0].text = "Trusted Mutator diagnostic outcome requested because \"why did somebody physically choose Share once?\": the person denied this exact snapshot. No raw diagnostic bytes were released.".into();
        chat.invalidate_layout();
        let denied = transcript_of(&chat, &font);
        let dwords = denied.blocks[0]
            .lines
            .iter()
            .flat_map(|l| l.text.split_whitespace())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(!denied.blocks[0].shortened && dwords.contains("denied this exact snapshot"));
        drop(denied);

        chat.messages[0].text = format!("[earlier text retained in durable history]\n{payload}");
        chat.invalidate_layout();
        let trunc = transcript_of(&chat, &font);
        assert!(
            trunc.blocks[0].shortened
                && !trunc.blocks[0]
                    .lines
                    .iter()
                    .any(|l| l.text.contains("VGhpcy"))
        );
    }

    {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        for text in ["**one**", "`two`", "[three](/tmp/three.rs:3)"] {
            chat.messages.push(test_message(Speaker::Agent, text));
        }
        let draw =
            |c: &Chat, f: &Font, w: i32, s: f32| test_layout_transcript_scaled(f, c, w, 700, s);
        drop(draw(&chat, &font, 900, 1.0));
        assert_eq!(chat.markdown_cache.borrow().layout_misses, 3);
        for _ in 0..20 {
            drop(draw(&chat, &font, 900, 1.0));
        }
        assert_eq!(chat.markdown_cache.borrow().layout_misses, 3);
        chat.messages.last_mut().unwrap().text.push('!');
        drop(draw(&chat, &font, 900, 1.0));
        assert_eq!(chat.markdown_cache.borrow().layout_misses, 4);
        drop(draw(&chat, &font, 880, 1.0));
        assert_eq!(chat.markdown_cache.borrow().layout_misses, 7);
        drop(draw(&chat, &font, 880, 1.25));
        assert_eq!(chat.markdown_cache.borrow().layout_misses, 10);
        let other_font = test_font();
        drop(draw(&chat, &other_font, 880, 1.25));
        assert_eq!(chat.markdown_cache.borrow().layout_misses, 13);

        let mut chats: Vec<_> = (0..48)
            .map(|i| answered(&format!("chat {i}: **measured once**")))
            .collect();
        for c in &chats {
            drop(test_layout_transcript(&font, c, 900, 700));
        }
        let total = |cs: &[Chat]| {
            cs.iter().fold(0usize, |b, c| {
                b.saturating_add(c.markdown_cache.borrow().retained_bytes)
            })
        };
        assert!(total(&chats) > chats[0].markdown_cache.borrow().retained_bytes);
        for c in chats.iter_mut().skip(1) {
            c.release_inactive_projection();
        }
        assert_eq!(
            total(&chats),
            chats[0].markdown_cache.borrow().retained_bytes
        );
        assert!(total(&chats) <= MAX_MARKDOWN_LAYOUT_CACHE_BYTES);
    }

    {
        let c1 = answered("| Scope | Work |\n| --- | --- |\n| one | `mutator` |");
        let l1 = transcript_of(&c1, &font);
        let row = &l1.blocks[0].lines[1];
        let code = row.runs.iter().find(|r| r.emphasis.code).unwrap();
        let bubble = themed(|p| p.transcript.answer_bubble);
        let inside =
            drawn_line_background(row, row.width)[(row.height / 2) as usize][(code.x + 2) as usize];
        let (cf, bc) = (code_fill(bubble), band_color(bubble));
        assert_eq!(inside, (cf.0, cf.1, cf.2));
        assert_ne!(inside, (bc.0, bc.1, bc.2));

        let width = 1400;
        let table = "| Scope | Authoritative work | Preview behavior |\n| --- | --- | --- |\n| Repository apps | Keep the current route exactly as-is | Direct app-registry update |\n| Merge manager | Manager unit and Git/process integration tests, release build | No preview; still Merge untested and restart-required |";
        let prose = "Keep the current route exactly as-is, which is what the whole of this paragraph is about, at whatever length it takes to run past the measure a bubble of running text is given and on into a second line of it and a third.";
        let laid = |src: &str| {
            test_layout_transcript(
                &font,
                &answered(src),
                width,
                i32::try_from(INITIAL_HEIGHT).unwrap(),
            )
            .blocks[0]
                .bubble_width
        };
        let cw = width - DEFAULT_SIDEBAR_WIDTH;
        let measure = (cw * 7 / 10).max(180);
        assert!(
            laid(prose) <= measure
                && laid(table) > measure
                && laid(table) <= cw - BUBBLE_SIDE_MARGIN * 2
        );

        let c2 = answered("**Done.** The `budget` field is *live*.\n\n| Layer | Cost |\n|---|---:|\n| scanout | 11 |");
        let l2 = transcript_of(&c2, &font);
        let b2 = &l2.blocks[0];
        assert_eq!(
            b2.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            vec![
                "Done. The budget field is live.",
                "",
                "Layer | Cost",
                "scanout | 11"
            ]
        );
        assert!(
            b2.lines[0].runs.iter().any(|r| r.emphasis.bold)
                && b2.lines[0].runs.iter().any(|r| r.emphasis.italic)
                && b2.lines[0].runs.iter().any(|r| r.emphasis.code)
        );
        assert_eq!(
            b2.lines[2].decoration,
            Some(Decoration::Underline(b2.lines[2].width))
        );
        assert_eq!(
            b2.bubble_height,
            b2.lines
                .iter()
                .map(|l| l.height)
                .fold(BUBBLE_TEXT_ROOM, i32::saturating_add)
        );

        let c3 = answered("say **this** now");
        let l3 = transcript_of(&c3, &font);
        let line = &l3.blocks[0].lines[0];
        assert_eq!(line.text, "say this now");
        let mut sel = LineSelection::begin(TextPosition { line: 0, byte: 4 });
        sel.drag_to(TextPosition { line: 0, byte: 8 });
        assert_eq!(sel.selected_text([line.text.as_str()]), "this");
        let measure_fn = |t: &str| text_width(&font, t, line.size);
        let apart = |b: usize, t: &str| {
            (line.column_at(b, measure_fn) - text_width(&font, t, message_text_size())).abs()
        };
        assert!(apart(4, "say ") <= 0.5 && apart(line.text.len(), "say this now") <= 0.5);
    }
}

/// Cold/scrolled long transcripts, progressive background loading, bounded
/// sliding windows, dense-pane first-pass admission, literal oversized safety
/// lane, and line-level clipping on huge messages.
#[test]
fn long_transcript_incremental_loading_and_oversized_clipping() {
    let font = test_font();

    {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        let body = "x".repeat(1_000);
        for i in 0..160 {
            let text = if i == 159 {
                format!("NEWEST-SURVIVES {body}")
            } else {
                format!("message-{i:03} {body}")
            };
            if i == 0 {
                assert!(chat.push_user_message(&text));
            } else {
                chat.messages.push(agent_message(text));
            }
        }
        for width in [900, 820] {
            chat.scroll = TranscriptScroll::Newest;
            let layout = test_layout_transcript(&font, &chat, width, 700);
            assert_eq!(layout.blocks.len(), chat.messages.len());
            assert!(layout.blocks[0].message.text.starts_with("message-000"));
            assert!(layout
                .blocks
                .last()
                .unwrap()
                .message
                .text
                .starts_with("NEWEST-SURVIVES"));
            assert!(
                layout.blocks[0].shortened
                    && layout.blocks[0].offers_template
                    && shows_placeholder(&layout.blocks[0])
            );
            let (open, save, bx) = (
                open_message_button_area(DEFAULT_SIDEBAR_WIDTH, width, &layout.blocks[0], 100),
                save_template_button_area(DEFAULT_SIDEBAR_WIDTH, width, &layout.blocks[0], 100),
                bubble_left(DEFAULT_SIDEBAR_WIDTH, width, &layout.blocks[0]),
            );
            assert!(open.x >= bx && open.x + open.width <= bx + layout.blocks[0].bubble_width);
            assert!(
                open.y >= 100
                    && open.y + open.height <= 100 + layout.blocks[0].bubble_height
                    && open.y + open.height <= save.y
            );
            assert!(
                ClickTarget::OpenMessage(0).is_button() && ClickTarget::DeleteQueued(0).is_button()
            );
            let last = layout.blocks.last().unwrap();
            assert!(
                !last.shortened
                    && last
                        .lines
                        .iter()
                        .any(|l| l.text.contains("NEWEST-SURVIVES"))
            );
            drop(layout);

            for (offset_msg, prefix) in [(0usize, "message-000"), (80, "message-080")] {
                chat.scroll = TranscriptScroll::Held {
                    message: chat.transcript_base + offset_msg,
                    pixels: 0,
                };
                let layout = test_layout_transcript(&font, &chat, width, 700);
                assert!(
                    !layout.blocks[offset_msg].shortened
                        && layout.blocks[offset_msg]
                            .lines
                            .iter()
                            .any(|l| l.text.starts_with(prefix))
                );
                for (idx, _) in layout.visible_blocks(layout.offset_from_end(chat.scroll)) {
                    if let Some(b) = layout.blocks.get(idx) {
                        assert!(!b.shortened, "block {idx} left deferred");
                    }
                }
            }
            assert!(
                chat.markdown_cache.borrow().allocation_bytes() <= MAX_MARKDOWN_LAYOUT_CACHE_BYTES
            );
        }
    }

    {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        let body = "x".repeat(1_000);
        for i in 0..400 {
            chat.messages
                .push(agent_message(format!("message-{i:03} {body}")));
        }
        let lay_out = |c: &Chat| test_layout_transcript(&font, c, 900, 700);
        let mut layout = lay_out(&chat);
        assert!(layout.loading && layout.blocks.iter().any(shows_placeholder));
        chat.selection = Some(LineSelection::begin(TextPosition { line: 0, byte: 0 }));
        assert!(!chat.continue_transcript_loading());
        chat.selection = None;
        let mut passes = 1;
        while layout.loading {
            assert!(chat.continue_transcript_loading() && !chat.continue_transcript_loading());
            drop(layout);
            layout = lay_out(&chat);
            passes += 1;
            assert!(passes <= 16);
        }
        assert!(layout
            .blocks
            .iter()
            .all(|b| !shows_placeholder(b) && !b.shortened));
        assert!(layout.blocks[0]
            .lines
            .iter()
            .any(|l| l.text.starts_with("message-000")));
        assert!(!chat.continue_transcript_loading());
        drop(layout);

        let misses = chat.markdown_cache.borrow().layout_misses;
        chat.messages.last_mut().unwrap().text.push('!');
        let after = lay_out(&chat);
        assert!(!after.loading && !after.blocks.iter().any(shows_placeholder));
        assert_eq!(chat.markdown_cache.borrow().layout_misses, misses + 1);
    }

    {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        let msgs: Vec<_> = (0..12)
            .map(|i| agent_message(format!("**message {i}**")))
            .collect();
        chat.messages = msgs.clone();
        drop(test_layout_transcript(&font, &chat, 900, 700));
        assert_eq!(chat.markdown_cache.borrow().layout_misses, 12);
        chat.trim_retained_transcript_to(8, MAX_RETAINED_TRANSCRIPT_BYTES);
        assert_eq!(chat.transcript_base, 4);
        drop(test_layout_transcript(&font, &chat, 900, 700));
        assert_eq!(chat.markdown_cache.borrow().layout_misses, 12);
        chat.messages = msgs;
        chat.transcript_base = 0;
        drop(test_layout_transcript(&font, &chat, 900, 700));
        assert_eq!(chat.markdown_cache.borrow().layout_misses, 16);
    }

    {
        let admits =
            |words: usize| markdown::LayoutBudget::transcript().try_admit(&"x ".repeat(words));
        let (mut lo, mut hi) = (1_usize, 1_usize << 20);
        assert!(admits(lo) && !admits(hi));
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if admits(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let newest = "x ".repeat(lo);
        let mut budget = markdown::LayoutBudget::transcript();
        assert!(budget.try_admit(&newest) && !budget.try_admit("short-000"));
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        for i in 0..120 {
            chat.messages.push(agent_message(format!("short-{i:03}")));
        }
        chat.messages.push(agent_message(newest));
        crate::with_pane_density(crate::PaneDensity::Dense, || {
            let layout = test_layout_transcript(&font, &chat, 900, 2_400);
            let visible: Vec<_> = layout
                .visible_blocks(layout.offset_from_end(chat.scroll))
                .map(|(i, _)| i)
                .filter(|i| *i < layout.blocks.len())
                .collect();
            let full_spacing = usize::try_from(
                (layout.band_bottom - layout.band_top)
                    .div_euclid(bubble_text_room() + message_line_height() + 28)
                    + 2,
            )
            .unwrap();
            assert!(visible.len() > full_spacing && layout.blocks.iter().any(shows_placeholder));
            assert!(visible
                .into_iter()
                .all(|i| !shows_placeholder(&layout.blocks[i])));
        });
    }

    // Oversized visible literal safety lane and huge-message line-level clipping.
    {
        let source = format!("BEGIN \\( {} END", "x".repeat(200_000));
        let c1 = answered(&source);
        let l1 = settled_transcript(&c1, &font);
        assert!(!l1.blocks[0].shortened);
        assert_eq!(
            l1.blocks[0]
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<String>(),
            source
        );
        let cache = c1.markdown_cache.borrow();
        assert!(
            cache.allocation_bytes() - cache.active.bytes() <= MAX_MARKDOWN_LAYOUT_CACHE_BYTES
                && cache.active.bytes() > 0
        );

        let c2 = answered(&"line\n".repeat(20_000));
        let l2 = settled_transcript(&c2, &font);
        let block = &l2.blocks[0];
        assert!(block.lines.len() >= 20_000);
        let offset = l2.offset_from_end(TranscriptScroll::Newest);
        let (_, block_top) = visible_blocks(l2.flow_heights(), l2.band_top, l2.band_bottom, offset)
            .into_iter()
            .find(|(i, _)| *i == 0)
            .unwrap();
        let range = block.visible_line_range(block_top + 20, l2.band_top, l2.band_bottom);
        let vis_limit =
            usize::try_from((l2.band_bottom - l2.band_top).div_euclid(message_line_height()) + 2)
                .unwrap();
        assert!(range.len() <= vis_limit && range.start > block.lines.len() / 2);
        let placed = placed_transcript_lines(
            &l2,
            DEFAULT_SIDEBAR_WIDTH,
            i32::try_from(INITIAL_WIDTH).unwrap(),
            offset,
        );
        assert_eq!(
            (
                placed.len(),
                placed.first().unwrap().index,
                placed.last().unwrap().index
            ),
            (range.len(), range.start, range.end - 1)
        );
        assert_eq!(
            transcript_position_at(
                &placed,
                placed[0].left as f32,
                l2.band_top - 1,
                |_, _, _| 10.0
            )
            .unwrap()
            .line,
            range.start
        );
        assert_eq!(
            transcript_position_at(
                &placed,
                placed[0].left as f32,
                l2.band_bottom + 1,
                |_, _, _| 10.0
            )
            .unwrap()
            .line,
            range.end - 1
        );
    }
}

#[test]
fn settings_layout_spend_fitted_paths_and_canvas_rendering() {
    let font = test_font();

    {
        let layout = two_row_settings_layout();
        assert_eq!(
            (cpu_target_label(80), cpu_target_label(100)),
            ("80%".to_owned(), "100%".to_owned())
        );
        let (track, default) = (layout.cpu_target, layout.cpu_target_default);
        assert!(
            track.y + track.height <= layout.spend.y
                && layout.spend.y + layout.spend.height <= layout.body.y
        );
        assert!(track.x + track.width < default.x && track.y == default.y);
        assert_eq!(
            layout.cpu_target_at(f64::from(track.x)),
            Some(MIN_TEST_WORKER_CPU_TARGET_PERCENT)
        );
        assert_eq!(
            layout.cpu_target_at(f64::from(track.x + track.width)),
            Some(MAX_TEST_WORKER_CPU_TARGET_PERCENT)
        );
        assert_eq!(
            layout.cpu_target_at(f64::from(track.x - 40)),
            Some(MIN_TEST_WORKER_CPU_TARGET_PERCENT)
        );
        assert_eq!(layout.cpu_target_at(f64::NAN), None);
        for pct in
            (MIN_TEST_WORKER_CPU_TARGET_PERCENT..=MAX_TEST_WORKER_CPU_TARGET_PERCENT).step_by(5)
        {
            let knob = layout.cpu_target_knob_x(pct);
            assert_eq!(layout.cpu_target_at(f64::from(knob)), Some(pct));
            assert!(
                knob - settings_slider_knob_radius() >= track.x as f32
                    && knob + settings_slider_knob_radius() <= (track.x + track.width) as f32
            );
        }
        assert_eq!(
            layout.cpu_target_at(f64::from(layout.cpu_target_knob_x(80)) + 1.0),
            Some(80)
        );
        let page_top = settings_page_content_top(
            DEFAULT_SIDEBAR_WIDTH,
            640,
            crate::header_height(DEFAULT_SIDEBAR_WIDTH, 640) + 18,
        );
        assert_eq!(
            settings_layout(DEFAULT_SIDEBAR_WIDTH, 640, 480, page_top, 5, 0).capacity,
            0
        );
        let end = settings_layout(DEFAULT_SIDEBAR_WIDTH, 640, 480, page_top, 5, usize::MAX);
        assert!(end.capacity > 0 && end.drawn_rows(usize::MAX, 5) > 0);
    }

    {
        assert_eq!(total_chat_spend_label([]), "$0.00");
        let (mut working, mut archived, mut tiny) = (
            ChatSpend::default(),
            ChatSpend::default(),
            ChatSpend::default(),
        );
        working.add_claude_usd(1.2);
        archived.add_claude_usd(0.05);
        archived.price_codex_usage(
            AgentModel::CodexSol,
            CodexTokenTotals {
                input: 1_000,
                cached_input: 0,
                output: 100,
            },
            0.0,
        );
        assert_eq!(
            total_chat_spend_label(
                [&working, &archived, &ChatSpend::default()]
                    .map(|s| (s, &crate::SpendAvailability::Readable))
            ),
            format!("${:.2}", working.total_usd() + archived.total_usd())
        );
        tiny.add_claude_usd(0.004);
        assert_eq!(
            total_chat_spend_label(
                [&tiny, &tiny].map(|s| (s, &crate::SpendAvailability::Readable))
            ),
            "<$0.01"
        );
    }

    {
        let (width, height) = (980, 640);
        let ctop = conversation_top(&font, None, DEFAULT_SIDEBAR_WIDTH, width);
        let tabs = settings_tabs_layout(DEFAULT_SIDEBAR_WIDTH, width, ctop);
        let ptop = settings_page_content_top(DEFAULT_SIDEBAR_WIDTH, width, ctop);
        let general = settings_layout(DEFAULT_SIDEBAR_WIDTH, width, height, ptop, 2, 0);
        let storage = worktree_storage_layout(DEFAULT_SIDEBAR_WIDTH, width, height, ptop);
        assert!(
            tabs.general.x + tabs.general.width < tabs.storage.x
                && tabs.storage.x + tabs.storage.width < tabs.providers.x
        );
        assert_eq!(
            (tabs.general.y, tabs.storage.y, tabs.providers.y),
            (ctop, ctop, ctop)
        );
        assert_eq!(
            tabs.general.y - crate::header_height(DEFAULT_SIDEBAR_WIDTH, width as u32),
            seeddesk_ui::appearance::metric(18)
        );
        assert!(
            tabs.providers.x + tabs.providers.width <= width
                && ptop >= tabs.general.y + tabs.general.height
        );
        assert!(general.body.y >= ptop && storage.body.y >= ptop && storage.capacity >= 1);
        assert!(
            storage.body.y + storage.body.height <= storage.path_field.y
                && storage.path_field.y == storage.add_button.y
                && storage.path_field.height == storage.add_button.height
        );

        let prov_top = settings_page_content_top(DEFAULT_SIDEBAR_WIDTH, 980, 100);
        for (scroll, backend) in Backend::ALL.into_iter().enumerate() {
            let area =
                crate::provider_button_area(DEFAULT_SIDEBAR_WIDTH, 980, prov_top, backend, scroll);
            assert!(
                area.x >= DEFAULT_SIDEBAR_WIDTH
                    && area.x + area.width <= 980
                    && area.y > prov_top
                    && area.y + area.height < 480
            );
        }

        let previous = seeddesk_ui::appearance::current();
        for size in seeddesk_ui::appearance::TextSize::CHECKED {
            let mut app = previous.clone();
            app.preferences.text_size = size;
            seeddesk_ui::appearance::adopt(app);
            for w in [640, 980, 1600] {
                for notice in [None, Some("A settings change could not be saved.")] {
                    let top = conversation_top(&font, notice, DEFAULT_SIDEBAR_WIDTH, w);
                    let bottom = crate::header_height(DEFAULT_SIDEBAR_WIDTH, w as u32)
                        + notice.map_or(0, |t| notice_height(&font, t, DEFAULT_SIDEBAR_WIDTH, w));
                    let tabs = settings_tabs_layout(DEFAULT_SIDEBAR_WIDTH, w, top);
                    assert_eq!(tabs.general.y - bottom, seeddesk_ui::appearance::metric(18));
                    assert_eq!(
                        settings_panel_target(
                            &font,
                            middle(tabs.general),
                            DEFAULT_SIDEBAR_WIDTH,
                            w,
                            1600,
                            top,
                            &SettingsPanel::default()
                        ),
                        Some(ClickTarget::SettingsGeneralPage)
                    );
                }
            }
        }
        seeddesk_ui::appearance::adopt(previous);
    }

    {
        for (path, max_w, size, check_prefix) in [
            (
                "/home/seeddesk/projects/a-directory-with-a-long-name/and/another/level/deeper",
                200,
                settings_path_text_size(),
                true,
            ),
            (
                "/tmp/fixture-worktrees/SeedDesk/chat-with-a-very-long-identity",
                180,
                header_worktree_path_size(),
                false,
            ),
        ] {
            let line = FittedPathLine::of(&font, path, max_w, size);
            assert!(line.spelled < path.len() && line.drawn.ends_with('…'));
            if check_prefix {
                assert_eq!(line.drawn.strip_suffix('…'), Some(&path[..line.spelled]));
                assert_eq!(
                    line.byte_at(&font, path, text_width(&font, &path[..5], size)),
                    5
                );
            }
            let mut sel = LineSelection::begin(TextPosition { line: 0, byte: 0 });
            sel.drag_to(TextPosition {
                line: 0,
                byte: line.byte_at(&font, path, 10_000.0),
            });
            assert_eq!(
                try_selected_lines_text(sel, [path].into_iter(), usize::MAX).unwrap(),
                path
            );
            assert_eq!(
                line.columns(&font, path, 0..path.len()),
                (0, text_width(&font, &line.drawn, size).round() as i32)
            );
        }

        let mounts = ["/tmp/one", "/home/seeddesk/two", "/srv/three"];
        let mut sel = LineSelection::begin(TextPosition { line: 0, byte: 5 });
        sel.drag_to(TextPosition {
            line: 2,
            byte: mounts[2].len(),
        });
        assert_eq!(
            try_selected_lines_text(sel, mounts.into_iter(), usize::MAX).unwrap(),
            "one\n/home/seeddesk/two\n/srv/three"
        );
    }

    {
        let plain = drawn_run("Hlm", Emphasis::default());
        let bold = drawn_run(
            "Hlm",
            Emphasis {
                bold: true,
                ..Emphasis::default()
            },
        );
        let ink = |rows: &Vec<Vec<u8>>| rows.iter().flatten().map(|c| u64::from(*c)).sum::<u64>();
        let rightmost = |rows: &Vec<Vec<u8>>| {
            rows.iter()
                .filter_map(|r| r.iter().rposition(|v| *v > 0))
                .max()
                .unwrap()
        };
        assert!(
            ink(&bold) > ink(&plain) && rightmost(&bold).saturating_sub(rightmost(&plain)) <= 2
        );

        let draw = |canvas: &mut Canvas<'_>| {
            draw_text(
                canvas,
                &font,
                2,
                18,
                "Mutator",
                seeddesk_ui::appearance::text_pixels(15.0),
                Color(255, 255, 255),
            )
        };
        let unscaled = painted_red_channel_at(80, 24, 1.0, draw);
        let scaled = painted_red_channel_at(80, 24, 2.0, draw);
        assert_eq!(
            (scaled.len(), scaled[0].len()),
            (unscaled.len() * 2, unscaled[0].len() * 2)
        );
        assert!(scaled.iter().flatten().any(|v| *v > 0));
        let doubled: Vec<_> = unscaled
            .iter()
            .flat_map(|r| {
                let d: Vec<u8> = r.iter().flat_map(|v| [*v, *v]).collect();
                [d.clone(), d]
            })
            .collect();
        assert_ne!(scaled, doubled);

        let lines: Vec<_> = (0..60).map(|i| format!("line {i}")).collect();
        let ml = manager_detail_layout(
            DEFAULT_SIDEBAR_WIDTH,
            INITIAL_WIDTH as i32,
            INITIAL_HEIGHT as i32,
            content_top(),
        );
        assert!(lines.len() > ml.rows);
        let bar = ml.scrollbar(&font, &lines, 0);
        let grip = bar.grip_area();
        let text_right = ml
            .rendered(&font, &lines, 0)
            .iter()
            .map(|r| {
                ml.text_left()
                    + text_width(
                        &font,
                        &lines[r.line][r.range.clone()],
                        manager_detail_text_size(),
                    )
                    .ceil() as i32
            })
            .max()
            .unwrap_or(0);
        assert!(grip.x >= text_right && grip.x + grip.width <= ml.body.x + ml.body.width);
        assert!(bar
            .press((f64::from(bar.x), f64::from(bar.track_top + 4)))
            .is_some());
        assert_eq!(
            bar.travel(),
            i64::try_from(ml.last_start(&font, &lines)).unwrap()
        );

        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        let first = "What would happen if I dragged the divider out far enough for a chat title to need the whole of the row it stands in?";
        chat.push_user_message(first);
        let title = chat.title();
        assert_eq!(title, first);
        let shown = |sb| {
            fit_text_prefix(
                &font,
                &title,
                chat_title_room(sb, false, false),
                chat_title_text_size(),
            )
        };
        let (narrow, def, wide) = (
            shown(MIN_SIDEBAR_WIDTH),
            shown(DEFAULT_SIDEBAR_WIDTH),
            shown(MAX_SIDEBAR_WIDTH),
        );
        assert!(
            narrow.chars().count() < def.chars().count()
                && def.chars().count() + 30 < wide.chars().count()
        );
        for (sb, s) in [
            (MIN_SIDEBAR_WIDTH, &narrow),
            (DEFAULT_SIDEBAR_WIDTH, &def),
            (MAX_SIDEBAR_WIDTH, &wide),
        ] {
            assert!(title.starts_with(s.trim_end_matches('…')));
            assert!(
                text_width(&font, s, chat_title_text_size())
                    <= chat_title_room(sb, false, false) as f32
            );
        }
    }
}

#[test]
fn prepared_messages_outbox_find_bar_and_progress_painting() {
    let font = test_font();
    let (width, height) = (980, 720);

    {
        let (_t, store) = test_chat_store();
        let waiting = "00000000000000000000000000000011";
        let spoken = "00000000000000000000000000000012";
        let fleet = PreparedFleet {
            own: 3,
            also: vec![FleetEntry {
                agent: ChatAgent::chosen(AgentModel::ClaudeOpus),
                chats: 3,
            }],
        };
        for (uuid, at) in [(waiting, 1_000), (spoken, 2_000)] {
            store
                .create_recorder(&test_created_record(uuid, at))
                .unwrap();
            store
                .write_chat_prepared(uuid, &["start the menu bar".into(), "and the clock".into()])
                .unwrap();
            store.write_chat_fleet(uuid, &fleet).unwrap();
        }
        store
            .open_recorder(spoken)
            .unwrap()
            .record(&TranscriptRecord::User {
                item: Some("user:prepared-opening".into()),
                text: "start the menu bar".into(),
                at_unix_ms: Some(3_000),
            })
            .unwrap();
        let (entries, _) = restore_stored_chats(&store).unwrap();
        let by_id = |id: &str| entries.iter().find(|e| e.identity() == id).unwrap();
        assert_eq!(
            by_id(waiting).chat.prepared,
            ["start the menu bar", "and the clock"]
        );
        assert_eq!(
            (
                by_id(waiting).chat.input.text(),
                by_id(waiting).enter_step()
            ),
            ("", EnterStep::Start)
        );
        assert_eq!(by_id(waiting).chat.fleet_to_send(), fleet);
        assert_eq!(by_id(spoken).chat.fleet_to_send(), PreparedFleet::default());
        assert_eq!(
            (
                by_id(waiting).chat.title().as_str(),
                by_id(spoken).chat.input.text()
            ),
            ("start the menu bar", "")
        );
    }

    {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.messages
            .push(test_message(Speaker::Agent, "the menu bar is running"));
        let rec = test_layout_transcript(&font, &chat, width, height);
        assert_eq!(
            (
                rec.blocks.len(),
                rec.prepared_hint,
                rec.flow_heights().len()
            ),
            (1, None, 1)
        );

        chat.prepared = vec!["and now the clock".into(), "then the tray".into()];
        chat.bump_sidecar_revision();
        let layout = test_layout_transcript(&font, &chat, width, height);
        assert_eq!(
            layout
                .blocks
                .iter()
                .map(|b| (b.message.speaker, b.standing))
                .collect::<Vec<_>>(),
            [
                (Speaker::Agent, MessageStanding::Recorded),
                (Speaker::User, MessageStanding::Prepared),
                (Speaker::User, MessageStanding::Prepared)
            ]
        );
        assert_eq!(
            layout.blocks[1]
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>(),
            ["and now the clock"]
        );
        assert_eq!(
            layout.blocks[2]
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>(),
            ["then the tray"]
        );
        assert_eq!(layout.prepared_hint, Some(1));
        assert_eq!(
            layout.flow_heights(),
            [
                layout.blocks[0].block_height,
                layout.blocks[1].block_height,
                layout.blocks[2].block_height,
                prepared_hint_block_height(1)
            ]
        );
        let line1 = prepared_line_layout(DEFAULT_SIDEBAR_WIDTH, width, 0, 1, false);
        assert_eq!(
            fit_text_prefix(
                &font,
                prepared_messages_hint(),
                line1.text_limit,
                prepared_hint_text_size()
            ),
            prepared_messages_hint()
        );

        chat.fleet = PreparedFleet {
            own: 3,
            also: vec![FleetEntry {
                agent: ChatAgent::chosen(AgentModel::CodexSol),
                chats: 3,
            }],
        };
        chat.bump_sidecar_revision();
        let wider = test_layout_transcript(&font, &chat, width, height);
        assert_eq!(
            (wider.prepared_hint, wider.flow_heights().last().copied()),
            (Some(2), Some(prepared_hint_block_height(2)))
        );
        assert_eq!(
            prepared_hint_block_height(2) - prepared_hint_block_height(1),
            message_line_height()
        );
        let names = prepared_line_layout(DEFAULT_SIDEBAR_WIDTH, width, 0, 2, false);
        let sonnet = ChatAgent::chosen(AgentModel::ClaudeSonnet).full_label();
        assert!(names.models.iter().all(|l| fit_text_prefix(
            &font,
            &sonnet,
            l.name_limit,
            prepared_hint_text_size()
        ) == sonnet));

        let plain = prepared_line_layout(DEFAULT_SIDEBAR_WIDTH, width, 400, 2, false);
        let with = prepared_line_layout(DEFAULT_SIDEBAR_WIDTH, width, 400, 2, true);
        for (p, w) in plain.models.iter().zip(&with.models) {
            assert_eq!((p.fewer, p.count, p.more), (w.fewer, w.count, w.more));
            assert_eq!(p.account, None);
            let acc = w.account.unwrap();
            assert!(
                acc.x + acc.width < w.fewer.x
                    && w.name_right < acc.x
                    && w.name_right < p.name_right
            );
        }
        assert_eq!(plain.add, with.add);
        let offered = [false, true];
        let (x, y) = middle(with.models[1].account.unwrap());
        assert_eq!(
            prepared_control_at(DEFAULT_SIDEBAR_WIDTH, width, 400, 2, &offered, x, y),
            Some(PreparedControl::Account { line: 1 })
        );
        let (x, y) = middle(with.models[0].account.unwrap());
        assert_eq!(
            prepared_control_at(DEFAULT_SIDEBAR_WIDTH, width, 400, 2, &offered, x, y),
            None
        );
        assert_eq!(
            prepared_control_area(
                DEFAULT_SIDEBAR_WIDTH,
                width,
                400,
                2,
                &offered,
                PreparedControl::Account { line: 0 }
            ),
            None
        );
        assert_eq!(
            prepared_control_area(
                DEFAULT_SIDEBAR_WIDTH,
                width,
                400,
                2,
                &offered,
                PreparedControl::Account { line: 1 }
            ),
            with.models[1].account
        );

        let l0 = &plain.models[0];
        assert_eq!(
            (l0.more.x + l0.more.width, plain.add.x + plain.add.width),
            (width - 34, width - 34)
        );
        assert_eq!(
            (l0.fewer.x + l0.fewer.width, l0.count.x + l0.count.width),
            (l0.count.x, l0.more.x)
        );
        assert!(
            l0.name_right <= l0.fewer.x
                && plain.text_right <= plain.add.x
                && l0.name_limit > 0
                && plain.text_limit > 0
        );
        assert_eq!(
            (
                plain.models[1].baseline - l0.baseline,
                plain.baseline - plain.models[1].baseline
            ),
            (message_line_height(), message_line_height())
        );
        let block = prepared_hint_block_height(2);
        for area in [
            l0.fewer,
            l0.count,
            l0.more,
            plain.models[1].fewer,
            plain.add,
        ] {
            assert!(
                area.y >= 400
                    && area.y + area.height <= 400 + block
                    && area.x > DEFAULT_SIDEBAR_WIDTH
            );
        }
        for starts in 0..=MAX_PREPARED_STARTS {
            assert!(
                text_width(&font, &starts_label(starts), prepared_hint_text_size()).ceil() as i32
                    <= l0.count.width
            );
        }
        assert!(
            text_width(&font, prepared_fleet_add_label(), prepared_hint_text_size()).ceil() as i32
                <= plain.add.width
        );
        for (area, sign) in [(l0.fewer, '−'), (l0.more, '+')] {
            let g = font.metrics(sign, prepared_hint_text_size());
            let top = l0.baseline - g.ymin - i32::try_from(g.height).unwrap();
            assert!(top >= area.y && l0.baseline - g.ymin <= area.y + area.height);
        }
        assert_eq!(
            prepared_control_at(
                DEFAULT_SIDEBAR_WIDTH,
                width,
                400,
                2,
                &[],
                middle(l0.fewer).0,
                middle(l0.fewer).1
            ),
            Some(PreparedControl::Step {
                line: 0,
                step: StartsStep::Fewer
            })
        );
        assert_eq!(
            prepared_control_at(
                DEFAULT_SIDEBAR_WIDTH,
                width,
                400,
                2,
                &[],
                middle(plain.models[1].more).0,
                middle(plain.models[1].more).1
            ),
            Some(PreparedControl::Step {
                line: 1,
                step: StartsStep::More
            })
        );
        assert_eq!(
            prepared_control_at(
                DEFAULT_SIDEBAR_WIDTH,
                width,
                400,
                2,
                &[],
                middle(plain.add).0,
                middle(plain.add).1
            ),
            Some(PreparedControl::AddModel)
        );
        let (cx, cy) = middle(l0.count);
        assert_eq!(
            prepared_control_at(DEFAULT_SIDEBAR_WIDTH, width, 400, 2, &[], cx, cy),
            None
        );
        assert_eq!(
            prepared_control_at(
                DEFAULT_SIDEBAR_WIDTH,
                width,
                400,
                2,
                &[],
                f64::from(plain.text_right - 20),
                cy
            ),
            None
        );
        assert_eq!(
            prepared_control_at(
                DEFAULT_SIDEBAR_WIDTH,
                width,
                400,
                2,
                &[],
                cx,
                f64::from(400 + block + 4)
            ),
            None
        );
        assert_eq!(
            prepared_control_at(DEFAULT_SIDEBAR_WIDTH, width, 400, 2, &[], f64::NAN, cy),
            None
        );
        assert_eq!(
            prepared_control_at(
                DEFAULT_SIDEBAR_WIDTH,
                width,
                400,
                1,
                &[],
                middle(plain.models[1].fewer).0,
                middle(plain.models[1].fewer).1
            ),
            None
        );

        const SECOND: &str = "11111111111111111111111111111111";
        const THIRD: &str = "22222222222222222222222222222222";
        let opus = AgentModel::ClaudeOpus;
        let mut achat = Chat::new(ChatAgent::chosen(opus));
        let mut accounts = AccountPanels::default();
        let mut listed = ProviderAccounts::new(AccountProvider::Claude.label());
        listed.accounts[0].name = Some("Main".into());
        for (id, name) in [(SECOND, "Second"), (THIRD, "Third")] {
            let mut acc = ProviderAccount::default_account(AccountProvider::Claude.label());
            acc.id = id.into();
            acc.name = Some(name.into());
            listed.accounts.push(acc);
        }
        listed.accounts[2].enabled = false;
        accounts.get_mut(AccountProvider::Claude).accounts = listed.clone();
        achat.prepared = vec!["Take this task on".into()];
        let own = achat.agent;
        achat
            .fleet
            .add(ChatAgent::chosen(AgentModel::CodexSol), own);
        achat.fleet.add(ChatAgent::Mixed, own);
        let labels = |c: &Chat| {
            prepared_account_offers(c, &accounts)
                .into_iter()
                .map(|o| o.map(|o| o.label))
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&achat), [Some("Auto".into()), None, None]);
        achat.start_accounts.choose(opus, Some(SECOND.into()));
        assert_eq!(labels(&achat)[0].as_deref(), Some("Second"));
        achat.start_accounts.choose(opus, Some(THIRD.into()));
        assert_eq!(labels(&achat)[0].as_deref(), Some("Auto"));
        achat
            .start_accounts
            .choose(opus, Some("33333333333333333333333333333333".into()));
        assert_eq!(labels(&achat)[0].as_deref(), Some("Auto"));
        assert_eq!(
            prepared_account_choices(&listed),
            [
                (None, "Auto".into()),
                (Some(DEFAULT_ACCOUNT.into()), "Main".into()),
                (Some(SECOND.into()), "Second".into())
            ]
        );
        achat.prepared.clear();
        assert_eq!(labels(&achat), [Some("Auto".into())]);
    }

    {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.messages
            .push(test_message(Speaker::Agent, "the menu bar is running"));
        chat.has_spoken_ever = true;
        let q1 = queued(
            "host-command:11111111-2222-4333-8444-555555555555:ab",
            "and now the clock",
        );
        let q2 = queued(
            "host-command:66666666-7777-4888-8999-aaaaaaaaaaaa:cd",
            "then the tray",
        );
        chat.queued = vec![q1, q2.clone()];
        let layout = test_layout_transcript(&font, &chat, width, height);
        assert_eq!(
            layout
                .blocks
                .iter()
                .map(|b| (b.message.speaker, b.standing))
                .collect::<Vec<_>>(),
            [
                (Speaker::Agent, MessageStanding::Recorded),
                (Speaker::User, MessageStanding::Queued),
                (Speaker::User, MessageStanding::Queued)
            ]
        );
        assert_eq!((layout.recorded_blocks(), layout.prepared_hint), (1, None));
        assert!(layout.blocks[1].standing.unsaid() && !layout.blocks[0].standing.unsaid());

        let mut opening = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        opening.prepared = vec!["start the menu bar".into()];
        opening.queued = vec![queued(
            "host-command:11111111-2222-4333-8444-555555555555:ab",
            "start the menu bar",
        )];
        assert_eq!(
            test_layout_transcript(&font, &opening, width, height)
                .blocks
                .iter()
                .map(|b| b.standing)
                .collect::<Vec<_>>(),
            [MessageStanding::Prepared]
        );

        let req = "11111111-2222-4333-8444-555555555555";
        let origin = submitted_item_prefix(req);
        let host_item = format!("{origin}abcd");
        assert_eq!(queued(&host_item, "and now the clock").origin(), origin);
        assert_ne!(
            queued(&host_item, "and now the clock").origin(),
            submitted_item_prefix("66666666-7777-4888-8999-aaaaaaaaaaaa")
        );
        assert_eq!(
            queued("recovered-outbox-entry", "text").origin(),
            "recovered-outbox-entry"
        );

        let sub = PendingSharedSubmission {
            personal_takeover: None,
            after_explicit_stop: None,
            request_id: req.into(),
            text: "and now the clock".into(),
            opening: None,
        };
        let accepted = queued(&host_item, "and now the clock");
        let mut c = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        assert!(!c.carries_submitted_message(&origin));
        assert!(stand_queued_messages(
            std::slice::from_ref(&accepted),
            Some(&accepted),
            Some(&sub),
            &mut c
        ));
        assert_eq!(c.queued, std::slice::from_ref(&accepted));
        c.apply_record(&TranscriptRecord::User {
            item: Some(host_item),
            text: "and now the clock".into(),
            at_unix_ms: None,
        });
        assert!(
            c.carries_submitted_message(&origin)
                && !c.carries_submitted_message(&submitted_item_prefix(
                    "66666666-7777-4888-8999-aaaaaaaaaaaa"
                ))
        );
        assert!(stand_queued_messages(
            std::slice::from_ref(&accepted),
            Some(&accepted),
            Some(&sub),
            &mut c
        ));
        assert!(c.queued.is_empty());
        assert!(stand_queued_messages(
            std::slice::from_ref(&q2),
            Some(&accepted),
            Some(&sub),
            &mut c
        ));
        assert_eq!(c.queued, [q2]);

        let mut rec = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        rec.apply_record(&TranscriptRecord::User {
            item: Some("recovered-outbox-entry-2".into()),
            text: "and now the clock".into(),
            at_unix_ms: None,
        });
        assert!(
            rec.carries_submitted_message("recovered-outbox-entry-2")
                && !rec.carries_submitted_message("recovered-outbox-entry")
        );
    }

    {
        let wide = find_bar_layout(DEFAULT_SIDEBAR_WIDTH, 1600, content_top());
        assert_eq!(wide.field.width, find_field_width());
        assert!(wide.counter.is_some());
        let mut left = wide.field.x + wide.field.width;
        for area in [wide.counter, wide.previous, wide.next, wide.close]
            .into_iter()
            .flatten()
        {
            assert!(
                area.x >= left
                    && area.x + area.width <= wide.bar.x + wide.bar.width
                    && area.y >= wide.bar.y
                    && area.y + area.height <= wide.bar.y + wide.bar.height
            );
            left = area.x + area.width;
        }
        for ctrl in FindControl::ALL {
            let a = wide.control(ctrl).unwrap();
            assert_eq!(
                wide.control_at((f64::from(a.x + 1), f64::from(a.y + 1))),
                Some(ctrl)
            );
        }
        assert_eq!(
            wide.control_at((f64::from(wide.field.x + 1), f64::from(wide.field.y + 1))),
            None
        );
        let mut offered = usize::MAX;
        for w in (DEFAULT_SIDEBAR_WIDTH..=1600).rev().step_by(11) {
            let l = find_bar_layout(DEFAULT_SIDEBAR_WIDTH, w, content_top());
            let standing = usize::from(l.counter.is_some())
                + FindControl::ALL
                    .into_iter()
                    .filter(|c| l.control(*c).is_some())
                    .count();
            assert!(
                standing <= offered
                    && l.field.width >= 1
                    && l.field.x >= DEFAULT_SIDEBAR_WIDTH
                    && l.bar.width > FIND_BAR_INSET * 2
            );
            if standing > 0 {
                assert!(l.field.width >= FIND_FIELD_MIN_WIDTH);
            }
            offered = standing;
        }
        assert_eq!(offered, 0);

        let plain = transcript_band(height, transcript_top(content_top(), false), false, 1);
        let finding = transcript_band(height, transcript_top(content_top(), true), false, 1);
        assert_eq!((finding.0 - plain.0, finding.1), (find_bar_band(), plain.1));
        let fl = find_bar_layout(DEFAULT_SIDEBAR_WIDTH, width, content_top());
        assert!(
            fl.bar.y >= content_top()
                && fl.bar.y + fl.bar.height <= finding.0
                && fl.bar.x >= DEFAULT_SIDEBAR_WIDTH
                && fl.bar.x + fl.bar.width
                    <= width - scrollbar_width() - SCROLLBAR_TRANSCRIPT_MARGIN
        );

        let chat = searchable_chat();
        let mut find = TranscriptFind::new();
        find.query.insert_str("menu bar");
        find.reconcile(&searchable_layout(&font, &chat));
        assert_eq!(find.matches.len(), 1);
        find.cursor = Some(find.matches[0].position());
        let marked = |w: i32, h: i32, scroll: TranscriptScroll| {
            let mut c = searchable_chat();
            c.scroll = scroll;
            let px = paint_conversation(
                &font,
                &c,
                w,
                h,
                Some(FindView {
                    find: &find,
                    hovered: Some(FindControl::Next),
                    caret_visible: true,
                }),
            );
            let cur = find_current_match_color();
            px.as_chunks::<4>().0.contains(&[cur.2, cur.1, cur.0, 255])
        };
        let revealed = searchable_layout(&font, &chat)
            .revealing(TranscriptScroll::Newest, find.matches[0].line);
        assert!(
            marked(width, height, revealed) && !marked(width, height, TranscriptScroll::Newest)
        );
        for (w, h) in [(420, 320), (DEFAULT_SIDEBAR_WIDTH + 60, 260)] {
            assert!(find_bar_layout(DEFAULT_SIDEBAR_WIDTH, w, content_top())
                .close
                .is_none());
            let _ = marked(w, h, revealed);
        }
    }

    {
        let sent = themed(|p| p.transcript.user_bubble);
        let faded = mix_color(sent, window_background_color(), PREPARED_BUBBLE_FADE);
        assert!(
            window_background_color().0 < faded.0
                && faded.0 < sent.0
                && window_background_color().2 < faded.2
                && faded.2 < sent.2
        );
        let painted = |prepared: bool| {
            let mut c = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
            if prepared {
                c.prepared = vec!["start the menu bar".into()];
            } else {
                c.messages
                    .push(test_message(Speaker::User, "start the menu bar"));
            }
            let px = paint_conversation(&font, &c, width, height, None);
            (count_bgra(&px, sent), count_bgra(&px, faded))
        };
        let (sp, fp) = painted(false);
        assert!(sp > 0 && fp == 0);
        let (sp, fp) = painted(true);
        assert!(sp == 0 && fp > 0);

        let text = "I found the parser, so I'll check its tests next.";
        let paint_msg = |msg: ChatMessage| {
            let mut c = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
            c.messages.push(msg);
            paint_conversation(&font, &c, width, height, None)
        };
        let answer = paint_msg(ChatMessage {
            speaker: Speaker::Agent,
            text: text.into(),
            item_id: Some("msg_A#2".into()),
            model: None,
            at_unix_ms: None,
        });
        let progress = paint_msg(ChatMessage {
            speaker: Speaker::System,
            text: text.into(),
            item_id: Some(progress_item(Some(AgentModel::ClaudeOpus), "msg_A#1")),
            model: None,
            at_unix_ms: None,
        });
        let (ans_b, sys_b) = (
            themed(|p| p.transcript.answer_bubble),
            themed(|p| p.transcript.system_bubble),
        );
        assert!(count_bgra(&answer, ans_b) > 0);
        for b in [ans_b, sys_b, failure_bubble_color()] {
            assert_eq!(count_bgra(&progress, b), 0);
        }
        let rule = mix_color(
            AgentModel::ClaudeOpus.accent(),
            window_background_color(),
            PROGRESS_ACCENT_FADE,
        );
        assert!(count_bgra(&progress, rule) >= usize::try_from(quote_bar_width() * 12).unwrap());
        let lum = |px: &[u8]| u32::from(px[0]) + u32::from(px[1]) + u32::from(px[2]);
        let (ans_hi, prog_hi) = answer
            .as_chunks::<4>()
            .0
            .iter()
            .zip(progress.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .fold((0, 0), |(am, pm), (a, b)| (am.max(lum(a)), pm.max(lum(b))));
        let bg = window_background_color();
        let dim = mix_color(message_text_color(), bg, PROGRESS_TEXT_FADE);
        assert!(
            prog_hi > lum(&[bg.2, bg.1, bg.0])
                && prog_hi <= lum(&[dim.2, dim.1, dim.0])
                && prog_hi < ans_hi
        );
    }
}

#[test]
fn chat_ordering_fan_out_brackets_lineage_rails_and_restoration() {
    {
        let (_t, store) = test_chat_store();
        let (first, second, third) = (
            "00000000000000000000000000000008",
            "00000000000000000000000000000009",
            "0000000000000000000000000000000a",
        );
        for (id, at) in [(first, 1_000), (second, 2_000), (third, 3_000)] {
            store.create_recorder(&test_created_record(id, at)).unwrap();
        }
        store.write_chat_order(third, 0).unwrap();
        store.write_chat_order(first, 1).unwrap();
        let (mut entries, _) = restore_stored_chats(&store).unwrap();
        assert_eq!(
            entries.iter().map(ChatEntry::identity).collect::<Vec<_>>(),
            vec![third, first, second]
        );
        assert_eq!(
            (entries[0].chat.order, entries[2].chat.order),
            (Some(0), None)
        );
        entries.reverse();
        sort_chats_by_creation(&mut entries);
        sort_chats_by_stored_place(&mut entries);
        assert_eq!(
            entries.iter().map(ChatEntry::identity).collect::<Vec<_>>(),
            vec![third, first, second]
        );

        let (_t, s2) = test_chat_store();
        let (older, newer) = (
            "0000000000000000000000000000000b",
            "0000000000000000000000000000000c",
        );
        for (id, at) in [(older, 1_000), (newer, 2_000)] {
            s2.create_recorder(&test_created_record(id, at)).unwrap();
            s2.write_chat_order(id, 2).unwrap();
        }
        let (mut e2, _) = restore_stored_chats(&s2).unwrap();
        for _ in 0..3 {
            sort_chats_by_stored_place(&mut e2);
            assert_eq!(
                e2.iter().map(ChatEntry::identity).collect::<Vec<_>>(),
                vec![older, newer]
            );
        }

        let (_t, s3) = test_chat_store();
        let (origin, stranger, copy) = (
            "00000000000000000000000000000021",
            "00000000000000000000000000000022",
            "00000000000000000000000000000023",
        );
        for (i, (id, at)) in [(origin, 1_000), (stranger, 2_000), (copy, 3_000)]
            .into_iter()
            .enumerate()
        {
            s3.create_recorder(&test_created_record(id, at)).unwrap();
            s3.write_chat_order(id, i as u32).unwrap();
        }
        s3.write_chat_group(origin, origin).unwrap();
        s3.write_chat_group(copy, origin).unwrap();
        let (e3, _) = restore_stored_chats(&s3).unwrap();
        assert_eq!(
            e3.iter().map(ChatEntry::identity).collect::<Vec<_>>(),
            vec![origin, copy, stranger]
        );
        assert_eq!(
            (e3[1].chat.group.as_deref(), &e3[2].chat.group),
            (Some(origin), &None)
        );
        assert_eq!(
            chat_attention_state(&e3[0], None, false, false).group,
            Some(u128::from_str_radix(origin, 16).unwrap())
        );
        assert_eq!(chat_attention_state(&e3[2], None, false, false).group, None);

        let (_t, s4) = test_chat_store();
        let (named, unnamed) = (
            "00000000000000000000000000000005",
            "00000000000000000000000000000006",
        );
        for (id, at) in [(named, 1_000), (unnamed, 2_000)] {
            s4.create_recorder(&test_created_record(id, at))
                .unwrap()
                .record(&TranscriptRecord::User {
                    item: Some(format!("user:restored-{id}")),
                    text: "first message".into(),
                    at_unix_ms: None,
                })
                .unwrap();
        }
        s4.write_chat_name(named, "Pointer slam rebaseline")
            .unwrap();
        s4.write_chat_archived(unnamed, true).unwrap();
        s4.write_chat_merged(named, &"f".repeat(40)).unwrap();
        let (e4, _) = restore_stored_chats(&s4).unwrap();
        assert_eq!(
            (e4[0].chat.title().as_str(), e4[1].chat.title().as_str()),
            ("Pointer slam rebaseline", "first message")
        );
        assert!(!e4[0].chat.archived && e4[1].chat.archived);
        assert_eq!(
            (&e4[0].chat.merged, &e4[1].chat.merged),
            (&Some("f".repeat(40)), &None)
        );

        let landed_oid = "d".repeat(40);
        let mut snap = test_manager_snapshot(ManagerPhase::Idle);
        snap.proposals.push(test_proposal(
            "mutator/00000000000000000000000000000008/chat-1",
            ProposalStatus::Landed {
                canonical_oid: landed_oid.clone(),
            },
        ));
        snap.proposals.push(test_proposal(
            "mutator/00000000000000000000000000000009/chat-2",
            ProposalStatus::Queued,
        ));
        snap.proposals.push(test_proposal(
            "feature/manual-branch",
            ProposalStatus::Landed {
                canonical_oid: "e".repeat(40),
            },
        ));
        assert_eq!(
            landed_chat_identities(&snap),
            vec![("00000000000000000000000000000008", landed_oid.as_str())]
        );
    }

    {
        let (g, o) = (Some("aa"), Some("bb"));
        assert_eq!(
            group_gathering_order(&[g, None, o, g, o, None]),
            vec![0, 3, 1, 2, 4, 5]
        );
        for arr in [
            vec![None, None, None],
            vec![g, g, None, o, o],
            vec![None, g, g, g],
        ] {
            assert_eq!(
                group_gathering_order(&arr),
                (0..arr.len()).collect::<Vec<_>>()
            );
        }
        let torn = [g, o, g, o, g];
        let once = group_gathering_order(&torn);
        assert_eq!(once, vec![0, 2, 4, 1, 3]);
        let gathered: Vec<_> = once.iter().map(|&i| torn[i]).collect();
        assert_eq!(
            group_gathering_order(&gathered),
            (0..gathered.len()).collect::<Vec<_>>()
        );
        assert!(group_gathering_order(&[]).is_empty());

        let list = [None, g, g, g, o, None];
        for i in 1..=3 {
            assert_eq!(group_block(&list, i), 1..4);
        }
        assert_eq!(
            (
                group_block(&list, 0),
                group_block(&list, 4),
                group_block(&list, 5)
            ),
            (0..1, 4..5, 5..6)
        );
        assert!(group_block(&list, 6).is_empty() && group_block(&[], 0).is_empty());

        let all = [true; 5];
        for (block, at, want) in [
            (0..2, 0, 0),
            (0..2, 1, 1),
            (0..2, 3, 3),
            (3..5, 0, 0),
            (0..2, 9, 3),
        ] {
            assert_eq!(chat_block_destination(&all, block, at), want);
        }
        let sparse = [true, false, true, true, false];
        assert_eq!(
            (
                chat_block_destination(&sparse, 2..4, 0),
                chat_block_destination(&sparse, 2..4, 1)
            ),
            (0, 1)
        );

        let rows = [
            None,
            Some("aa"),
            Some("aa"),
            Some("bb"),
            Some("bb"),
            None,
            Some("aa"),
            Some("cc"),
        ];
        let runs = chat_group_runs(&rows, &[]);
        assert_eq!(
            runs.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>(),
            vec![1..3, 3..5]
        );
        assert!(runs[0].1 == chat_group_color("aa") && runs[0].1 != runs[1].1);
        assert!(
            chat_group_runs(&[None, None], &[]).is_empty()
                && chat_group_runs(&[Some("aa"), None, Some("aa")], &[]).is_empty()
        );
        for group in ["aa", &"0".repeat(32), &"f".repeat(32)] {
            assert!(
                chat_group_color(group) == chat_group_color(group)
                    && chat_group_colors().contains(&chat_group_color(group))
            );
        }

        let mut items = vec!['a', 'b', 'c', 'd'];
        move_range_in_list(&mut items, 0, 1, 2);
        assert_eq!(items, ['b', 'c', 'a', 'd']);
        move_range_in_list(&mut items, 2, 1, 0);
        assert_eq!(items, ['a', 'b', 'c', 'd']);
        for (from, len, to) in [(3, 1, 3), (4, 1, 0), (0, 1, 4)] {
            move_range_in_list(&mut items, from, len, to);
        }
        assert_eq!(items, ['a', 'b', 'c', 'd']);

        let mut b = vec!['a', 'b', 'c', 'd', 'e'];
        move_range_in_list(&mut b, 1, 2, 2);
        assert_eq!(b, ['a', 'd', 'b', 'c', 'e']);
        move_range_in_list(&mut b, 2, 2, 0);
        assert_eq!(b, ['b', 'c', 'a', 'd', 'e']);
        move_range_in_list(&mut b, 0, 2, 3);
        assert_eq!(b, ['a', 'd', 'e', 'b', 'c']);
        move_range_in_list(&mut b, 3, 2, 0);
        assert_eq!(b, ['b', 'c', 'a', 'd', 'e']);
        for (from, len, to) in [(3, 3, 0), (0, 3, 3), (0, 0, 2)] {
            move_range_in_list(&mut b, from, len, to);
        }
        assert_eq!(b, ['b', 'c', 'a', 'd', 'e']);
    }

    {
        let (width, height) = (DEFAULT_SIDEBAR_WIDTH, 1200);
        assert!(sidebar_chat_capacity(height as u32, false) >= 4);
        let color = chat_group_colors()[0];
        let (group, unpainted) = ((color.0, color.1, color.2), (0, 0, 0));
        let paint_bracket = |top: i32, rows: usize| {
            let mut px = vec![0_u8; (width * height * 4) as usize];
            let mut canvas = Canvas::over(&mut px, width, height, 1.0);
            render_chat_group_bracket(
                &mut canvas,
                width,
                0,
                chat_list_span(height, false),
                top,
                rows,
                color,
            );
            move |x: i32, y: i32| {
                let i = ((y * width + x) * 4) as usize;
                (px[i + 2], px[i + 1], px[i])
            }
        };
        let at = paint_bracket(chat_list_top(false), 3);
        let mid_y = chat_list_top(false) + chat_row_height() / 2;
        assert_eq!(
            at(
                width / 2,
                chat_list_top(false) + chat_row_height() + CHAT_ROW_GAP / 2
            ),
            group
        );
        assert_eq!(
            (
                at(SIDEBAR_PADDING - CHAT_GROUP_INSET, mid_y),
                at(SIDEBAR_PADDING - CHAT_GROUP_INSET - 1, mid_y)
            ),
            (group, unpainted)
        );
        assert_eq!(
            (
                at(width - SIDEBAR_PADDING + CHAT_GROUP_INSET - 1, mid_y),
                at(width - SIDEBAR_PADDING + CHAT_GROUP_INSET, mid_y)
            ),
            (group, unpainted)
        );
        let stride = chat_row_height() + CHAT_ROW_GAP;
        let last = chat_list_top(false) + stride * 2 + chat_row_height() + CHAT_GROUP_INSET;
        assert_eq!(
            (at(width / 2, last - 1), at(width / 2, last)),
            (group, unpainted)
        );
        let clipped = paint_bracket(chat_list_row_top(0, 2, false), 4);
        assert_eq!(
            (
                clipped(width / 2, chat_list_top(false) - CHAT_GROUP_INSET),
                clipped(width / 2, chat_list_top(false) - CHAT_GROUP_INSET - 1)
            ),
            (group, unpainted)
        );
        assert_eq!(
            paint_bracket(chat_list_top(false), 0)(width / 2, mid_y),
            unpainted
        );

        let paint_rails = |rails: &[ChatLineageRail], first: usize| {
            let mut px = vec![0_u8; (width * height * 4) as usize];
            let mut canvas = Canvas::over(&mut px, width, height, 1.0);
            render_chat_lineage_rails(&mut canvas, height, rails, &[], first, false);
            move |x: i32, y: i32| {
                let i = ((y * width + x) * 4) as usize;
                (px[i + 2], px[i + 1], px[i])
            }
        };
        let thread = (
            chat_lineage_color().0,
            chat_lineage_color().1,
            chat_lineage_color().2,
        );
        let center = |row: i32| chat_list_top(false) + row * stride + chat_row_height() / 2;
        let lane = CHAT_LINEAGE_LANES[0];
        let rails = [ChatLineageRail {
            parent_row: 0,
            child_rows: vec![2],
            lane: 0,
        }];
        let at = paint_rails(&rails, 0);
        assert_eq!(
            (
                at(lane + 1, center(1)),
                at(SIDEBAR_PADDING - 1, center(0)),
                at(SIDEBAR_PADDING + CHAT_LINEAGE_TAB - 1, center(2))
            ),
            (thread, thread, thread)
        );
        for y in 0..height {
            for x in (SIDEBAR_PADDING + CHAT_LINEAGE_TAB)..width {
                assert_eq!(at(x, y), unpainted);
            }
        }
        assert_eq!(
            (
                at(SIDEBAR_PADDING - 1, center(1)),
                at(SIDEBAR_PADDING + 1, center(1))
            ),
            (unpainted, unpainted)
        );
        assert_eq!(
            at(SIDEBAR_PADDING + 3, center(0) - CHAT_LINEAGE_TRUNK / 2),
            thread
        );
        assert_eq!(
            at(SIDEBAR_PADDING + 3, center(2) - CHAT_LINEAGE_TRUNK / 2),
            unpainted
        );
        assert_eq!(
            at(SIDEBAR_PADDING + 3, center(2) - CHAT_LINEAGE_TAB / 2),
            thread
        );

        let chain = [
            ChatLineageRail {
                parent_row: 1,
                child_rows: vec![2],
                lane: 1,
            },
            ChatLineageRail {
                parent_row: 0,
                child_rows: vec![1],
                lane: 0,
            },
        ];
        let at_chain = paint_rails(&chain, 0);
        assert_eq!(
            (
                at_chain(SIDEBAR_PADDING + 3, center(1) - CHAT_LINEAGE_TRUNK / 2),
                at_chain(CHAT_LINEAGE_LANES[0] + 1, center(1)),
                at_chain(CHAT_LINEAGE_LANES[1] + 1, center(1))
            ),
            (thread, thread, thread)
        );

        let at_top = paint_rails(&rails, 2);
        assert_eq!(
            (
                at_top(lane + 1, chat_list_top(false)),
                at_top(lane + 1, chat_list_top(false) - 1)
            ),
            (thread, unpainted)
        );
    }
}

#[test]
fn picker_catalog_wrapping_and_enabled_backend_filtering() {
    for model in AgentModel::ALL {
        assert!(!model.label().is_empty() && !model.short_label().is_empty());
        assert_eq!(
            model.full_label(),
            format!("{} {}", model.backend_label(), model.label())
        );
        let qualified = format!("{}:{}", model.backend_diagnostic_name(), model.id());
        let mut expected = match model.codex_reasoning_effort() {
            Some(effort) => format!("{qualified}-{effort}"),
            None => qualified,
        };
        if let Some(program) = model.codex_access_program() {
            expected.push('-');
            expected.push_str(program);
        }
        assert_eq!(model.context_key(), expected);
        assert!(AgentModel::DURABLE.contains(&model));
    }
    assert_eq!(
        AgentModel::ALL
            .map(AgentModel::context_key)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len(),
        AgentModel::ALL.len()
    );
    assert_eq!(
        AgentModel::DURABLE
            .map(AgentModel::context_key)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len(),
        AgentModel::DURABLE.len()
    );

    let grid = PickerGrid::every_backend();
    let mut every = AgentModel::ALL.map(PickerChoice::Single).to_vec();
    every.push(PickerChoice::Mixed);
    assert_eq!(PickerChoice::ALL.to_vec(), every);
    let expected: Vec<_> = every
        .into_iter()
        .filter(|c| !matches!(c, PickerChoice::Single(m) if m.is_security_model()))
        .collect();
    assert_eq!(grid.choices().collect::<Vec<_>>(), expected);
    let rows = grid.rows();
    assert!(rows.iter().all(|r| (1..=3).contains(&r.choices.len())));
    assert_eq!(
        (
            rows[rows.len() - 1].choices.as_slice(),
            grid.cell(PickerChoice::Mixed)
        ),
        ([PickerChoice::Mixed].as_slice(), Some((rows.len() - 1, 0)))
    );
    assert!(!rows[0].heading.is_empty());
    for (r, opts) in rows.iter().enumerate() {
        assert!(!opts.heading.is_empty() || (r > 0 && opts.is_continuation()));
    }
    assert_eq!(
        (
            rows[0].heading,
            rows[0].choices.len(),
            rows[1].is_continuation(),
            rows[1].choices.len()
        ),
        ("Flagship", 2, true, 2)
    );
    let no_gem = PickerGrid::offering(&BTreeSet::from([Backend::Codex, Backend::Claude]));
    assert_eq!(
        (
            no_gem.rows()[0].heading,
            no_gem.rows()[0].choices.len(),
            no_gem.rows()[1].is_continuation()
        ),
        ("Flagship", 3, false)
    );
    assert_eq!(PickerChoice::Mixed.agent(), ChatAgent::Mixed);

    let first = grid.first();
    assert_eq!(
        (first, grid.cell(first)),
        (PickerChoice::ALL[0], Some((0, 0)))
    );
    assert_eq!(
        (
            grid.moved(PickerChoice::Mixed, 0, 1),
            grid.moved(first, 0, -1),
            grid.moved(PickerChoice::Mixed, 1, 0),
            grid.moved(PickerChoice::Mixed, -1, 0)
        ),
        (
            first,
            PickerChoice::Mixed,
            PickerChoice::Mixed,
            PickerChoice::Mixed
        )
    );
    assert_eq!(
        grid.cell(grid.moved(PickerChoice::Mixed, 0, -1)),
        Some((rows.len() - 2, 0))
    );
    let h = i32::try_from(rows.len()).unwrap();
    for choice in grid.choices() {
        let (r, c) = grid.cell(choice).unwrap();
        let w = rows[r].choices.len();
        assert_eq!(
            (
                grid.moved(choice, 0, 0),
                grid.cell(grid.moved(choice, 1, 0)),
                grid.moved(grid.moved(choice, 1, 0), -1, 0),
                grid.moved(choice, 0, h)
            ),
            (choice, Some((r, (c + 1) % w)), choice, choice)
        );
        let below = (r + 1) % rows.len();
        assert_eq!(
            grid.cell(grid.moved(choice, 0, 1)),
            Some((below, c.min(rows[below].choices.len() - 1)))
        );
        assert!(
            !choice.headline().is_empty()
                && !choice.subhead().is_empty()
                && !choice.description().is_empty()
                && !choice.diagnostic_name().is_empty()
        );
    }

    let catalog_headings: Vec<_> = grid.rows().iter().map(|r| r.heading).collect();
    let tiles_h = |g: &PickerGrid| {
        picker_layout(
            DEFAULT_SIDEBAR_WIDTH,
            INITIAL_WIDTH,
            INITIAL_HEIGHT,
            false,
            g,
        )
        .card
        .height
    };
    for enabled in [
        BTreeSet::from([Backend::Claude]),
        BTreeSet::from([Backend::Codex, Backend::Claude]),
        BTreeSet::from([Backend::Gemini]),
        BTreeSet::new(),
    ] {
        let sub = PickerGrid::offering(&enabled);
        let mut want: Vec<_> = AgentModel::ALL
            .into_iter()
            .filter(|m| m.backend().is_some_and(|b| enabled.contains(&b)) && !m.is_security_model())
            .map(PickerChoice::Single)
            .collect();
        want.push(PickerChoice::Mixed);
        assert_eq!(sub.choices().collect::<Vec<_>>(), want);
        assert!(sub.rows().iter().all(|r| !r.choices.is_empty()));
        assert_eq!(
            sub.rows().last().map(|r| r.choices.as_slice()),
            Some([PickerChoice::Mixed].as_slice())
        );
        let mut cat_iter = catalog_headings.iter();
        assert!(sub.rows().iter().all(|r| cat_iter.any(|h| *h == r.heading)));
        assert!(sub.rows().len() <= grid.rows().len());
        if sub.rows().len() < grid.rows().len() {
            assert!(tiles_h(&sub) < tiles_h(&grid));
        }
        assert_eq!(sub.first(), want[0]);
        for c in sub.choices() {
            for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                assert!(sub.cell(sub.moved(c, dx, dy)).is_some());
            }
        }
        for m in AgentModel::ALL
            .into_iter()
            .filter(|m| !m.backend().is_some_and(|b| enabled.contains(&b)))
        {
            let hidden = PickerChoice::Single(m);
            assert_eq!(
                (sub.cell(hidden), sub.moved(hidden, 1, 0)),
                (None, sub.first())
            );
        }
    }
}

#[test]
fn headless_typing_geometry_and_prepared_opening_controls() {
    seeddesk_test_seal::seal_test!();

    {
        let mut w = HeadlessMutator::open();
        let idx = w.store_chat("00000000000000000000000000000723");
        w.mutator.select_chat(idx);
        w.focus();
        w.mutator.chats[idx].chat.messages.push(test_message(
            Speaker::Agent,
            format!(
                "# A recorded heading\n\n{}",
                "A recorded paragraph with **emphasis** and words that wrap onto several lines. "
                    .repeat(12)
            ),
        ));
        w.mutator.chats[idx].chat.invalidate_layout();
        let geometry = |w: &HeadlessMutator| {
            let v = &w.mutator;
            let e = &v.chats[idx];
            layout_transcript(
                &v.font,
                &e.chat,
                v.sidebar_width,
                v.transcript_width(),
                v.question_transcript_height(),
                v.transcript_top(),
                false,
                chat_background_tasks_block(e),
                v.field_rows(),
                v.scale,
            )
            .blocks
            .iter()
            .map(|b| {
                (
                    b.bubble_width,
                    b.bubble_height,
                    b.lines.iter().map(|l| l.size.to_bits()).collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>()
        };
        for (width, height) in [(640, 480), (980, 480), (1200, 720)] {
            w.resize(width, height);
            w.mutator.chats[idx].chat.input = seeddesk_ui::text_edit::Editor::default();
            w.mutator.frames.invalidate();
            w.draw();
            let before = geometry(&w);
            let misses = w.mutator.chats[idx]
                .chat
                .markdown_cache
                .borrow()
                .layout_misses;
            for _ in 0..20 {
                w.type_text("word ");
                w.draw();
                let _ = w.mutator.reader_description();
                assert_eq!(geometry(&w), before);
                assert_eq!(
                    w.mutator.chats[idx]
                        .chat
                        .markdown_cache
                        .borrow()
                        .layout_misses,
                    misses
                );
            }
        }
    }

    {
        let mut desk = HeadlessMutator::open_with_providers();
        let idx = desk.store_chat("00000000000000000000000000000724");
        desk.mutator.select_chat(idx);
        desk.focus();
        desk.settle_filesystem();
        desk.mutator.chats[idx].chat.prepared = vec!["Take this task on".into()];
        desk.mutator.chats[idx].chat.fleet = PreparedFleet {
            own: 2,
            also: vec![FleetEntry {
                agent: ChatAgent::Mixed,
                chats: 1,
            }],
        };
        let model = desk.mutator.chats[idx].chat.agent.model().unwrap();
        let provider = crate::AccountProvider::of(model.backend().unwrap()).unwrap();
        let mut accounts = crate::ProviderAccounts::new(provider.label());
        let mut second = crate::ProviderAccount::default_account(provider.label());
        second.id = "11111111111111111111111111111111".into();
        accounts.accounts.push(second);

        for with_accounts in [false, true] {
            accounts.accounts[1].enabled = with_accounts;
            desk.mutator.settings.accounts.get_mut(provider).accounts = accounts.clone();
            for (width, height) in [(980, 720), (1200, 800)] {
                desk.resize(width, height);
                desk.mutator.frames.invalidate();
                desk.draw();
                let frame = desk.window_frame();
                let v = &desk.mutator;
                let chat = &v.chats[idx].chat;
                let layout = layout_transcript(
                    &v.font,
                    chat,
                    v.sidebar_width,
                    width as i32 - TRANSCRIPT_SURFACE_GUTTER,
                    v.question_transcript_height(),
                    v.transcript_top(),
                    false,
                    None,
                    v.field_rows(),
                    v.scale,
                );
                let top = layout
                    .visible_blocks(layout.offset_from_end(chat.scroll))
                    .find(|(b, _)| *b == layout.blocks.len())
                    .unwrap()
                    .1;
                let painted = prepared_line_layout(
                    desk.mutator.sidebar_width,
                    width as i32 - TRANSCRIPT_SURFACE_GUTTER,
                    top,
                    2,
                    with_accounts,
                );
                let mut controls = vec![(PreparedControl::AddModel, painted.add)];
                for (line, row) in painted.models.iter().enumerate() {
                    controls.extend([
                        (
                            PreparedControl::Step {
                                line,
                                step: StartsStep::Fewer,
                            },
                            row.fewer,
                        ),
                        (
                            PreparedControl::Step {
                                line,
                                step: StartsStep::More,
                            },
                            row.more,
                        ),
                    ]);
                    if line == 0 && with_accounts {
                        controls.push((PreparedControl::Account { line }, row.account.unwrap()));
                    }
                }
                let btn_col =
                    prepared_starts_button_color().presented(seeddesk_ui::appearance::Ink::Fill);
                for (ctrl, area) in controls {
                    let screen = desk.mutator.question_screen_area(area);
                    let pt = (screen.x + 2, screen.y + screen.height / 2);
                    assert_eq!(frame.pixel(pt.0 as u32, pt.1 as u32).0, btn_col);
                    assert_eq!(
                        desk.mutator
                            .click_target((f64::from(pt.0), f64::from(pt.1))),
                        Some(ClickTarget::PreparedFleet(ctrl))
                    );
                    assert_eq!(
                        desk.mutator.prepared_fleet_control(ctrl).unwrap().drawn,
                        area
                    );
                }
                for (line, row) in painted.models.iter().enumerate() {
                    let before = desk.mutator.chats[idx].chat.fleet.line_chats(line).unwrap();
                    desk.click_area(desk.mutator.question_screen_area(row.more));
                    assert_eq!(
                        desk.mutator.chats[idx].chat.fleet.line_chats(line),
                        Some(before + 1)
                    );
                    desk.click_area(desk.mutator.question_screen_area(row.fewer));
                    assert_eq!(
                        desk.mutator.chats[idx].chat.fleet.line_chats(line),
                        Some(before)
                    );
                }
                if with_accounts {
                    desk.click_area(
                        desk.mutator
                            .question_screen_area(painted.models[0].account.unwrap()),
                    );
                    assert!(desk.mutator.active_account_menu().is_some());
                    desk.press_key(Keysym::Escape, None);
                }
                desk.click_area(desk.mutator.question_screen_area(painted.add));
                assert!(desk.mutator.picker.is_some());
                desk.press_key(Keysym::Escape, None);
                desk.settle_filesystem();
            }
        }
    }
}

#[test]
fn headless_prepared_opening_spending_and_live_submission_lifecycle() {
    seeddesk_test_seal::seal_test!();

    {
        let mut desk = HeadlessMutator::open();
        let uuid = "00000000000000000000000000000013";
        let idx = desk.store_chat(uuid);
        let store = desk.mutator.chat_store.clone();
        desk.mutator.chats[idx].chat.prepared =
            vec!["start the menu bar".into(), "and the clock".into()];
        desk.mutator.chats[idx].chat.fleet = PreparedFleet {
            own: 4,
            also: Vec::new(),
        };
        desk.mutator.store_prepared_messages(idx);
        desk.mutator.store_prepared_fleet(idx);
        desk.settle_filesystem();
        desk.mutator.spend_prepared_messages();
        assert!(desk.mutator.workers.filesystem.is_idle());
        assert_eq!(
            (
                store.read_chat_prepared(uuid),
                store.read_chat_fleet(uuid).own
            ),
            (
                vec!["start the menu bar".to_owned(), "and the clock".to_owned()],
                4
            )
        );
        desk.mutator.chats[idx]
            .chat
            .push_user_message("start the menu bar");
        desk.mutator.spend_prepared_messages();
        desk.settle_filesystem();
        assert!(
            store.read_chat_prepared(uuid).is_empty() && store.read_chat_fleet(uuid).is_default()
        );
        desk.mutator.spend_prepared_messages();
        assert!(desk.mutator.workers.filesystem.is_idle());

        let idx2 = desk.store_chat("00000000000000000000000000000014");
        desk.mutator.chats[idx2].chat.prepared = vec!["start the menu bar".into()];
        desk.mutator.chats[idx2].chat.input = typed("and then the clock");
        desk.mutator.chats[idx2]
            .chat
            .push_user_message("start the menu bar");
        desk.mutator.spend_prepared_messages();
        desk.settle_filesystem();
        assert_eq!(
            (
                desk.mutator.chats[idx2].chat.input.text(),
                desk.mutator.chats[idx2].enter_step()
            ),
            ("and then the clock", EnterStep::Send)
        );
    }

    {
        const OPENING: &str = "Make the clock in the menu bar show seconds";
        const NEXT: &str = "and let the colon blink";
        let mut desk = HeadlessMutator::open();
        let elsewhere =
            desk.store_started_chat("00000000000000000000000000000015", "An older chat");
        let id = "00000000000000000000000000000016";
        let idx = desk.store_chat(id);
        desk.attach_host(idx);
        desk.mutator.chats[idx].shared.owner_active = true;
        answer_queue_snapshot(&mut desk, idx, 1, "ready", &[]);
        desk.mutator.chats[idx].chat.prepared = vec![OPENING.into()];
        desk.mutator.transition_active_chat(Some(idx));
        let stands = |d: &HeadlessMutator| {
            let c = &d.mutator.chats[idx].chat;
            (c.title(), c.first_user_message().map(|(_, t)| t.to_owned()))
        };
        let opening = || (OPENING.to_owned(), Some(OPENING.to_owned()));
        let waiting = |d: &HeadlessMutator| {
            d.mutator.chats[idx]
                .chat
                .queued
                .iter()
                .map(|m| m.text.clone())
                .collect::<Vec<_>>()
        };

        desk.mutator.submit_input();
        assert!(desk.mutator.chats[idx]
            .shared
            .pending_submission
            .as_ref()
            .is_some_and(|p| p.opening.is_some()));
        desk.mutator.chats[idx].chat.input = typed(NEXT);
        desk.mutator.submit_input();
        desk.settle_filesystem();
        assert_eq!(
            (
                desk.mutator.chats[idx].chat.prepared.as_slice(),
                desk.mutator.chats[idx].chat.input.text(),
                stands(&desk)
            ),
            ([OPENING.to_owned()].as_slice(), NEXT, opening())
        );

        desk.mutator.transition_active_chat(Some(elsewhere));
        let opening_item = accept_submission(&mut desk, 2, OPENING);
        assert!(desk.mutator.chats[idx].chat.prepared.is_empty() && stands(&desk) == opening());
        answer_queue_snapshot(
            &mut desk,
            idx,
            2,
            "connecting",
            &[queued(&opening_item, OPENING)],
        );
        assert_eq!(stands(&desk), opening());

        desk.mutator.transition_active_chat(Some(idx));
        assert_eq!(desk.mutator.chats[idx].enter_step(), EnterStep::Send);
        desk.mutator.submit_input();
        desk.settle_filesystem();
        assert!(
            desk.mutator.chats[idx].chat.prepared.is_empty()
                && desk.mutator.chats[idx].chat.input.text().is_empty()
        );
        desk.mutator.transition_active_chat(Some(elsewhere));
        let next_item = accept_submission(&mut desk, 3, NEXT);
        assert_eq!(
            (stands(&desk), waiting(&desk)),
            (opening(), vec![OPENING.to_owned(), NEXT.to_owned()])
        );

        desk.mutator
            .chat_store
            .open_recorder(id)
            .unwrap()
            .record(&TranscriptRecord::User {
                item: Some(opening_item),
                text: OPENING.into(),
                at_unix_ms: Some(now_unix_ms()),
            })
            .unwrap();
        answer_queue_snapshot(&mut desk, idx, 4, "streaming", &[queued(&next_item, NEXT)]);
        assert!(
            desk.mutator.chats[idx].chat.has_spoken()
                && stands(&desk) == opening()
                && waiting(&desk) == [NEXT]
        );
    }

    {
        const OPENING: &str = "Make the clock in the menu bar show seconds";
        let mut desk = HeadlessMutator::open_with_guardian_and_providers();
        let idx = desk.store_chat("00000000000000000000000000000018");
        desk.mutator.select_chat(idx);
        desk.focus();
        desk.type_text(OPENING);
        desk.press_key(Keysym::Return, None);
        desk.settle_filesystem();
        assert_eq!(desk.mutator.chats[idx].chat.prepared, [OPENING]);
        let stands = |d: &mut HeadlessMutator| {
            d.draw();
            let c = &d.mutator.chats[idx].chat;
            let l = test_layout_transcript(&d.mutator.font, c, 980, 720);
            let labels = l
                .blocks
                .iter()
                .map(|b| message_speaker_label(c, &b.message, b.standing))
                .collect::<Vec<_>>();
            (
                labels,
                l.prepared_hint,
                d.mutator
                    .prepared_fleet_control(PreparedControl::AddModel)
                    .is_some(),
            )
        };
        assert_eq!(stands(&mut desk), (vec!["You".into()], Some(1), true));
        desk.keep_frame("prepared");

        desk.press_key(Keysym::Return, None);
        let sent = (vec!["You · queued".into()], None, false);
        assert_eq!(stands(&mut desk), sent);
        desk.mutator.draft_checkpoint = desk.mutator.current_draft_checkpoint().unwrap();
        desk.mutator.dispatch_durable_submissions();
        assert!(desk.guardian_request().is_some() && desk.mutator.chats[idx].shared.host.is_none());
        assert_eq!(stands(&mut desk), sent);
        desk.keep_frame("starting");
        let fleet = desk.mutator.chats[idx].chat.fleet.clone();
        desk.mutator.step_prepared_fleet(0, StartsStep::More);
        assert_eq!(desk.mutator.chats[idx].chat.fleet, fleet);

        desk.attach_host(idx);
        desk.mutator.chats[idx].shared.owner_active = true;
        desk.mutator.draft_checkpoint = desk.mutator.current_draft_checkpoint().unwrap();
        desk.mutator.dispatch_durable_submissions();
        let submit = std::iter::from_fn(|| desk.host_request())
            .find(|r| matches!(r.command, ChatHostWireCommand::Submit { .. }))
            .unwrap();
        let mut refused = crate::frontend::headless::accepted_host_command(&submit, "refused");
        refused.ok = false;
        refused.error = Some("the chat cannot take messages".into());
        refused.payload = Some(ChatHostWirePayload::Command {
            outcome: "refused".into(),
            accepted: false,
        });
        answer_host_and_poll(&mut desk, submit, refused);
        desk.settle_filesystem();
        assert_eq!(desk.mutator.chats[idx].chat.prepared, [OPENING]);
        assert_eq!(stands(&mut desk), (vec!["You".into()], Some(1), true));
    }
}

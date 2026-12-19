use super::*;
use crate::frontend::headless::{HeadlessMutator, RestoreAppearance};
use crate::frontend::state::VideoThumbnailResult;
use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};

#[test]
fn interface_font_switch_remeasures_wrapping_runs_and_table_columns() {
    let _restore = RestoreAppearance::capture();
    let mut appearance = Snapshot::default();
    appearance::adopt(appearance.clone());
    let font = test_font();
    let sources = [
        "Wide words WWW narrow iii measure wrapping. ".repeat(30),
        "**Wide WWW** then [a narrow link](https://example.com) and *italic text*.".to_owned(),
        "| Wide WWW | Narrow iii |\n| --- | --- |\n| **Wide words** | [a link](https://example.com) |".to_owned(),
    ];
    let make_chat = || {
        let mut chat = answered(&sources[0]);
        for source in &sources[1..] {
            chat.messages
                .push(test_message(Speaker::Agent, source.clone()));
        }
        chat
    };
    let chat = make_chat();
    let original = transcript_of(&chat, &font);
    assert_eq!(chat.markdown_cache.borrow().layout_misses, sources.len());
    let mut previous = original.clone();
    for (switch, face) in [
        InterfaceFont::Serif,
        InterfaceFont::Sans,
        InterfaceFont::Serif,
        InterfaceFont::Original,
    ]
    .into_iter()
    .enumerate()
    {
        appearance.preferences.interface_font = face;
        appearance::adopt(appearance.clone());
        // Keep same Font and chat with warm caches so a missing face in either cache key is not
        // masked.
        let switched = transcript_of(&chat, &font);
        let fresh = transcript_of(&make_chat(), &font);
        assert!(!Arc::ptr_eq(&previous, &switched));
        assert_eq!(
            chat.markdown_cache.borrow().layout_misses,
            sources.len() * (switch + 2)
        );
        for ((old, actual), expected) in previous
            .blocks
            .iter()
            .zip(&switched.blocks)
            .zip(&fresh.blocks)
        {
            assert!(!Arc::ptr_eq(&old.lines, &actual.lines));
            assert_eq!(actual.lines, expected.lines, "face {face:?}");
            assert_eq!(actual.bubble_width, expected.bubble_width);
            assert_eq!(actual.bubble_height, expected.bubble_height);
        }
        if face == InterfaceFont::Serif {
            assert_ne!(switched.blocks[0].lines, original.blocks[0].lines);
            assert_ne!(switched.blocks[1].lines, original.blocks[1].lines);
            assert_ne!(switched.blocks[2].lines, original.blocks[2].lines);
        }
        assert!(Arc::ptr_eq(&switched, &transcript_of(&chat, &font)));
        previous = switched;
    }
}

fn window_transcript(window: &HeadlessMutator) -> Arc<TranscriptLayout> {
    let mutator = &window.mutator;
    let entry = &mutator.chats[mutator.active_chat.unwrap()];
    layout_transcript(
        &mutator.font,
        &entry.chat,
        mutator.sidebar_width,
        mutator.transcript_width(),
        mutator.question_transcript_height(),
        mutator.transcript_top(),
        mutator.thinking_step.is_some(),
        chat_background_tasks_block(entry),
        mutator.field_rows(),
        mutator.scale,
    )
}

#[test]
fn opening_a_picture_and_reordering_sidebar_rows_preserve_its_miniature() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chats: Vec<_> = (0..4)
        .map(|n| window.store_chat(&format!("000000000000000000000000000055{n:02}")))
        .collect();
    let index = chats[2];
    let identity = window.mutator.chats[index].identity().to_owned();
    window.mutator.select_chat(index);
    window.focus();
    let attachments = tempfile::tempdir().unwrap();
    let path = attached_picture(attachments.path(), "paste-1.png");
    let chat = &mut window.mutator.chats[index].chat;
    chat.messages.push(test_message(
        Speaker::User,
        format!("Look at {} please", path.display()),
    ));
    chat.picture_cache
        .borrow_mut()
        .prime(&path, read_transcript_picture(&path).unwrap());
    chat.invalidate_layout();
    window.mutator.frames.invalidate();
    window.draw();
    let key = TranscriptInlayKey { block: 0, inlay: 0 };
    let miniature = window.mutator.transcript_inlay_widget(key).unwrap().2;
    let thumbnail = window.mutator.chats[index]
        .chat
        .picture_cache
        .borrow()
        .drawn(&path)
        .unwrap();
    // Model aggregate pressure from another retained editor without filling
    // memory with content: unused Vec capacity is accounted for as well.
    window
        .mutator
        .broadcast
        .pictures
        .reserve_exact(MAX_MUTATOR_UI_PROJECTION_BYTES / mem::size_of::<DraftPicture>() + 1);
    assert!(window.mutator.retained_ui_projection_bytes() > MAX_MUTATOR_UI_PROJECTION_BYTES);
    window.click_area(miniature);
    window.draw();
    assert_eq!(window_transcript(&window).blocks[0].inlays.len(), 1);
    window.settle_filesystem();
    window.draw();
    let viewer = window.mutator.active_picture_viewer().unwrap();
    assert_eq!(viewer.picture, path);
    assert_eq!((viewer.image.width, viewer.image.height), (80, 40));
    assert_eq!(viewer.image.pixel(79, 39), Color(237, 234, 90));
    window.press_key(Keysym::Escape, None);
    window.type_text("still editing");
    window.draw();
    assert_eq!(window_transcript(&window).blocks[0].inlays.len(), 1);
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "still editing"
    );
    let layout = window_transcript(&window);
    let dragged_identities = [
        window.mutator.chats[chats[0]].identity().to_owned(),
        identity.clone(),
    ];
    for dragged_identity in dragged_identities {
        let dragged = window.chat_index_of(&dragged_identity);
        let from = window.chat_row_center(dragged);
        window.press_and_hold(from);
        for step in 1..=3 {
            let to = (
                from.0,
                from.1 + f64::from(step * (chat_row_height() + CHAT_ROW_GAP)),
            );
            window.carry(from, to);
            window.draw();
            let active = window.mutator.active_chat.unwrap();
            assert_eq!(window.mutator.chats[active].identity(), identity);
            assert!(Arc::ptr_eq(&layout, &window_transcript(&window)));
            assert!(Arc::ptr_eq(
                &thumbnail,
                &window.mutator.chats[active]
                    .chat
                    .picture_cache
                    .borrow()
                    .drawn(&path)
                    .unwrap(),
            ));
        }
        window.let_go((
            from.0,
            from.1 + f64::from(3 * (chat_row_height() + CHAT_ROW_GAP)),
        ));
        window.settle_filesystem();
        window.draw();
        assert_eq!(window_transcript(&window).blocks[0].inlays.len(), 1);
    }
}

#[test]
fn adopted_picture_and_video_thumbnails_rebuild_the_drawn_transcript() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let identity = "00000000000000000000000000000054";
    let chat = window.store_chat(identity);
    window.mutator.transition_active_chat(Some(chat));
    let attachments = tempfile::tempdir().unwrap();
    let picture = attached_picture(attachments.path(), "agent-picture-1.png");
    let video = picture.parent().unwrap().join("file-1-demo.webm");
    // Keep delivery on this test's thread: only polling may adopt the result,
    // and no decoder or scheduling delay can decide what the first draw sees.
    let (requests, results) = window.take_thumbnail_lane();
    for path in [&picture, &video] {
        window.mutator.chats[chat].chat = answered(&format!("Look at {} please", path.display()));
        window.mutator.frames.invalidate();
        window.draw();
        let waiting = window_transcript(&window);
        assert!(waiting.blocks[0].inlays.is_empty());
        let revision = window.mutator.chats[chat].chat.layout_revision.get();
        let size = (window.mutator.width, window.mutator.height);
        window.mutator.poll_video_thumbnails();
        let request = requests
            .try_recv()
            .expect("the drawn attachment needs decoding");
        assert_eq!(request.path, *path);
        assert_eq!(request.chat_identity, identity);
        results
            .send(crate::frontend::state::VideoThumbnailResult {
                request: request.clone(),
                thumbnail: Some(DrawnPicture {
                    width: 120,
                    height: 60,
                    image: crate::Thumbnail::new(2, 1, vec![180, 30, 20, 20, 30, 180]),
                }),
            })
            .unwrap();
        window.mutator.poll_video_thumbnails();
        window.draw();
        let drawn = window_transcript(&window);
        assert_eq!((window.mutator.width, window.mutator.height), size);
        assert_ne!(
            window.mutator.chats[chat].chat.layout_revision.get(),
            revision
        );
        assert!(!Arc::ptr_eq(&waiting, &drawn));
        assert_eq!(drawn.blocks[0].inlays.len(), 1);
        let inlay = &drawn.blocks[0].inlays[0];
        assert_eq!((inlay.width, inlay.height), (120, 60));
        assert!(if path == &picture {
            matches!(inlay.kind, MessageInlayKind::Picture(_))
        } else {
            matches!(inlay.kind, MessageInlayKind::Video(_))
        });

        // A late duplicate is not adopted and must not discard either cache.
        let revision = window.mutator.chats[chat].chat.layout_revision.get();
        results
            .send(crate::frontend::state::VideoThumbnailResult {
                request,
                thumbnail: None,
            })
            .unwrap();
        window.mutator.poll_video_thumbnails();
        assert_eq!(
            window.mutator.chats[chat].chat.layout_revision.get(),
            revision
        );
        assert!(Arc::ptr_eq(&drawn, &window_transcript(&window)));
    }
}

#[test]
fn a_disconnected_thumbnail_worker_rebuilds_the_pending_transcript_once() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chat = window.store_chat("00000000000000000000000000000055");
    window.mutator.transition_active_chat(Some(chat));
    let attachments = tempfile::tempdir().unwrap();
    let picture = attached_picture(attachments.path(), "agent-picture-1.png");
    window.mutator.chats[chat].chat = answered(&picture.display().to_string());
    let (requests, _results) = window.take_thumbnail_lane();
    drop(requests);
    window.draw();
    let waiting = window_transcript(&window);
    let revision = window.mutator.chats[chat].chat.layout_revision.get();
    window.mutator.poll_video_thumbnails();
    window.draw();
    let refused = window_transcript(&window);
    assert!(!Arc::ptr_eq(&waiting, &refused));
    assert_ne!(
        window.mutator.chats[chat].chat.layout_revision.get(),
        revision
    );
    assert!(refused.blocks[0].inlays.is_empty());
    assert!(window.mutator.chats[chat]
        .chat
        .picture_cache
        .borrow()
        .pending_video()
        .is_none());
    let revision = window.mutator.chats[chat].chat.layout_revision.get();
    window.mutator.poll_video_thumbnails();
    assert_eq!(
        window.mutator.chats[chat].chat.layout_revision.get(),
        revision
    );
    assert!(Arc::ptr_eq(&refused, &window_transcript(&window)));
}

#[test]
fn partly_clipped_transcript_links_only_answer_inside_the_band() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let source = window.store_chat("00000000000000000000000000000051");
    let target = window.store_chat("00000000000000000000000000000052");
    window.mutator.transition_active_chat(Some(source));
    window.mutator.chats[source].chat =
        answered(&"[Open chat](chat:00000000000000000000000000000052)\n\n".repeat(80));

    for top_edge in [true, false] {
        let initial = window_transcript(&window);
        let mut clipped = None;
        for offset in 0..initial.maximum_scroll() {
            let scroll = initial.held_at(offset);
            window.mutator.chats[source].chat.scroll = scroll;
            let layout = window_transcript(&window);
            let placed = placed_transcript_lines(
                &layout,
                window.mutator.sidebar_width,
                window.mutator.width as i32,
                layout.offset_from_end(scroll),
            );
            let edge = if top_edge {
                layout.band_top
            } else {
                layout.band_bottom
            };
            let Some(line) = placed.iter().find(|line| {
                line.top < edge
                    && line.top + line.line.height > edge
                    && line.line.runs.iter().any(|run| run.link.is_some())
            }) else {
                continue;
            };
            let run = line
                .line
                .runs
                .iter()
                .find(|run| run.link.is_some())
                .unwrap();
            let x = f64::from(line.left + run.x)
                + f64::from(text_width(
                    &window.mutator.font,
                    &line.line.text[run.range.clone()],
                    line.line.size,
                )) / 2.0;
            clipped = Some((x, edge));
            break;
        }
        let (x, edge) = clipped.expect("the fixture exposes a partly clipped link row");
        let inside = (x, f64::from(edge) + if top_edge { 0.0 } else { -0.25 });
        let outside = (x, f64::from(edge) + if top_edge { -0.25 } else { 0.0 });
        assert!(window.mutator.transcript_hit(inside).link.is_some());
        assert!(matches!(
            window.mutator.click_target(inside),
            Some(ClickTarget::TranscriptLink(_))
        ));
        // Hover and press share this target map; release rechecks the same
        // transcript hit before following the destination.
        for y in [outside.1, f64::NAN, f64::NEG_INFINITY, f64::INFINITY] {
            assert!(window.mutator.transcript_hit((x, y)).link.is_none());
        }
        assert!(!matches!(
            window.mutator.click_target(outside),
            Some(ClickTarget::TranscriptLink(_))
        ));
        window.click(outside);
        assert_eq!(window.mutator.active_chat, Some(source));
        window.click(inside);
        assert_eq!(window.mutator.active_chat, Some(target));
        window.mutator.transition_active_chat(Some(source));
    }
}

fn template_name(window: &HeadlessMutator) -> &Editor {
    match window.mutator.template_dialog.as_ref().unwrap() {
        TemplateDialog::Naming { name, .. } => name,
        _ => panic!("the template name field is not open"),
    }
}

#[test]
fn template_name_clicks_use_the_painted_text_size() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance::capture();
    let mut window = HeadlessMutator::open();
    let chat = window.store_started_chat("00000000000000000000000000000053", "Reusable topic");
    window.mutator.transition_active_chat(Some(chat));
    for size in TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        appearance::adopt(snapshot);
        window.mutator.begin_template_naming();
        let field = crate::template_name_layout(
            window.mutator.sidebar_width,
            window.mutator.width,
            window.mutator.height,
        )
        .field;
        for text in ["Wié narrow text".to_owned(), "Wéi wide name ".repeat(30)] {
            let probe = Editor::with_text(text.clone());
            let pixels = crate::template_name_text_size();
            let line = window.mutator.font.editor_layout(&probe, pixels);
            let pan = crate::ui::paint::text_layout::editor_pan(
                &window.mutator.font,
                &probe,
                pixels,
                (field.width - 26) as f32,
            )
            .round();
            for byte in text
                .char_indices()
                .map(|(byte, _)| byte)
                .chain([text.len()])
            {
                let x = line
                    .caret_x(seeddesk_ui::text_layout::Caret {
                        byte,
                        ..Default::default()
                    })
                    .unwrap();
                if x - pan < 0.0 || x - pan > (field.width - 26) as f32 {
                    continue;
                }
                // Each click begins with the caret at the end, so a long
                // name presents the same measured tail before every press.
                if let Some(TemplateDialog::Naming { name, .. }) =
                    window.mutator.template_dialog.as_mut()
                {
                    *name = Editor::with_text(text.clone());
                }
                let x = f64::from(field.x + 13) + f64::from(x.round() - pan);
                window.click((x, f64::from(field.y + field.height / 2)));
                assert_eq!(
                    template_name(&window).caret(),
                    byte,
                    "size {}%, byte {byte}",
                    size.percent()
                );
            }
        }
        window.mutator.close_template_dialog();
    }
}

#[test]
fn long_template_names_paint_only_the_visible_text_at_each_size() {
    let _restore = RestoreAppearance::capture();
    let font = test_font();
    for size in TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        appearance::adopt(snapshot);
        let (sidebar, width, height) = (300, 900, 640);
        let field = crate::template_name_layout(sidebar, width, height).field;
        let mut name = Editor::default();
        name.insert_str(&"Wéi wide name ".repeat(30));
        let end = name.caret();
        name.place_caret(end - "name ".len(), false);
        name.place_caret(end, true);
        let pixels = crate::template_name_text_size();
        let line = font.editor_layout(&name, pixels);
        let pan = crate::ui::paint::text_layout::editor_pan(
            &font,
            &name,
            pixels,
            (field.width - 26) as f32,
        )
        .round();
        assert!(pan > 0.0, "the long name must scroll");
        let paint = |name: &Editor, caret| {
            let mut pixels = vec![0; (width * height * 4) as usize];
            crate::render_template_dialog(
                &mut Canvas::over(&mut pixels, width as i32, height as i32, 1.0),
                sidebar,
                width,
                height,
                &font,
                TemplateDialogView::Naming { name, error: None },
                caret,
            );
            pixels
        };
        let actual = paint(&name, true);
        // Retain whole-line fractional glyph positions. A separately shaped
        // visible substring is not a reference for contextual layout.
        let mut expected = paint(&Editor::with_text("\u{200b}".into()), false);
        let area = Area {
            x: field.x + 13,
            y: field.y + 11,
            width: field.width - 26,
            height: 20,
        };
        let left = area.x - pan as i32;
        let marks = crate::ui::skins::looks::field_marks();
        Canvas::over(&mut expected, width as i32, height as i32, 1.0).clipped(area, |canvas| {
            for span in line.selection_rectangles(name.selection().unwrap()) {
                crate::ui::skins::on(canvas).field_selection(
                    Area {
                        x: left + span.x.round() as i32,
                        width: span.width.ceil() as i32,
                        ..area
                    },
                    &marks,
                );
            }
            crate::ui::paint::draw_layout(
                canvas,
                &font,
                left,
                field.y + 27,
                &line,
                0..line.source_len,
                pixels,
                themed(|palette| palette.dialogs.template_name),
                Default::default(),
                area.y,
                area.y + area.height,
            );
            crate::ui::skins::on(canvas).field_caret(
                Area {
                    x: left + line.caret_x(name.caret_position()).unwrap().round() as i32,
                    width: crate::caret_width(),
                    ..area
                },
                &marks,
            );
        });
        crate::frontend::headless::frames::keep(
            &format!("template-name-{}", size.percent()),
            &actual,
            width,
            height,
        );
        assert!(
            actual == expected,
            "visible text, selection and caret disagree at {}%",
            size.percent()
        );
    }
}

fn drain_thumbnails(
    window: &mut HeadlessMutator,
    requests: &mpsc::Receiver<VideoThumbnailRequest>,
    results: &mpsc::SyncSender<VideoThumbnailResult>,
) -> Vec<PathBuf> {
    let mut decoded = Vec::new();
    for _ in 0..100 {
        window.draw();
        let _ = window_transcript(window);
        window.mutator.poll_video_thumbnails();
        let Ok(request) = requests.try_recv() else {
            return decoded;
        };
        decoded.push(request.path.clone());
        let width = PICTURE_MAX_WIDTH;
        let height = PICTURE_ROWS * input_line_height() - PICTURE_INSET * 2;
        results
            .send(VideoThumbnailResult {
                request,
                thumbnail: Some(DrawnPicture {
                    width,
                    height,
                    image: crate::Thumbnail::new(
                        (width * PICTURE_SAMPLE) as u32,
                        (height * PICTURE_SAMPLE) as u32,
                        vec![80; (width * height * PICTURE_SAMPLE * PICTURE_SAMPLE * 3) as usize],
                    ),
                }),
            })
            .unwrap();
        window.mutator.poll_video_thumbnails();
    }
    panic!("an unchanged viewport did not drain its bounded demand");
}

#[test]
fn oversized_picture_demand_drains_and_scroll_reconsiders_deferred_paths() {
    seeddesk_test_seal::seal_test!();
    for together in [false, true] {
        let mut window = HeadlessMutator::open();
        let index = window.store_chat("00000000000000000000000000005401");
        window.mutator.select_chat(index);
        let attachments = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..50)
            .map(|i| attached_picture(attachments.path(), &format!("agent-picture-{i}.png")))
            .collect();
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        for path in &paths {
            if together && !chat.messages.is_empty() {
                chat.messages[0]
                    .text
                    .push_str(&format!(" {}", path.display()));
            } else {
                chat.messages
                    .push(test_message(Speaker::Agent, path.display().to_string()));
            }
        }
        window.mutator.chats[index].chat = chat;
        let (requests, results) = window.take_thumbnail_lane();
        window.mutator.frames.invalidate();
        let decoded = drain_thumbnails(&mut window, &requests, &results);
        assert!(!decoded.is_empty() && decoded.len() < 50);
        assert_eq!(
            decoded
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            decoded.len()
        );
        assert!(
            window.mutator.chats[index]
                .chat
                .picture_cache
                .borrow()
                .allocation_bytes()
                <= MAX_TRANSCRIPT_PICTURE_CACHE_BYTES
        );
        let revision = window.mutator.chats[index].chat.layout_revision.get();
        for _ in 0..10 {
            window.draw();
            window.mutator.poll_video_thumbnails();
            assert!(requests.try_recv().is_err());
        }
        assert_eq!(
            window.mutator.chats[index].chat.layout_revision.get(),
            revision
        );
        assert!(!window.mutator.frames.is_dirty());
        if !together {
            let deferred = paths.iter().find(|path| !decoded.contains(path)).unwrap();
            let message = paths.iter().position(|path| path == deferred).unwrap();
            window.mutator.chats[index].chat.scroll = TranscriptScroll::Held { message, pixels: 0 };
            window.mutator.frames.invalidate();
            let newly_decoded = drain_thumbnails(&mut window, &requests, &results);
            assert!(newly_decoded.contains(deferred));
        }
    }
}

#[test]
fn an_under_budget_conversation_decodes_every_attachment_and_rejects_a_stale_generation() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let first = window.store_chat("00000000000000000000000000005402");
    let other = window.store_chat("00000000000000000000000000005403");
    window.mutator.select_chat(first);
    let attachments = tempfile::tempdir().unwrap();
    let paths: Vec<_> = (0..3)
        .map(|i| attached_picture(attachments.path(), &format!("agent-picture-{i}.png")))
        .collect();
    window.mutator.chats[first].chat = answered(
        &paths
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(" "),
    );
    let (requests, results) = window.take_thumbnail_lane();
    window.mutator.frames.invalidate();
    window.draw();
    window.mutator.poll_video_thumbnails();
    let stale = requests.try_recv().unwrap();
    window.mutator.select_chat(other);
    window.mutator.select_chat(first);
    window.draw();
    let _ = window_transcript(&window);
    let generation = window.mutator.chats[first]
        .chat
        .picture_cache
        .borrow()
        .generation;
    assert_ne!(stale.generation, generation);
    let revision = window.mutator.chats[first].chat.layout_revision.get();
    results
        .send(VideoThumbnailResult {
            request: stale,
            thumbnail: None,
        })
        .unwrap();
    window.mutator.poll_video_thumbnails();
    assert_eq!(
        window.mutator.chats[first].chat.layout_revision.get(),
        revision
    );
    // The stale read released the worker; its replacement may already be
    // queued. Complete that one before draining the rest.
    if let Ok(request) = requests.try_recv() {
        results
            .send(VideoThumbnailResult {
                request,
                thumbnail: None,
            })
            .unwrap();
        window.mutator.poll_video_thumbnails();
    }
    let decoded = drain_thumbnails(&mut window, &requests, &results);
    assert_eq!(decoded.len() + 1, paths.len());
    assert_eq!(
        window.mutator.chats[first]
            .chat
            .picture_cache
            .borrow()
            .decodes,
        paths.len()
    );
}

#[test]
fn a_narrow_resize_preserves_the_sidebar_choice_and_compact_message_source() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance::capture();
    for size in TextSize::CHECKED {
        let mut appearance = Snapshot::default();
        appearance.preferences.text_size = size;
        appearance::adopt(appearance);
        let mut window = HeadlessMutator::open();
        let index = window.store_chat("00000000000000000000000000000057");
        window.mutator.transition_active_chat(Some(index));
        let source = format!("Trusted shared diagnostic\n\n{}", "YWJj".repeat(500));
        window.mutator.chats[index].chat.messages.push(ChatMessage {
            item_id: Some(diagnostic_continuation_item(
                "8e2d6f81-92a3-4b4c-8d5e-6f708192a3b4",
            )),
            ..test_message(Speaker::Instruction, source.clone())
        });
        window.resize(1400, 900);
        window.mutator.set_sidebar_width(560);
        window.draw();
        let wide = window_transcript(&window);
        window.resize(640, 480);
        window.draw();
        assert_eq!(window.mutator.preferred_sidebar_width, 560);
        assert_eq!(window.mutator.sidebar_width, 280);
        assert!(window.mutator.last_render_error.is_none());
        let narrow = window_transcript(&window);
        assert!(!Arc::ptr_eq(&wide, &narrow));
        assert!(narrow.blocks[0].shortened);
        assert_eq!(narrow.blocks[0].message.text, source);
        let button = open_message_button_area(280, 640, &narrow.blocks[0], 0);
        assert!(button.x >= 280 && button.x + button.width <= 640);
        window.resize(1400, 900);
        assert_eq!(window.mutator.sidebar_width, 560);
        window.resize(640, 480);
        window.mutator.set_sidebar_width(220);
        window.resize(1400, 900);
        assert_eq!(window.mutator.sidebar_width, 220);
        assert_eq!(window.mutator.preferred_sidebar_width, 220);
        // The held drag really changes its displayed edge at configure.
        window.resize(1400, 900);
        window.mutator.set_sidebar_width(560);
        window.press_and_hold((562.0, 200.0));
        assert!(matches!(
            window.mutator.pointer_drag,
            Some(DragTarget::SidebarDivider(SidebarDividerDrag { grab: 2.0 }))
        ));
        window.resize(640, 480);
        assert_eq!(window.mutator.sidebar_width, 280);
        assert!(matches!(
            window.mutator.pointer_drag,
            Some(DragTarget::SidebarDivider(SidebarDividerDrag {
                grab: 282.0
            }))
        ));
        window.carry((562.0, 200.0), (500.0, 200.0));
        assert_eq!(window.mutator.sidebar_width, 218);
        window.let_go((500.0, 200.0));
    }
}

#[test]
fn resizing_a_mixed_picture_draft_keeps_pointer_and_keyboard_geometry_together() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance::with_text_size(TextSize::CHECKED.into_iter().last().unwrap());
    let mut window = HeadlessMutator::open();
    window.focus();
    let index = window.store_chat("00000000000000000000000000000629");
    window.mutator.transition_active_chat(Some(index));
    let chat = &mut window.mutator.chats[index].chat;
    chat.agent = ChatAgent::Mixed;
    chat.input = Editor::with_text("\u{86} words".to_owned());
    chat.pictures = vec![picture('\u{86}', "/untouched-attachment", 66, 66)];
    window.resize(640, 480);
    let rows = window.mutator.field_rows();
    let after_mark = {
        let geometry = window.mutator.chats[index]
            .chat
            .message_field_layout_with_height(
                &window.mutator.font,
                window.mutator.sidebar_width,
                640,
                480,
            );
        geometry.column("\u{86}".len())
    };
    window.click((
        f64::from(window.mutator.sidebar_width + crate::INPUT_TEXT_LEFT) + after_mark - 0.5,
        f64::from(message_field_text_top(480, rows) + 10),
    ));
    assert_eq!(
        window.mutator.chats[index].chat.input.caret(),
        "\u{86}".len()
    );
    window.press_key(Keysym::Left, None);
    assert_eq!(window.mutator.chats[index].chat.input.caret(), 0);
    window.press_key(Keysym::Right, None);
    let caret = window.mutator.chats[index].chat.input.caret();
    window.press_key(Keysym::BackSpace, None);
    window.hold_modifiers(Modifiers {
        ctrl: true,
        ..Modifiers::default()
    });
    window.press_key(Keysym::z, Some("z"));
    window.hold_modifiers(Modifiers::default());
    assert_eq!(window.mutator.chats[index].chat.input.caret(), caret);
    assert_eq!(
        (
            window.mutator.chats[index].chat.pictures[0].width,
            window.mutator.chats[index].chat.pictures[0].height
        ),
        (66, 66)
    );
    window.keep_frame("mixed-picture-draft-short-large-text");
    window.resize(640, 1000);
    let chat = &window.mutator.chats[index].chat;
    let geometry = chat.message_field_layout_with_height(
        &window.mutator.font,
        window.mutator.sidebar_width,
        640,
        1000,
    );
    assert_eq!(
        draft_picture_display_size(&chat.pictures[0], geometry.picture_rows),
        (66, 66)
    );
}

#[test]
fn a_compact_diagnostic_keeps_its_source_while_offscreen_during_a_narrow_resize() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance::capture();
    for size in TextSize::CHECKED {
        let mut appearance = Snapshot::default();
        appearance.preferences.text_size = size;
        appearance::adopt(appearance);
        let mut window = HeadlessMutator::open();
        let index = window.store_chat("00000000000000000000000000000405");
        window.mutator.select_chat(index);
        let source = format!("Trusted shared diagnostic\n\n{}", "YWJj".repeat(500));
        window.mutator.chats[index].chat.messages.push(ChatMessage {
            item_id: Some(diagnostic_continuation_item(
                "8e2d6f81-92a3-4b4c-8d5e-6f708192a3b5",
            )),
            ..test_message(Speaker::Instruction, source.clone())
        });
        for line in 0..40 {
            window.mutator.chats[index].chat.messages.push(test_message(
                Speaker::Agent,
                format!("Later message {line}\nSecond line"),
            ));
        }
        window.resize(1400, 900);
        window.mutator.set_sidebar_width(560);
        window.draw();
        let wide = window_transcript(&window);
        assert!(!wide
            .visible_blocks(wide.offset_from_end(window.mutator.chats[index].chat.scroll))
            .any(|(block, _)| block == 0));
        window.resize(640, 480);
        window.draw();
        assert!(window.mutator.last_render_error.is_none());
        let narrow = window_transcript(&window);
        assert_eq!(narrow.blocks[0].message.text, source);
        assert!(!narrow
            .visible_blocks(narrow.offset_from_end(window.mutator.chats[index].chat.scroll))
            .any(|(block, _)| block == 0));
    }
}

#[test]
fn opening_a_compact_diagnostic_at_the_minimum_size_delivers_every_source_byte() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance::capture();
    for size in [TextSize::default(), TextSize::LARGEST] {
        let mut appearance = Snapshot::default();
        appearance.preferences.text_size = size;
        appearance::adopt(appearance);
        let mut window = HeadlessMutator::open();
        let index = window.store_started_chat(
            "00000000000000000000000000000406",
            "Inspect this diagnostic",
        );
        window.mutator.select_chat(index);
        window.focus();
        let reviews = window.observe_message_reviews();
        let source = format!("Trusted shared diagnostic\n\n{}", "YWJj".repeat(500));
        window.mutator.chats[index].chat.messages.push(ChatMessage {
            item_id: Some(diagnostic_continuation_item(
                "8e2d6f81-92a3-4b4c-8d5e-6f708192a3b6",
            )),
            ..test_message(Speaker::Instruction, source.clone())
        });
        window.resize(640, 480);
        window.mutator.scroll_question_upper(i32::MAX);
        window.draw();
        window.advance(Duration::from_millis(500));
        window.mutator.advance_question_presentation();
        let (_, _, area) = window.mutator.widget_target_geometry(
            ClickTarget::OpenMessage(1),
            (0.0, 0.0),
            640,
            480,
        );
        let transcript = window_transcript(&window);
        assert!(window.mutator.open_message_control(1).is_some(),
            "compact source target: blocks={}, shortened={:?}, transcript={}..{}, scroll={:?}, upper={:?}",
            transcript.blocks.len(), transcript.blocks.first().map(|block| block.shortened),
            transcript.band_top, transcript.band_bottom, window.mutator.chats[index].chat.scroll,
            window.mutator.question_viewport());
        assert!(area.width > 1 && area.height > 1);
        assert_eq!(
            window.mutator.resolve_click_target(middle(area)),
            Some(ClickTarget::OpenMessage(1))
        );
        window.click_area(area);
        let request = reviews
            .try_recv()
            .expect("the real press delivers a message-review request");
        assert_eq!(request.content.as_bytes(), source.as_bytes());
        assert!(reviews.try_recv().is_err());
    }
}

#[test]
fn a_wheel_fixture_refuses_an_excessive_event_count_with_its_per_notch_cost() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let refusal = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        window.wheel((300.0, 200.0), 1025)
    }))
    .expect_err("excessive wheel input must be refused before emitting a frame");
    let message = refusal
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| refusal.downcast_ref::<&str>().copied())
        .unwrap();
    assert!(message.contains("one pointer frame per notch"));
}

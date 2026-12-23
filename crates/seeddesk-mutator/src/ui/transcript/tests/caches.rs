use super::super::*;
use crate::tests_prelude::*;

#[test]
fn warm_transcript_lookups_and_pixel_scrolls_do_not_read_markdown_sources() {
    let font = test_font();
    let mut chat = answered(&"test batch passed with retained output\n".repeat(256));
    chat.scroll = TranscriptScroll::Held {
        message: 0,
        pixels: 100,
    };
    let first = transcript_of(&chat, &font);
    let builds = chat.transcript_layout_cache.borrow().builds();
    // Hold an exclusive borrow so any unexpected markdown_cache access during warm layout panics.
    let sources = chat.markdown_cache.borrow_mut();
    for pixels in 100..120 {
        chat.scroll = TranscriptScroll::Held { message: 0, pixels };
        let layout = transcript_of(&chat, &font);
        assert!(Arc::ptr_eq(&first, &layout));
        assert!(layout.picture_sources.admitted.is_empty());
    }
    assert_eq!(chat.transcript_layout_cache.borrow().builds(), builds);
    drop(sources);
}

#[test]
fn retained_picture_sources_follow_edits_without_restarting_completed_demand() {
    let font = test_font();
    let temporary = tempfile::tempdir().unwrap();
    let picture = attached_picture(temporary.path(), "paste-1.png");
    let replacement = attached_picture(temporary.path(), "paste-2.png");
    let mut chat = answered(&format!("Look at {} please", picture.display()));
    let first = transcript_of(&chat, &font);
    assert_eq!(first.picture_sources.admitted.len(), 1);
    assert_eq!(first.picture_sources.admitted[0].path, picture);
    let generation = chat.picture_cache.borrow().generation;
    assert_eq!(
        chat.picture_cache.borrow().pending_video(),
        Some(picture.as_path())
    );
    assert!(chat.picture_cache.borrow_mut().complete_video(
        generation,
        &picture,
        crate::read_transcript_picture(&picture),
    ));
    // Worker completion discards markdown so the thumbnail replaces its path.
    chat.markdown_cache.borrow_mut().release();
    chat.invalidate_layout();
    let completed = transcript_of(&chat, &font);
    assert!(!Arc::ptr_eq(&first, &completed));
    assert_eq!(
        first.picture_sources.fingerprint,
        completed.picture_sources.fingerprint
    );
    assert_eq!(chat.picture_cache.borrow().generation, generation);
    assert_eq!(chat.picture_cache.borrow().pending_video(), None);
    assert_eq!(completed.blocks[0].inlays.len(), 1);

    chat.messages[0].text = format!("Look at {} instead", replacement.display());
    chat.invalidate_layout();
    let edited = transcript_of(&chat, &font);
    assert_ne!(
        first.picture_sources.fingerprint,
        edited.picture_sources.fingerprint
    );
    assert_eq!(edited.picture_sources.admitted[0].path, replacement);
    assert_ne!(chat.picture_cache.borrow().generation, generation);
    assert_eq!(
        chat.picture_cache.borrow().pending_video(),
        Some(replacement.as_path())
    );
    // An inactive conversation releases demand along with its projections;
    // returning to it must schedule the retained attachment again.
    chat.release_inactive_projection();
    let reopened = transcript_of(&chat, &font);
    assert!(!Arc::ptr_eq(&edited, &reopened));
    assert_eq!(
        chat.picture_cache.borrow().pending_video(),
        Some(replacement.as_path())
    );
}

#[test]
fn the_markdown_cache_gives_its_bounded_room_to_the_recent_viewport() {
    let mut cache = TranscriptMarkdownCache::default();
    let projected_bytes = MAX_MARKDOWN_LAYOUT_CACHE_BYTES / 4;
    let projection = || {
        (
            vec![markdown::Line {
                shaped: None,
                text: "x".repeat(projected_bytes),
                runs: Vec::new(),
                size: message_text_size(),
                height: 900,
                baseline: message_text_size() as i32,
                width: 0,
                decoration: None,
                code: None,
                diagram: None,
                fence: None,
                continuation: false,
                table: false,
            }],
            Vec::new(),
            false,
        )
    };
    for index in 0..3 {
        let source = format!("message-{index}");
        drop(cache.layout(
            MessageStanding::Recorded,
            index,
            &source,
            MessageLayoutAdmission::Rich,
            false,
            projection,
        ));
    }
    // Bringing the first entry back on screen makes it newer than the two
    // projected after it; exact reuse must not call the replacement closure.
    drop(cache.layout(
        MessageStanding::Recorded,
        0,
        "message-0",
        MessageLayoutAdmission::Rich,
        false,
        || unreachable!("an unchanged rich projection is reused"),
    ));
    drop(cache.layout(
        MessageStanding::Recorded,
        3,
        "message-3",
        MessageLayoutAdmission::Rich,
        false,
        projection,
    ));

    assert!(cache.allocation_bytes() <= MAX_MARKDOWN_LAYOUT_CACHE_BYTES);
    assert!(cache
        .retained_layout(MessageStanding::Recorded, 0, "message-0", false)
        .is_some());
    assert!(cache
        .retained_layout(MessageStanding::Recorded, 1, "message-1", false)
        .is_none());
    assert!(cache
        .retained_layout(MessageStanding::Recorded, 3, "message-3", false)
        .is_some());
    let deferred = MarkdownMessageLayout::from_lines(
        markdown::layout_admitted(
            "",
            markdown::Room::of(400),
            &markdown::Metrics {
                size: message_text_size(),
                advance: &|_, _| 10.0,
                code_advance: &|_, _| 10.0,
                line_box: &message_line_box,
                fences: Default::default(),
                captions: Default::default(),
            },
            false,
        ),
        Vec::new(),
        true,
    );
    let geometry = cache
        .measured_layout(MessageStanding::Recorded, 1, "message-1", false, &deferred)
        .unwrap();
    assert_eq!(
        geometry.content_height, 900,
        "evicting parsed lines preserves the message's height for scrolling"
    );
    assert!(!geometry.shortened);
    cache.establish_source_revision(1);
    assert!(
        cache
            .measured_layout(
                MessageStanding::Recorded,
                1,
                "edited message-1",
                false,
                &deferred
            )
            .is_none(),
        "changed text must not inherit the old height"
    );
}

/// A pointed widget stands in the draft as the name it is: one row of the
/// field tall, and only as wide as that name — never the three rows and
/// full width a pasted screenshot is drawn in.
#[test]
fn a_pointed_widget_badge_is_drawn_to_the_size_of_its_name() {
    let font = test_font();
    let (short_width, short_height) = widget_badge_size(&font, &pointed_widget("Ok"));
    let (width, height) = widget_badge_size(&font, &pointed_widget("Codex usage"));
    assert_eq!(
        (short_height, height),
        (widget_badge_height(), widget_badge_height())
    );
    assert!(
        short_width < width && width < PICTURE_MAX_WIDTH,
        "a badge is as wide as its own name: {short_width} then {width}"
    );
    // The whole name is drawn inside the badge that was sized for it, so
    // a badge never ends in an ellipsis it made room for.
    assert_eq!(
        fit_text_prefix(
            &font,
            "Codex usage",
            width - WIDGET_BADGE_LABEL_LEFT - WIDGET_BADGE_PADDING,
            widget_badge_text_size(),
        ),
        "Codex usage"
    );
    let long = "a widget with a very long name indeed";
    assert_eq!(
        widget_badge_size(&font, &pointed_widget(long)).0,
        PICTURE_MAX_WIDTH
    );
    assert!(fit_text_prefix(
        &font,
        long,
        PICTURE_MAX_WIDTH - WIDGET_BADGE_LABEL_LEFT - WIDGET_BADGE_PADDING,
        widget_badge_text_size(),
    )
    .ends_with('…'));
    let mark = next_picture_mark(&[]).unwrap();
    let mut badge = picture(mark, "", width, height);
    badge.widget = Some(pointed_widget("Codex usage"));
    assert_eq!(picture_line_rows(&badge), 1);
    assert_eq!(picture_top(0, 1, badge.height), PICTURE_INSET);
}

#[test]
fn a_pointed_widget_with_hidden_characters_draws_the_same_badge_in_field_and_bubble() {
    let font = test_font();
    let selection = pointed_widget("a\u{200b}b");
    let expansion = format_widget_selection(&selection);
    let found = message_inlay_sources(&expansion);
    let label = match found.as_slice() {
        [(_, MessageInlaySource::Widget { label })] => label.clone(),
        other => panic!("expected one widget inlay, got {other:?}"),
    };
    let field_size = widget_badge_size(&font, &selection);
    let bubble_size = widget_badge_box(&font, &label);
    assert_eq!(field_size, bubble_size);
    assert!(
        field_size.0 > widget_badge_box(&font, "ab").0,
        "hidden character replacement must widen the badge beyond \"ab\": {field_size:?}"
    );

    let (width, height) = field_size;
    let canvas_width = width + 16;
    let canvas_height = height + 16;
    let mark = next_picture_mark(&[]).unwrap();
    let mut badge = picture(mark, "", width, height);
    badge.widget = Some(selection.clone());

    let mut field_pixels = vec![0_u8; (canvas_width * canvas_height * 4) as usize];
    draw_picture(
        &mut Canvas::over(&mut field_pixels, canvas_width, canvas_height, 1.0),
        &font,
        8,
        8,
        &badge,
        (width, height),
    );

    let mut bubble_pixels = vec![0_u8; (canvas_width * canvas_height * 4) as usize];
    draw_widget_badge(
        &mut Canvas::over(&mut bubble_pixels, canvas_width, canvas_height, 1.0),
        &font,
        8,
        8,
        width,
        height,
        &label,
        i32::MIN,
        i32::MAX,
    );

    let mut raw_pixels = vec![0_u8; (canvas_width * canvas_height * 4) as usize];
    draw_widget_badge(
        &mut Canvas::over(&mut raw_pixels, canvas_width, canvas_height, 1.0),
        &font,
        8,
        8,
        width,
        height,
        &selection.inspection.nodes[selection.selected].label,
        i32::MIN,
        i32::MAX,
    );

    assert_eq!(field_pixels, bubble_pixels);
    assert_ne!(field_pixels, raw_pixels);
}

/// Inline rich items in a sentence are drawn and measured identically to the message field while
/// keeping surrounding words on the same line.
#[test]
fn a_bubble_draws_the_items_where_the_field_drew_them() {
    let font = test_font();
    let temporary = tempfile::tempdir().unwrap();
    let picture = attached_picture(temporary.path(), "paste-1.png");
    let expansion = format_widget_selection(&pointed_widget("Codex usage"));
    let message = format!(
        "Make {} greener and look at {expansion} please",
        picture.display()
    );
    let mut pictures = TranscriptPictureCache::default();
    pictures.demand(1, [picture.clone()]);
    assert!(pictures.drawn(&picture).is_none());
    assert_eq!(pictures.pending_video(), Some(picture.as_path()));
    assert_eq!(pictures.decodes, 0, "demand schedules the disk read");
    assert!(pictures.complete_video(
        pictures.generation,
        &picture,
        crate::read_transcript_picture(&picture)
    ));
    let (lines, inlays, shortened) = lay_out_message(
        &message,
        markdown::Room::of(4000),
        message_text_size(),
        &font,
        true,
        false,
        &mut pictures,
    );
    assert!(!shortened);
    assert_eq!(inlays.len(), 2, "both items are drawn");
    assert_eq!(
        lines.len(),
        1,
        "one written row stays one row: {:?}",
        lines.iter().map(|line| &line.text).collect::<Vec<_>>()
    );
    assert_eq!(
        lines[0].text,
        format!(
            "Make {} greener and look at {} please",
            inlays[0].mark, inlays[1].mark
        )
    );
    assert!(inlays[0].mark != inlays[1].mark);
    for inlay in &inlays {
        assert_eq!(inlay.line, 0);
        assert_eq!(
            message.get(inlay.expansion.clone()).map(str::to_owned),
            Some(match &inlay.kind {
                MessageInlayKind::Picture(_) | MessageInlayKind::Video(_) => {
                    picture.display().to_string()
                }
                MessageInlayKind::Widget { .. } => expansion.clone(),
            }),
            "an item stands for exactly the bytes the message carried"
        );
    }
    assert!(
        inlays[0].x < inlays[1].x,
        "each item stands where it was written: {} then {}",
        inlays[0].x,
        inlays[1].x
    );
    // The item is measured into the line exactly as the message field
    // measures one into a draft: its own box, and the clear columns every
    // drawn item keeps beside it.
    assert_eq!(
        message_advance(&font, &inlays, inlays[0].mark, message_text_size()),
        (inlays[0].width + MESSAGE_INLAY_GAP * 2) as f32
    );
    assert_eq!(
        lines[0].height,
        inlays[0].height.max(inlays[1].height) + MESSAGE_INLAY_INSET * 2,
        "the line is the tallest item plus the rows it keeps clear"
    );
    let MessageInlayKind::Picture(drawn) = &inlays[0].kind else {
        panic!("the first item is the attached picture: {:?}", inlays[0]);
    };
    assert_eq!(
        (drawn.width, drawn.height),
        (inlays[0].width, inlays[0].height)
    );
    assert_eq!(
        picture_thumbnail(png_kind(), &fs::read(&picture).unwrap())
            .map(|drawn| (drawn.width, drawn.height))
            .unwrap(),
        (inlays[0].width, inlays[0].height)
    );
    assert_eq!(
        (inlays[1].width, inlays[1].height),
        widget_badge_size(&font, &pointed_widget("Codex usage"))
    );
    assert_eq!(
        inlays[1].kind,
        MessageInlayKind::Widget {
            label: "Codex usage".to_owned()
        }
    );
    // One decode serves every frame the picture is drawn in, and a file
    // this window cannot read is remembered as one rather than opened
    // again for every one of them.
    assert_eq!(pictures.decodes, 1);
    assert!(pictures.drawn(&picture).is_some());
    assert_eq!(pictures.decodes, 1);
    let missing = picture.with_file_name("gone.png");
    assert!(pictures.drawn(&missing).is_none());
    pictures.demand(2, [picture.clone(), missing.clone()]);
    assert!(pictures.complete_video(pictures.generation, &missing, None));
    assert!(pictures.drawn(&missing).is_none());
    assert_eq!(pictures.decodes, 2);
}

#[test]
fn a_video_frame_arrives_without_replacing_the_path_in_the_message() {
    let font = test_font();
    let path = PathBuf::from(
        "/repo/.git/seeddesk/mutator-attachments/\
         0123456789abcdef0123456789abcdef/file-1-demo.webm",
    );
    let message = format!("Look at {} please", path.display());
    let mut pictures = TranscriptPictureCache::default();
    pictures.demand(1, [path.clone()]);
    let (waiting_lines, waiting_inlays, waiting_shortened) = lay_out_message(
        &message,
        markdown::Room::of(4000),
        message_text_size(),
        &font,
        true,
        false,
        &mut pictures,
    );
    assert!(!waiting_shortened);
    assert!(waiting_inlays.is_empty());
    assert_eq!(waiting_lines[0].text, message);
    assert_eq!(pictures.pending_video(), Some(path.as_path()));

    let thumbnail = DrawnPicture {
        width: 120,
        height: 60,
        image: Thumbnail::new(2, 1, vec![180, 30, 20, 20, 30, 180]),
    };
    assert!(pictures.complete_video(pictures.generation, &path, Some(thumbnail)));
    let (drawn_lines, inlays, drawn_shortened) = lay_out_message(
        &message,
        markdown::Room::of(4000),
        message_text_size(),
        &font,
        true,
        false,
        &mut pictures,
    );
    assert!(!drawn_shortened);
    assert_eq!(inlays.len(), 1);
    assert!(matches!(inlays[0].kind, MessageInlayKind::Video(_)));
    assert_eq!(
        &message[inlays[0].expansion.clone()],
        path.to_str().unwrap()
    );
    assert_eq!(
        drawn_lines[0].text,
        format!("Look at {} please", inlays[0].mark)
    );
    assert_eq!(pictures.pending_video(), None);
}

#[test]
fn a_video_miniature_draws_its_play_mark_over_the_frame() {
    let frame = Thumbnail::new(1, 1, vec![0, 0, 0]);
    let pixels = painted_red_channel(80, 40, |canvas| {
        draw_video_thumbnail(canvas, 0, 0, 80, 40, &frame, i32::MIN, i32::MAX)
    });
    assert!(
        pixels[20][35] > 0 && pixels[20][35] < 100,
        "the dark play-button disc distinguishes the frame from a still picture"
    );
    assert!(
        pixels[20][40] > 200,
        "the light play triangle remains visible over a dark video frame"
    );
}

#[test]
fn a_bubble_opens_no_line_the_writer_did_not_write() {
    let font = test_font();
    let temporary = tempfile::tempdir().unwrap();
    let picture = attached_picture(temporary.path(), "paste-1.png");
    let expansion = format_widget_selection(&pointed_widget("Codex usage"));
    let written = |message: &str| {
        lay_out_message(
            message,
            markdown::Room::of(4000),
            message_text_size(),
            &font,
            true,
            false,
            &mut TranscriptPictureCache::default(),
        )
        .0
        .len()
    };
    for (rows, message) in [
        (1, format!("look at {} please", picture.display())),
        (1, format!("{} is wrong", expansion)),
        (1, format!("{}{}", picture.display(), expansion)),
        (3, format!("look:\n{}\n{expansion}", picture.display())),
        (3, format!("look:\n\n{}", picture.display())),
    ] {
        assert_eq!(written(&message), rows, "{message:?}");
    }
}

#[test]
fn a_picture_that_cannot_be_drawn_stays_the_path_it_was_sent_as() {
    let font = test_font();
    let temporary = tempfile::tempdir().unwrap();
    let missing = temporary
        .path()
        .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
        .join("0123456789abcdef0123456789abcdef")
        .join("paste-1.png");
    let message = format!("Make this greener: {}", missing.display());
    let (lines, inlays, shortened) = lay_out_message(
        &message,
        markdown::Room::of(4000),
        message_text_size(),
        &font,
        true,
        false,
        &mut TranscriptPictureCache::default(),
    );
    assert!(!shortened);
    assert!(inlays.is_empty());
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text, message);
    assert!(!lines[0].runs.is_empty(), "the path is written, not drawn");
}

#[test]
fn international_active_oversized_transcript_reuses_and_retires_exact_source_publications() {
    seeddesk_test_seal::seal_test!();
    let font = test_font();
    let mut chat = answered(&format!("a{} العربية", "\u{301}".repeat(500_000)));
    for _ in 0..20 {
        chat.messages.push(ChatMessage {
            text: "later message".into(),
            speaker: Speaker::Agent,
            item_id: None,
            model: None,
            at_unix_ms: None,
        });
    }
    chat.scroll = TranscriptScroll::Held {
        message: 0,
        pixels: 0,
    };
    fn finish(chat: &Chat, font: &Font, before: usize) -> Arc<TranscriptLayout> {
        let phase = seeddesk_core::clock::measurement();
        let passes = chat.messages[0].text.len().div_ceil(4096) + 2;
        for _ in 0..passes {
            let copied = chat.markdown_cache.borrow().active.copied;
            let _ = transcript_of(chat, font);
            assert!(chat.markdown_cache.borrow().active.copied - copied <= 4096);
            if chat.markdown_cache.borrow().active.submissions > before {
                break;
            }
            assert!(chat.continue_transcript_loading());
        }
        assert!(chat.markdown_cache.borrow().active.submissions > before);
        println!(
            "active source-copy/build passes: {:?}",
            seeddesk_core::clock::measured_since(phase)
        );
        let phase = seeddesk_core::clock::measurement();
        chat.markdown_cache.borrow().active.wait_for_work().unwrap();
        println!(
            "active worker projection/index: {:?}",
            seeddesk_core::clock::measured_since(phase)
        );
        chat.invalidate_geometry();
        let layout = transcript_of(chat, font);
        assert!(!layout.loading);
        layout
    }
    let settled = finish(&chat, &font, 0);
    let source_revision = chat.source_revision.get();
    let source = settled.blocks[0].message.clone();
    let line = settled.blocks[0]
        .lines
        .iter()
        .find_map(|line| line.shaped.clone())
        .unwrap();
    let weak = Arc::downgrade(&line);
    assert!(line.glyphs.len() > 4096);
    assert_eq!(
        settled.blocks[0].lines[0].runs.len(),
        1,
        "one contiguous style lowers the ink subset once"
    );
    assert!(chat.markdown_cache.borrow().active.bytes() > MAX_MARKDOWN_LAYOUT_CACHE_BYTES);
    // Exercise real visible-index publication, then a refused viewport query.
    // Failure keeps only the prior subset of the same immutable full line.
    let area = Area {
        x: 0,
        y: -30,
        width: 300,
        height: 100,
    };
    {
        let mut cache = chat.markdown_cache.borrow_mut();
        cache
            .active
            .paint(&settled.blocks[0].lines[0], area, 1.0)
            .unwrap();
        cache.active.wait_for_view().unwrap();
        let view = cache
            .active
            .paint(&settled.blocks[0].lines[0], area, 1.0)
            .unwrap();
        assert!(!view.glyphs.is_empty());
        let caret = line.hit_test(5.0);
        let changed = Area { x: 1, ..area };
        cache.active.next_view_error = Some("injected visibility allocation failure".into());
        let fallback = cache
            .active
            .paint(&settled.blocks[0].lines[0], changed, 1.0)
            .unwrap();
        assert!(Arc::ptr_eq(&view, &fallback));
        assert!(!cache.active.pending());
        assert!(cache.active.error.take().is_some());
        let attempts = cache.active.view_attempts;
        cache
            .active
            .paint(&settled.blocks[0].lines[0], changed, 1.0)
            .unwrap();
        assert_eq!(attempts, cache.active.view_attempts);
        assert!(cache.active.error.take().is_none());
        assert_eq!(caret, line.hit_test(5.0));
        let retry = Area { x: 2, ..area };
        cache
            .active
            .paint(&settled.blocks[0].lines[0], retry, 1.0)
            .unwrap();
        assert!(cache.active.pending());
        cache.active.wait_for_view().unwrap();
        cache
            .active
            .paint(&settled.blocks[0].lines[0], retry, 1.0)
            .unwrap();
        assert!(!cache.active.pending());
    }
    let work = (
        chat.markdown_cache.borrow().active.submissions,
        chat.markdown_cache.borrow().active.copied,
    );
    let warm = transcript_of(&chat, &font);
    assert!(Arc::ptr_eq(&settled, &warm));
    chat.invalidate_geometry();
    let completed = transcript_of(&chat, &font);
    assert!(Arc::ptr_eq(&source, &completed.blocks[0].message));
    assert!(Arc::ptr_eq(
        &line,
        completed.blocks[0].lines[0].shaped.as_ref().unwrap()
    ));
    chat.scroll = TranscriptScroll::Held {
        message: chat.reader_base(),
        pixels: 1,
    };
    let scrolled = transcript_of(&chat, &font);
    assert!(Arc::ptr_eq(&source, &scrolled.blocks[0].message));
    assert_eq!(
        work,
        (
            chat.markdown_cache.borrow().active.submissions,
            chat.markdown_cache.borrow().active.copied
        )
    );
    assert_eq!(source_revision, chat.source_revision.get());
    drop((settled, warm, completed, scrolled, line, source));
    let pointer = chat.messages[0].text.as_ptr();
    chat.messages[0].text.replace_range(0..1, "b");
    assert_eq!(pointer, chat.messages[0].text.as_ptr());
    assert_ne!(source_revision, chat.source_revision.get());
    let replacement = finish(&chat, &font, work.0);
    assert!(replacement.blocks[0].message.text.starts_with('b'));
    assert!(
        weak.upgrade().is_none(),
        "same-allocation, same-length replacement retires old geometry"
    );
    let weak = Arc::downgrade(replacement.blocks[0].lines[0].shaped.as_ref().unwrap());
    drop(replacement);
    chat.scroll = TranscriptScroll::Newest;
    let offscreen = transcript_of(&chat, &font);
    assert!(
        weak.upgrade().is_none(),
        "offscreen rows retain geometry hints, not active glyphs"
    );
    assert_eq!(chat.markdown_cache.borrow().active.submissions, work.0 + 1);
    assert!(offscreen.blocks[0].bubble_height > 0);
    assert!(offscreen.blocks[0].lines.iter().all(|line| line
        .shaped
        .as_ref()
        .is_none_or(|line| line.glyphs.is_empty())));
    drop(offscreen);
    chat.scroll = TranscriptScroll::Held {
        message: 0,
        pixels: 0,
    };
    let resumed = finish(&chat, &font, work.0 + 1);
    let weak = Arc::downgrade(resumed.blocks[0].lines[0].shaped.as_ref().unwrap());
    drop(resumed);
    chat.release_inactive_projection();
    assert!(
        weak.upgrade().is_none(),
        "inactive transcript retires active payload and indices"
    );
}

#[test]
fn international_rich_admitted_marks_prepare_and_reuse_visible_ink_without_reparsing() {
    seeddesk_test_seal::seal_test!();
    let font = test_font();
    let source = format!("# a{}", "\u{301}".repeat(20_000));
    assert!(markdown::LayoutBudget::transcript().try_admit(&source));
    let mut chat = answered(&source);
    let first = transcript_of(&chat, &font);
    let full = first.blocks[0].lines[0].shaped.as_ref().unwrap().clone();
    assert!(full.glyphs.len() > 4096);
    assert_eq!(
        chat.markdown_cache.borrow().retained_admission(
            MessageStanding::Recorded,
            0,
            &source,
            false
        ),
        Some(MessageLayoutAdmission::Rich)
    );
    assert!(chat.markdown_cache.borrow().retained_bytes < MAX_MARKDOWN_LAYOUT_CACHE_BYTES);
    chat.markdown_cache.borrow().active.wait_for_work().unwrap();
    chat.invalidate_geometry();
    let ready = transcript_of(&chat, &font);
    assert!(Arc::ptr_eq(
        &full,
        ready.blocks[0].lines[0].shaped.as_ref().unwrap()
    ));
    assert_eq!(ready.blocks[0].message.text, source);
    assert!(ready.blocks[0].lines[0].size > message_text_size());
    let work = (
        chat.markdown_cache.borrow().active.submissions,
        chat.markdown_cache.borrow().layout_misses,
    );
    let area = Area {
        x: 0,
        y: -30,
        width: 300,
        height: 100,
    };
    let subset = {
        let mut cache = chat.markdown_cache.borrow_mut();
        cache
            .active
            .paint(&ready.blocks[0].lines[0], area, 1.0)
            .unwrap();
        cache.active.wait_for_view().unwrap();
        cache
            .active
            .paint(&ready.blocks[0].lines[0], area, 1.0)
            .unwrap()
    };
    assert!(!subset.glyphs.is_empty());
    assert!(subset.glyphs.len() < 4096);
    assert!(
        subset.carets.is_empty(),
        "paint subsets do not substitute for full caret geometry"
    );
    let caret = full.hit_test(5.0);
    for _ in 0..3 {
        let warm = transcript_of(&chat, &font);
        assert!(Arc::ptr_eq(&ready, &warm));
        let view = chat
            .markdown_cache
            .borrow_mut()
            .active
            .paint(&warm.blocks[0].lines[0], area, 1.0)
            .unwrap();
        assert!(Arc::ptr_eq(&subset, &view));
    }
    {
        let mut cache = chat.markdown_cache.borrow_mut();
        cache.active.disconnect_worker();
        let changed = Area { x: 1, ..area };
        let fallback = cache
            .active
            .paint(&ready.blocks[0].lines[0], changed, 1.0)
            .unwrap();
        assert!(Arc::ptr_eq(&subset, &fallback));
        assert!(
            !cache.active.pending(),
            "a closed worker cannot leave the view perpetually pending"
        );
        assert!(cache.active.error.take().is_some());
        let attempts = cache.active.view_attempts;
        cache
            .active
            .paint(&ready.blocks[0].lines[0], changed, 1.0)
            .unwrap();
        assert_eq!(attempts, cache.active.view_attempts);
        assert!(cache.active.error.take().is_none());
    }
    assert_eq!(caret, full.hit_test(5.0));
    assert_eq!(
        work,
        (
            chat.markdown_cache.borrow().active.submissions,
            chat.markdown_cache.borrow().layout_misses
        )
    );
    // The already closed owner must also settle a fresh initial submission,
    // rather than return its request forever as though the queue were full.
    chat.messages[0].text.push('!');
    chat.invalidate_layout();
    let _pending = transcript_of(&chat, &font);
    assert!(chat.markdown_cache.borrow().active.pending());
    chat.invalidate_geometry();
    let _failed = transcript_of(&chat, &font);
    let submissions = {
        let mut cache = chat.markdown_cache.borrow_mut();
        assert!(!cache.active.pending());
        assert!(cache
            .active
            .error
            .take()
            .unwrap()
            .contains("text layout worker stopped"));
        cache.active.submissions
    };
    for _ in 0..3 {
        chat.invalidate_geometry();
        let _settled = transcript_of(&chat, &font);
        let mut cache = chat.markdown_cache.borrow_mut();
        assert!(!cache.active.pending());
        assert!(cache.active.error.take().is_none());
        assert_eq!(submissions, cache.active.submissions);
    }
}

#[test]
fn international_rtl_inline_picture_keeps_shared_positions_and_styled_byte_ranges() {
    seeddesk_test_seal::seal_test!();
    let font = test_font();
    let temporary = tempfile::tempdir().unwrap();
    let picture = attached_picture(temporary.path(), "paste-1.png");
    let source = format!("العربية {} **אב e\u{301}**", picture.display());
    let mut pictures = TranscriptPictureCache::default();
    pictures.demand(1, [picture.clone()]);
    assert!(pictures.complete_video(
        pictures.generation,
        &picture,
        crate::read_transcript_picture(&picture)
    ));
    let (lines, inlays, _) = lay_out_message(
        &source,
        markdown::Room::of(4000),
        message_text_size(),
        &font,
        true,
        false,
        &mut pictures,
    );
    assert_eq!(lines.len(), 1);
    assert_eq!(inlays.len(), 1);
    assert_eq!(
        &source[inlays[0].expansion.clone()],
        picture.to_str().unwrap()
    );
    let line = &lines[0];
    let full = line.shaped.as_ref().unwrap();
    assert!(line.runs.iter().any(|run| run.emphasis.bold));
    let mut actual = vec![0_u8; 1200 * 256 * 4];
    let mut expected = actual.clone();
    let mut canvas = Canvas::over(&mut actual, 1200, 256, 1.0);
    for run in &line.runs {
        for_each_run_piece(&font, line, run, &inlays, |x, range| {
            draw_message_run(
                &mut canvas,
                &font,
                x,
                0,
                line,
                &markdown::Run {
                    range,
                    ..run.clone()
                },
                window_background_color(),
                0.0,
                0,
                256,
                None,
            );
        });
    }
    let mut reference = Canvas::over(&mut expected, 1200, 256, 1.0);
    for run in &line.runs {
        crate::ui::paint::draw_layout(
            &mut reference,
            &font,
            0,
            line.baseline,
            full,
            run.range.clone(),
            line.size,
            message_text_color(),
            run.emphasis,
            0,
            256,
        );
    }
    assert!(actual.iter().any(|byte| *byte != 0));
    assert!(
        actual == expected,
        "inline object advance is applied once; first differing byte {:?}",
        actual.iter().zip(&expected).position(|(a, b)| a != b)
    );
}

/// Restoring deferred ink must restore only glyphs without altering geometry: picture rows keep
/// their measured height (avoiding overlap or top-edge overflow) and wrapped continuation rows stay
/// one text line high.
#[test]
fn restoring_deferred_ink_keeps_the_rows_pictures_were_measured_into() {
    let font = test_font();
    let temporary = tempfile::tempdir().unwrap();
    let picture = attached_picture(temporary.path(), "paste-1.png");
    let sentence = "The garden planner shows every bed on one page. Its watering \
                    plan is easy to read, but some of the plant names overlap \
                    here:";
    let mut pictures = TranscriptPictureCache::default();
    pictures.demand(1, [picture.clone()]);
    assert!(pictures.complete_video(
        pictures.generation,
        &picture,
        crate::read_transcript_picture(&picture)
    ));
    let mut picture_rows = std::collections::BTreeSet::new();
    for message in [
        format!("{sentence} {}", picture.display()),
        format!("{} {sentence}", picture.display()),
    ] {
        for room in (240..1400).step_by(37) {
            let (lines, inlays, shortened) = lay_out_message(
                &message,
                markdown::Room::of(room),
                message_text_size(),
                &font,
                true,
                false,
                &mut pictures,
            );
            assert_eq!(inlays.len(), 1, "the picture is drawn");
            let inlay = inlays[0].clone();
            let measured = MarkdownMessageLayout::from_lines(lines, inlays, shortened);
            let deferred = measured.clone().without_ink();
            assert!(deferred.ink_deferred);
            let restored = cache::active::restore_ink(deferred, &font, room);
            assert!(!restored.ink_deferred);
            assert_eq!(restored.line_offsets, measured.line_offsets);
            assert_eq!(restored.content_height, measured.content_height);
            for (index, (restored, measured)) in
                restored.lines.iter().zip(measured.lines.iter()).enumerate()
            {
                assert_eq!(
                    (&restored.text, restored.height, restored.baseline),
                    (&measured.text, measured.height, measured.baseline),
                    "row {index} at {room} keeps its measured geometry"
                );
                assert_eq!(
                    restored.shaped.as_ref().map(|layout| layout.glyphs.len()),
                    measured.shaped.as_ref().map(|layout| layout.glyphs.len()),
                    "row {index} at {room} gets its glyphs back"
                );
                let tall = index == inlay.line;
                assert_eq!(
                    restored.height >= inlay.height + MESSAGE_INLAY_INSET * 2,
                    tall,
                    "only the picture's row at {room} is as tall as the picture"
                );
            }
            picture_rows.insert(inlay.line.min(1));
        }
    }
    assert_eq!(
        picture_rows.into_iter().collect::<Vec<_>>(),
        vec![0, 1],
        "the widths cover a picture on the first row and on a later one"
    );
}

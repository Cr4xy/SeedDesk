use super::super::{
    activity::*, background_tasks::*, cache::markdown::*, cache::pictures::*, style::*, support::*,
};
use super::{draft::*, inlays::*, model::*};

/// UI placeholder after approving a raw diagnostic: the provider still receives the full Base64
/// payload (viewable via bubble source), avoiding inline transcript bloat.
const SHARED_DIAGNOSTIC_TRANSCRIPT_TEXT: &str =
    "The requested diagnostic snapshot was shared with the agent. Its raw contents are hidden here.";

#[derive(Clone, Copy)]
struct MessagePresentation<'a> {
    text: &'a str,
    compact: bool,
}

/// Distinguish shared-diagnostic Base64 payloads from denials (which lack a blank-line boundary,
/// shortening marker, or bare Base64).
fn recorded_message_presentation(message: &ChatMessage) -> MessagePresentation<'_> {
    let shared_diagnostic = message.speaker == Speaker::Instruction
        && message
            .item_id
            .as_deref()
            .is_some_and(|item| item.starts_with(crate::DIAGNOSTIC_CONTINUATION_ITEM_PREFIX))
        && (message.text.contains("\n\n")
            || message
                .text
                .starts_with("[earlier text retained in durable history]")
            || is_bare_base64(&message.text));
    if shared_diagnostic {
        MessagePresentation {
            text: SHARED_DIAGNOSTIC_TRANSCRIPT_TEXT,
            compact: true,
        }
    } else {
        MessagePresentation {
            text: &message.text,
            compact: false,
        }
    }
}

fn is_bare_base64(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
}

pub(crate) fn history_message_presentation(message: &ChatMessage) -> (&str, bool) {
    let presentation = recorded_message_presentation(message);
    (presentation.text, presentation.compact)
}

fn place_provider_activity_blocks(
    font: &Font,
    chat: &Chat,
    sidebar: i32,
    width: i32,
    blocks: &mut [MessageBlock],
) -> Option<ProviderActivityBlock> {
    let problem = chat.activity_problem.is_some();
    if chat.activity.total == 0 && !problem {
        return None;
    }
    let omitted = chat
        .activity
        .total
        .saturating_sub(chat.activity.retained.len());
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    let mut previous_insertion = 0_usize;
    for (index, activity) in chat.activity.retained.iter().enumerate() {
        let insertion = activity_insertion(chat, activity).max(previous_insertion);
        previous_insertion = insertion;
        match runs.last_mut() {
            Some((at, _first, retained)) if *at == insertion => {
                *retained = retained.saturating_add(1);
            }
            _ => runs.push((insertion, index, 1_usize)),
        }
    }
    if runs.is_empty() {
        runs.push((chat.reader_messages().len().min(blocks.len()), 0, 0));
    }
    let last = runs.len().saturating_sub(1);
    let mut trailing = None;
    for (run, (insertion, first, retained)) in runs.into_iter().enumerate() {
        let key = provider_activity_block_key(chat, insertion);
        let block = make_provider_activity_block(
            font,
            chat,
            sidebar,
            width,
            key,
            first,
            retained,
            if run == 0 { omitted } else { 0 },
            run == last && problem,
        );
        let message = (!blocks.is_empty()).then(|| {
            insertion
                .saturating_sub(1)
                .min(blocks.len().saturating_sub(1))
        });
        let message = message.and_then(|preceding| blocks.get_mut(preceding));
        if let Some(message) = message {
            if let Some(existing) = message.activity_after.as_mut() {
                debug_assert_eq!(existing.key, block.key);
                debug_assert_eq!(existing.expanded, block.expanded);
                existing.retained = existing.retained.saturating_add(block.retained);
                existing.omitted = existing.omitted.saturating_add(block.omitted);
                existing.problem |= block.problem;
                existing.command_lines.extend(block.command_lines);
                existing.rebuild_line_starts();
                existing.rebuild_text_lines(font, chat, sidebar, width);
            } else {
                message.activity_after = Some(block);
            }
        } else {
            trailing = Some(block);
        }
    }
    trailing
}

/// Viewport cache key; caller supplies the composer's row count because it defines the transcript's
/// bottom edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TranscriptViewportKey {
    /// Transcript-only revision, separate from sidebar observation revision.
    revision: u64,
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    thinking: bool,
    background_tasks: Option<BackgroundTasksBlock>,
    rows: i32,
    output_scale_bits: u32,
    font_identity: usize,
    interface_font: seeddesk_ui::appearance::theme::FaceKey,
    monospace_font: seeddesk_ui::appearance::theme::FaceKey,
    /// Typography scale included in the cache key because panes use tighter text size/spacing
    /// without changing layout bounds.
    text_size_bits: u32,
    spacing_percent: i32,
    in_pane: bool,
    /// Only crossing a message boundary changes eager layout admission.
    admission_anchor: TranscriptAdmissionAnchor,
    outside_text: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TranscriptAdmissionAnchor {
    Newest,
    Message(usize),
}

impl TranscriptAdmissionAnchor {
    fn for_chat(chat: &Chat) -> Self {
        match chat.scroll {
            TranscriptScroll::Newest => Self::Newest,
            TranscriptScroll::Held { message, .. } => Self::Message(message),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_transcript(
    font: &Font,
    chat: &Chat,
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    thinking: bool,
    background_tasks: Option<BackgroundTasksBlock>,
    rows: i32,
    output_scale: f32,
) -> Arc<TranscriptLayout> {
    // A Quarantine chat's agent read untrusted content, so its conversation
    // is text to read and nothing more: no link, diagram, picture or video,
    // and every hidden character named.
    let outside = !matches!(chat.quarantine, crate::store::QuarantineState::Absent);
    let key = TranscriptViewportKey {
        revision: chat.layout_revision.get(),
        sidebar,
        width,
        height,
        content_top,
        thinking,
        background_tasks,
        rows,
        output_scale_bits: output_scale.to_bits(),
        font_identity: std::ptr::from_ref(font).addr(),
        interface_font: seeddesk_ui::appearance::face_key(
            seeddesk_ui::appearance::theme::FaceRole::Interface,
        ),
        monospace_font: seeddesk_ui::appearance::face_key(
            seeddesk_ui::appearance::theme::FaceRole::Monospace,
        ),
        text_size_bits: message_text_size().to_bits(),
        spacing_percent: transcript_spacing_percent(),
        in_pane: transcript_in_pane(),
        admission_anchor: TranscriptAdmissionAnchor::for_chat(chat),
        outside_text: outside,
    };
    let started = seeddesk_core::clock::measurement();
    let mut cache = chat.transcript_layout_cache.borrow_mut();
    let builds = cache.builds();
    if chat.transcript_viewport_key.get() == Some(key) && cache.retained().is_some() {
        let layout = cache.snapshot(key, || unreachable!("warm transcript layout"));
        refresh_picture_demand(chat, &layout, key);
        return layout;
    }
    chat.transcript_viewport_key.set(Some(key));
    let mut previous = HashMap::new();
    if let Some(layout) = cache.retained() {
        let mut lane = [0; 3];
        for block in &layout.blocks {
            let kind = match block.standing {
                MessageStanding::Recorded => 0,
                MessageStanding::Queued => 1,
                MessageStanding::Prepared => 2,
            };
            let ordinal = lane[kind] + if kind == 0 { layout.base } else { 0 };
            lane[kind] += 1;
            previous.insert((kind as u8, ordinal), block.message.clone());
        }
    }
    let layout = cache.snapshot(key, || {
        build_transcript(
            font,
            chat,
            sidebar,
            width,
            height,
            content_top,
            thinking,
            background_tasks,
            rows,
            output_scale,
            outside,
            &previous,
        )
    });
    if cache.builds() != builds {
        record_application_phase(
            ApplicationPhase::Layout,
            seeddesk_core::clock::measured_since(started),
        );
    }
    refresh_picture_demand(chat, &layout, key);
    layout
}

/// Scan sources as part of a layout rebuild, never on its warm lookup path.
fn collect_picture_sources(
    blocks: &[MessageBlock],
    cache: &mut TranscriptMarkdownCache,
) -> TranscriptPictureSources {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    // Hash attachment spans directly; layout_revision also bumps on worker replies.
    let mut found = Vec::new();
    let mut indices = [0_usize; 3];
    for (combined, block) in blocks.iter().enumerate() {
        let kind = match block.standing {
            MessageStanding::Recorded => 0,
            MessageStanding::Queued => 1,
            MessageStanding::Prepared => 2,
        };
        let index = indices[kind];
        indices[kind] += 1;
        let presentation = recorded_message_presentation(&block.message);
        let rich = cache.retained_admission(
            block.standing,
            index,
            presentation.text,
            presentation.compact,
        ) == Some(MessageLayoutAdmission::Rich);
        for (span, path) in cache.source_pictures(block.standing, index, presentation.text) {
            (combined, &span, path).hash(&mut hash);
            if rich {
                found.push(TranscriptPictureSource {
                    block: combined,
                    span: span.clone(),
                    path: path.to_path_buf(),
                });
            }
        }
    }
    TranscriptPictureSources {
        fingerprint: hash.finish(),
        admitted: found,
    }
}

/// Exclude thumbnail completions from demand key to prevent a decode/evict cycle.
fn refresh_picture_demand(chat: &Chat, layout: &TranscriptLayout, viewport: TranscriptViewportKey) {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    (
        viewport.sidebar,
        viewport.width,
        viewport.height,
        viewport.content_top,
        viewport.rows,
        viewport.output_scale_bits,
        viewport.font_identity,
        viewport.text_size_bits,
        viewport.spacing_percent,
        viewport.in_pane,
        layout.picture_sources.fingerprint,
    )
        .hash(&mut hash);
    viewport.interface_font.hash(&mut hash);
    viewport.monospace_font.hash(&mut hash);
    match chat.scroll {
        TranscriptScroll::Newest => 0_usize.hash(&mut hash),
        TranscriptScroll::Held { message, pixels } => (1_usize, message, pixels).hash(&mut hash),
    }
    let key = hash.finish();
    let mut pictures = chat.picture_cache.borrow_mut();
    if pictures.has_demand_key(key) {
        return;
    }
    // Account for short transcripts which sit at the bottom of the band.
    let origin = layout.band_bottom - layout.total_height + layout.offset_from_end(chat.scroll);
    let visible: HashMap<_, _> = layout
        .visible_blocks(layout.offset_from_end(chat.scroll))
        .collect();
    let eager = ((layout.band_bottom - layout.band_top)
        / (bubble_text_room() + message_line_height() + spaced(28)).max(1)
        + 2)
    .max(1) as usize;
    let anchor = match chat.scroll {
        TranscriptScroll::Newest => layout.blocks.len().saturating_sub(1),
        TranscriptScroll::Held { message, .. } => message
            .saturating_sub(layout.base)
            .min(layout.blocks.len().saturating_sub(1)),
    };
    let mut ranked = Vec::new();
    for source in &layout.picture_sources.admitted {
        let index = source.block;
        let span = &source.span;
        let path = &source.path;
        let block = &layout.blocks[index];
        let y = visible
            .get(&index)
            .copied()
            .unwrap_or_else(|| origin.saturating_add(layout.height_above(index)));
        let inlay = block.inlays.iter().find(|inlay| inlay.expansion == *span);
        let line = inlay
            .map(|inlay| inlay.line)
            .or_else(|| {
                // A pending picture is still its source path. Wrapped plain
                // rows retain those bytes, so locate it across row boundaries.
                let needle = path.to_str()?;
                let joined: String = block.lines.iter().map(|line| line.text.as_str()).collect();
                let ordinal = block.message.text[..span.start]
                    .match_indices(needle)
                    .count();
                let byte = joined.match_indices(needle).nth(ordinal)?.0;
                let mut end = 0;
                block.lines.iter().position(|line| {
                    end += line.text.len();
                    byte < end
                })
            })
            .unwrap_or(0);
        let top = y + bubble_text_top() + block.line_offsets.get(line).copied().unwrap_or(0);
        let bottom = top
            + block
                .inlays
                .iter()
                .find(|inlay| inlay.expansion == *span)
                .map_or(message_line_height(), |inlay| inlay.height);
        let distance = (layout.band_top - bottom)
            .max(top - layout.band_bottom)
            .max(0);
        let distance = if block.lines.is_empty() {
            index.abs_diff(anchor).saturating_sub(eager) as i32 * message_line_height()
        } else {
            distance
        };
        ranked.push((distance, index, span.start, path.to_path_buf()));
    }
    ranked.sort_by_key(|(distance, index, byte, _)| (*distance, *index, *byte));
    let evicted = pictures.demand(key, ranked.into_iter().map(|(_, _, _, path)| path));
    drop(pictures);
    if evicted {
        chat.markdown_cache.borrow_mut().release_history();
        chat.invalidate_geometry();
    }
}

#[allow(clippy::too_many_arguments)]
fn build_transcript(
    font: &Font,
    chat: &Chat,
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    thinking: bool,
    background_tasks: Option<BackgroundTasksBlock>,
    rows: i32,
    output_scale: f32,
    outside: bool,
    previous: &HashMap<(u8, usize), Arc<ChatMessage>>,
) -> TranscriptLayout {
    let (band_top, band_bottom) = transcript_band(height, content_top, chat.agent.is_mixed(), rows);
    let content_width = width.saturating_sub(sidebar);
    let maximum_bubble_width = (content_width * bubble_width_share() / 100).max(180);
    // Tables expand to full available width instead of the 70% prose cap to avoid cramping columns
    // unnecessarily.
    let maximum_table_bubble_width = content_width
        .saturating_sub(bubble_side_margin() * 2)
        .max(maximum_bubble_width);
    let room = markdown::Room {
        text: maximum_bubble_width.saturating_sub(bubble_text_inset() * 2),
        table: maximum_table_bubble_width.saturating_sub(bubble_text_inset() * 2),
    };
    // Synthesized bold/italic share glyph advances, so one measurement fits all text runs.
    let key = MarkdownLayoutKey {
        text_width_limit: room.text,
        table_width_limit: room.table,
        text_size_bits: message_text_size().to_bits(),
        output_scale_bits: output_scale.to_bits(),
        font_identity: std::ptr::from_ref(font).addr(),
        interface_font: seeddesk_ui::appearance::face_key(
            seeddesk_ui::appearance::theme::FaceRole::Interface,
        ),
        monospace_font: seeddesk_ui::appearance::face_key(
            seeddesk_ui::appearance::theme::FaceRole::Monospace,
        ),
        chinese_characters: seeddesk_locale::presentation::chinese_characters(),
        language: seeddesk_locale::presentation::preferences().language,
        style_epoch: MARKDOWN_LAYOUT_STYLE_EPOCH,
        outside_text: outside,
    };
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let open_footer_height = theme.metric(spacing.open_message_footer_height);
    let open_button_width = open_message_button_width();
    // An outside message is drawn whole: it offers no Open message control.
    let folds = transcript_folds() && !outside;
    let lay_out =
        |message: Arc<ChatMessage>, standing: MessageStanding, layout: MarkdownMessageLayout| {
            let layout = if folds {
                layout.folded(FOLDED_MESSAGE_LINES)
            } else {
                layout
            };
            let bubble_height = bubble_text_room()
                .saturating_add(layout.content_height)
                .saturating_add(if layout.shortened {
                    open_footer_height
                } else {
                    0
                });
            // A single width clamp serves both prose and tables because only table lines ever
            // exceed the 70% prose measure.
            let minimum_width = if layout.shortened {
                open_button_width + bubble_text_inset() * 2
            } else {
                130
            };
            let bubble_width = (layout.maximum_line_width + bubble_text_inset() * 2)
                .clamp(minimum_width, maximum_table_bubble_width.max(minimum_width));
            MessageBlock {
                message,
                standing,
                lines: layout.lines,
                inlays: layout.inlays,
                line_offsets: layout.line_offsets,
                shortened: layout.shortened,
                bubble_width,
                bubble_height,
                block_height: bubble_height + spaced(28),
                activity_after: None,
                offers_template: false,
            }
        };
    // Display order is recorded -> queued -> prepared, placing each pending message in the
    // chronological order it will be sent.
    let queued = chat.queued_to_show();
    let prepared = chat.prepared_to_send();
    let mut cache = chat.markdown_cache.borrow_mut();
    let mut pictures = chat.picture_cache.borrow_mut();
    cache.establish_key(key);
    let source_changed = cache.source_revision != chat.source_revision.get();
    if source_changed {
        let mut unchanged = std::collections::HashSet::new();
        for (index, message) in chat.reader_messages().iter().enumerate() {
            let key = (0, chat.reader_base() + index);
            if previous.get(&key).is_some_and(|old| {
                let old = recorded_message_presentation(old);
                let new = recorded_message_presentation(message);
                old.text == new.text && old.compact == new.compact
            }) {
                unchanged.insert(key);
            }
        }
        for (kind, messages) in [
            (
                1,
                queued
                    .iter()
                    .map(|message| message.text.as_str())
                    .collect::<Vec<_>>(),
            ),
            (
                2,
                prepared
                    .iter()
                    .map(|text| text.as_str())
                    .collect::<Vec<_>>(),
            ),
        ] {
            for (index, source) in messages.into_iter().enumerate() {
                let key = (kind, index);
                if previous.get(&key).is_some_and(|old| old.text == source) {
                    unchanged.insert(key);
                }
            }
        }
        cache.preserve_source_keys(chat.source_revision.get(), &unchanged);
    }
    cache.establish_source_revision(chat.source_revision.get());
    cache.align_recorded(chat.reader_base());
    cache.begin_active();
    let activity_before = cache.activity();
    let mut markdown_budget = markdown::LayoutBudget::transcript();
    // Markdown layout budget only charges uncached projections; admission walks from the scroll
    // anchor so the visible viewport warms first, deferring excess messages to the next frame pass.
    // Fallible storage degrades to a deferred row under memory pressure rather than aborting.
    let recorded = chat.reader_messages().len();
    let queued_count = queued.len();
    let total_messages = recorded
        .saturating_add(queued_count)
        .saturating_add(prepared.len());
    let mut admissions = Vec::new();
    if admissions.try_reserve_exact(total_messages).is_ok() {
        admissions.resize(total_messages, MessageLayoutAdmission::Deferred);
    }
    let anchor = match chat.scroll {
        TranscriptScroll::Newest => total_messages.saturating_sub(1),
        TranscriptScroll::Held { message, .. } if recorded > 0 => message
            .saturating_sub(chat.reader_base())
            .min(recorded.saturating_sub(1)),
        TranscriptScroll::Held { .. } => 0,
    };
    // Minimum block height matching lay_out, bounding how many messages a viewport (including
    // tighter panes) can admit.
    let minimum_message_height = bubble_text_room()
        .saturating_add(message_line_height())
        .saturating_add(spaced(28));
    // Held pixel offset can outlive a shrink/edit; advance anchor past crossed messages.
    let messages_crossed_by_held_depth = match chat.scroll {
        TranscriptScroll::Held { pixels, .. } => {
            usize::try_from(pixels.max(0).div_euclid(minimum_message_height.max(1)))
                .unwrap_or(usize::MAX)
        }
        TranscriptScroll::Newest => 0,
    };
    let eager_messages = usize::try_from(
        band_bottom
            .saturating_sub(band_top)
            .div_euclid(minimum_message_height.max(1))
            .saturating_add(2),
    )
    .unwrap_or(usize::MAX)
    .saturating_add(messages_crossed_by_held_depth)
    .min(total_messages);
    // At the newest end `anchor` is the last message, so this same walk is
    // newest-to-oldest there. At a held message it first covers what follows
    // the anchor down the viewport, then works backwards above it.
    for (rank, combined) in (anchor..total_messages)
        .chain((0..anchor).rev())
        .enumerate()
    {
        let (standing, index, source, compact) = if combined < recorded {
            let presentation = recorded_message_presentation(&chat.reader_messages()[combined]);
            (
                MessageStanding::Recorded,
                combined,
                presentation.text,
                presentation.compact,
            )
        } else if combined < recorded.saturating_add(queued_count) {
            let index = combined - recorded;
            (MessageStanding::Queued, index, &*queued[index].text, false)
        } else {
            let index = combined - recorded - queued_count;
            (MessageStanding::Prepared, index, &*prepared[index], false)
        };
        if rank < eager_messages {
            cache.want_active(standing, index);
        }
        let retained = cache.retained_admission(standing, index, source, compact);
        let admission =
            if retained == Some(MessageLayoutAdmission::Literal) && rank < eager_messages {
                MessageLayoutAdmission::Literal
            } else if retained == Some(MessageLayoutAdmission::Rich)
                || cache.admit(standing, index, source, &mut markdown_budget)
            {
                MessageLayoutAdmission::Rich
            } else if rank < eager_messages {
                MessageLayoutAdmission::Literal
            } else {
                MessageLayoutAdmission::Deferred
            };
        if let Some(slot) = admissions.get_mut(combined) {
            *slot = admission;
        }
    }
    // Precompute one shared placeholder layout for all deferred cold-region blocks to avoid
    // hundreds of identical allocations during scroll.
    let deferred_layout = {
        let (lines, inlays, shortened) = lay_out_message(
            "",
            room,
            message_text_size(),
            font,
            MessageLayoutAdmission::Deferred,
            outside,
            &mut pictures,
        );
        MarkdownMessageLayout::from_lines(lines, inlays, shortened)
    };
    let mut blocks = Vec::with_capacity(
        chat.reader_messages()
            .len()
            .saturating_add(queued.len())
            .saturating_add(prepared.len()),
    );
    for (index, message) in chat.reader_messages().iter().enumerate() {
        let presentation = recorded_message_presentation(message);
        let admission = admissions.get(index).copied().unwrap_or_default();
        let layout = project_message(
            &mut cache,
            &mut pictures,
            MessageStanding::Recorded,
            index,
            presentation.text,
            admission,
            presentation.compact,
            room,
            font,
            outside,
            &deferred_layout,
        );
        blocks.push(lay_out(
            previous
                .get(&(0, chat.reader_base() + index))
                .filter(|old| !source_changed || old.as_ref() == message)
                .cloned()
                .unwrap_or_else(|| Arc::new(message.clone())),
            MessageStanding::Recorded,
            layout,
        ));
    }
    for (index, message) in queued.iter().enumerate() {
        let admission = admissions
            .get(recorded.saturating_add(index))
            .copied()
            .unwrap_or_default();
        let layout = project_message(
            &mut cache,
            &mut pictures,
            MessageStanding::Queued,
            index,
            &message.text,
            admission,
            false,
            room,
            font,
            outside,
            &deferred_layout,
        );
        blocks.push(lay_out(
            previous
                .get(&(1, index))
                .filter(|old| !source_changed || old.text == message.text)
                .cloned()
                .unwrap_or_else(|| Arc::new(unsaid_message(&message.text))),
            MessageStanding::Queued,
            layout,
        ));
    }
    for (index, text) in prepared.iter().enumerate() {
        let admission = admissions
            .get(recorded.saturating_add(queued_count).saturating_add(index))
            .copied()
            .unwrap_or_default();
        let layout = project_message(
            &mut cache,
            &mut pictures,
            MessageStanding::Prepared,
            index,
            text,
            admission,
            false,
            room,
            font,
            outside,
            &deferred_layout,
        );
        blocks.push(lay_out(
            previous
                .get(&(2, index))
                .filter(|old| !source_changed || old.text == **text)
                .cloned()
                .unwrap_or_else(|| Arc::new(unsaid_message(text))),
            MessageStanding::Prepared,
            layout,
        ));
    }
    // Request another pass only if no cache evictions/unretained occurred, preventing thrashing.
    let deferred_rows = blocks
        .iter()
        .filter(|block| Arc::ptr_eq(&block.lines, &deferred_layout.lines))
        .count();
    let cache_activity = cache.activity();
    cache.active.end();
    let active_loading = cache.active_pending();
    let loading = active_loading
        || (deferred_rows > 0
            && cache_activity.laid_out > activity_before.laid_out
            && cache_activity.evicted == activity_before.evicted
            && cache_activity.unretained == activity_before.unretained);
    // A pane answers neither of the controls under a message, so it draws
    // neither of them, nor the room they take.
    let in_pane = transcript_in_pane();
    if let Some((first, _)) = chat.first_user_message().filter(|_| !in_pane) {
        let block = match first {
            crate::FirstUserMessage::Recorded(index) => index,
            crate::FirstUserMessage::Queued(index) => {
                chat.reader_messages().len().saturating_add(index)
            }
            crate::FirstUserMessage::Prepared(index) => chat
                .reader_messages()
                .len()
                .saturating_add(queued.len())
                .saturating_add(index),
        };
        if let Some(block) = blocks.get_mut(block) {
            let save_width = save_template_button_width();
            let save_footer = theme.metric(spacing.save_template_footer_height);
            block.offers_template = true;
            block.bubble_width = block.bubble_width.max(save_width + bubble_text_inset() * 2);
            block.bubble_height = block.bubble_height.saturating_add(save_footer);
            block.block_height = block.block_height.saturating_add(save_footer);
        }
    }
    let delete_width = theme.metric(spacing.delete_queued_button_width);
    let delete_footer = theme.metric(spacing.delete_queued_footer_height);
    // A prepared message keeps this room while its opening is on its way, so
    // sending it moves nothing.
    for block in blocks
        .iter_mut()
        .filter(|block| block.standing.unsaid() && !in_pane)
    {
        let controls = if block.standing == MessageStanding::Prepared {
            delete_width * 2 + PREPARED_MESSAGE_BUTTON_GAP
        } else {
            delete_width
        };
        block.bubble_width = block.bubble_width.max(controls + bubble_text_inset() * 2);
        block.bubble_height = block.bubble_height.saturating_add(delete_footer);
        block.block_height = block.block_height.saturating_add(delete_footer);
    }
    let picture_sources = collect_picture_sources(&blocks, &mut cache);
    drop(cache);
    drop(pictures);
    let provider_activity = place_provider_activity_blocks(font, chat, sidebar, width, &mut blocks);
    let mut layout = TranscriptLayout {
        blocks,
        picture_sources,
        base: chat.reader_base(),
        // The models and counts under an opening are its own until it is
        // sent; the keystroke takes them with it.
        prepared_hint: chat
            .opening_awaits_start()
            .then(|| chat.fleet_to_send().models()),
        provider_activity,
        background_tasks,
        thinking,
        band_top,
        band_bottom,
        total_height: 0,
        flow: ViewportFlow::default(),
        line_starts: Box::new([]),
        loading,
    };
    layout.rebuild_flow();
    layout
}

#[allow(clippy::too_many_arguments)]
fn project_message(
    cache: &mut TranscriptMarkdownCache,
    pictures: &mut TranscriptPictureCache,
    standing: MessageStanding,
    index: usize,
    source: &str,
    admission: MessageLayoutAdmission,
    compact: bool,
    room: markdown::Room,
    font: &Font,
    outside: bool,
    deferred_layout: &MarkdownMessageLayout,
) -> MarkdownMessageLayout {
    if admission == MessageLayoutAdmission::Literal && source.len() > 4096 {
        return cache.active_literal(standing, index, source, room, font, deferred_layout);
    }
    let retained = match admission {
        MessageLayoutAdmission::Rich => None,
        MessageLayoutAdmission::Literal => cache.retained_layout(standing, index, source, compact),
        MessageLayoutAdmission::Deferred => {
            cache.offscreen_layout(standing, index, source, compact)
        }
    };
    if let Some(layout) = retained {
        return layout;
    }
    if admission == MessageLayoutAdmission::Deferred {
        return cache
            .measured_layout(standing, index, source, compact, deferred_layout)
            .unwrap_or_else(|| deferred_layout.clone());
    }
    let layout = cache.layout(standing, index, source, admission, compact, || {
        let (lines, inlays, shortened) = lay_out_message(
            source,
            room,
            message_text_size(),
            font,
            admission,
            outside,
            pictures,
        );
        (lines, inlays, shortened || compact)
    });
    cache.prepare_active(standing, index, layout, admission, font)
}

/// Height before a byte in a bounded portion; retains the boundary row (shared by overlapping
/// portions, even mid-wrap) and returns bubble top for compact messages.
pub(crate) fn history_prefix_height(
    font: &Font,
    sidebar: i32,
    width: i32,
    message: &ChatMessage,
    byte: usize,
    outside: bool,
    pictures: &mut TranscriptPictureCache,
) -> i32 {
    if recorded_message_presentation(message).compact {
        return 0;
    }
    let text = message.text.as_str();
    let mut byte = byte.min(text.len());
    while !text.is_char_boundary(byte) {
        byte -= 1;
    }
    if byte == 0 {
        return 0;
    }
    let content_width = width.saturating_sub(sidebar);
    let bubble = (content_width * bubble_width_share() / 100).max(180);
    let room = markdown::Room {
        text: bubble.saturating_sub(bubble_text_inset() * 2),
        table: content_width
            .saturating_sub(bubble_side_margin() * 2)
            .max(bubble)
            .saturating_sub(bubble_text_inset() * 2),
    };
    let prefix = &text[..byte];
    let admission = if markdown::LayoutBudget::transcript().try_admit(prefix) {
        MessageLayoutAdmission::Rich
    } else {
        MessageLayoutAdmission::Literal
    };
    let (lines, _, _) = lay_out_message(
        prefix,
        room,
        message_text_size(),
        font,
        admission,
        outside,
        pictures,
    );
    lines
        .iter()
        .take(lines.len().saturating_sub(1))
        .fold(0_i32, |height, line| height.saturating_add(line.height))
}

pub(crate) fn unsaid_message(text: &str) -> ChatMessage {
    ChatMessage {
        speaker: Speaker::User,
        text: text.to_owned(),
        item_id: None,
        model: None,
        at_unix_ms: None,
    }
}

pub(crate) fn bubble_left(sidebar: i32, width: i32, block: &MessageBlock) -> i32 {
    if block.message.speaker.addresses_the_agent() {
        width - bubble_side_margin() - block.bubble_width
    } else {
        agent_bubble_left(sidebar)
    }
}

/// Left column for agent bubbles, shared with the thinking indicator.
pub(crate) fn agent_bubble_left(sidebar: i32) -> i32 {
    sidebar + bubble_side_margin()
}

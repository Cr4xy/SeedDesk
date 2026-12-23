use super::super::{
    activity::*, background_tasks::*, code::*, find::*, hit_test::*, layout::build::*,
    layout::draft::*, layout::inlays::*, navigation::jumps::*, navigation::marks::*, prepared::*,
    style::*, support::*, templates::*,
};
use super::{draft::*, message::*};
use crate::ui::skins::{self, looks};
use crate::{render_plan_card, PlanCard, PlanCardChrome, PlanCardHover};
use seeddesk_ui::appearance::skin::State;

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_conversation(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    height: i32,
    font: &Font,
    chat: &Chat,
    answer: Option<(&Chat, i32)>,
    dragged_field_rows: i32,
    upper: Option<crate::QuestionViewport>,
    questions: &[crate::questions::QuestionCard],
    placeholder: &str,
    content_top: i32,
    focused: bool,
    caret_visible: bool,
    thinking: Option<u64>,
    background_tasks: Option<BackgroundTasksBlock>,
    handover_offered: bool,
    handover_models: &[AgentModel],
    hovered_jump: Option<TranscriptEnd>,
    hovered_mark: Option<usize>,
    hovered_inlay: Option<TranscriptInlayKey>,
    code_copy: CodeCopyView<'_>,
    find: Option<FindView<'_>>,
    prepared_accounts: &[Option<PreparedAccountOffer>],
    plan_card: Option<(&PlanCard, PlanCardChrome, Option<&PlanCardHover>)>,
) {
    // The plan card stands at the top of the column, the find bar under it,
    // and the conversation starts under both, so every measurement below is
    // made against the room the messages actually have.
    let find_top = content_top.saturating_add(plan_card.map_or(0, |(card, ..)| card.band()));
    let band_content_top = transcript_top(find_top, find.is_some());
    // While a question card stands over the field, the field writes the
    // card's answer: its draft is drawn here, ringed, and the card takes the
    // transcript's foot.
    let field_limit = upper.map(|layout| layout.field_limit);
    let rows = render_draft_limited(
        canvas,
        sidebar,
        width,
        height,
        font,
        answer.map_or(chat, |(draft, _)| draft),
        dragged_field_rows,
        placeholder,
        focused,
        caret_visible,
        handover_offered,
        handover_models,
        answer.is_some(),
        field_limit,
    );

    let transcript = |canvas: &mut Canvas<'_>| {
        render_transcript(
            canvas,
            sidebar,
            width - TRANSCRIPT_SURFACE_GUTTER,
            upper
                .filter(|layout| layout.plain)
                .map_or(height, |layout| height + layout.extra - layout.viewport.y),
            font,
            chat,
            questions,
            answer.map(|(_, dock)| dock),
            band_content_top,
            rows,
            thinking,
            background_tasks,
            TranscriptHover {
                jump: hovered_jump,
                mark: hovered_mark,
                inlay: hovered_inlay,
                code_copy,
            },
            find,
            true,
            prepared_accounts,
        );
    };
    if let Some(layout) = upper.filter(|layout| layout.plain) {
        canvas.clipped(layout.viewport, |canvas| {
            canvas.translated(layout.origin, transcript)
        });
    } else {
        transcript(canvas);
    }
    // The find bar stands above the band rather than in it, on the row the
    // conversation gave up for it, so nothing it draws is over a message.
    let chrome = |canvas: &mut Canvas<'_>| {
        if let Some((card, chrome, _)) = plan_card {
            render_plan_card(canvas, font, sidebar, width, content_top, card, chrome);
        }
        if let Some(view) = find {
            draw_find_bar(
                canvas,
                font,
                &find_bar_layout(sidebar, width, find_top),
                view.find,
                focused && view.caret_visible,
                view.hovered,
            );
        }
        // A row's hover card stands over the conversation under the card,
        // and over the find bar, which it may reach down past.
        if let Some((_, _, Some((area, heading, lines)))) = plan_card {
            render_hover_card(canvas, font, *area, heading, lines);
        }
    };
    if let Some(layout) = upper.filter(|layout| layout.extra > 0) {
        canvas.clipped(layout.viewport, |canvas| {
            canvas.translated(layout.origin, chrome)
        });
    } else {
        chrome(canvas);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TranscriptHover<'a> {
    pub(crate) jump: Option<TranscriptEnd>,
    pub(crate) mark: Option<usize>,
    pub(crate) inlay: Option<TranscriptInlayKey>,
    pub(crate) code_copy: CodeCopyView<'a>,
}

/// Draw one conversation's band: its messages and what follows them, its
/// scrollbar, and — where `controls` stands them, as it does for the open
/// conversation — the marks rail, the two jump pills and the template
/// button. A chat shown in a pane beside others draws the band alone, laid
/// out against the pane as the window it fills.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_transcript(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    height: i32,
    font: &Font,
    chat: &Chat,
    questions: &[crate::questions::QuestionCard],
    question_dock: Option<i32>,
    band_content_top: i32,
    rows: i32,
    thinking: Option<u64>,
    background_tasks: Option<BackgroundTasksBlock>,
    hover: TranscriptHover<'_>,
    find: Option<FindView<'_>>,
    controls: bool,
    prepared_accounts: &[Option<PreparedAccountOffer>],
) {
    let question_dock = question_dock.unwrap_or_else(|| {
        crate::frontend::QuestionFooter::new(
            questions,
            sidebar,
            width,
            transcript_band(height, band_content_top, chat.agent.is_mixed(), rows),
            0,
        )
        .area
        .height
    });
    let TranscriptHover {
        jump: hovered_jump,
        mark: hovered_mark,
        inlay: hovered_inlay,
        code_copy,
    } = hover;
    let layout = layout_transcript(
        font,
        chat,
        sidebar,
        width,
        height - question_dock,
        band_content_top,
        thinking.is_some(),
        background_tasks,
        rows,
        canvas.scale,
    );
    let line_starts = block_line_starts(&layout);
    let (clip_top, clip_bottom) = (layout.band_top, layout.band_bottom);
    // One reading of the clock dates every message this frame draws, so the
    // whole transcript agrees on which day is today.
    let today = local_civil_time(now_unix_ms());
    // The blocks this frame shows, placed once: the messages are drawn from
    // them, and the rail beside them lights exactly the marks they contain.
    let placed = layout
        .visible_blocks(layout.offset_from_end(chat.scroll))
        .collect::<Vec<_>>();
    let reading = placed.first().map_or(0..0, |(first, _)| {
        layout.base.saturating_add(*first)
            ..layout.base.saturating_add(
                placed
                    .last()
                    .map_or(*first, |(last, _)| last + 1)
                    .min(layout.recorded_blocks()),
            )
    });
    for (index, y) in placed.iter().copied() {
        // Past the last message stand the prepared-message, provider-activity,
        // background-task, and thinking blocks. The conversation places each
        // like a block of its own, but none carries a speaker or selection.
        let Some(block) = layout.blocks.get(index) else {
            if layout.prepared_hint.is_some() && index == layout.blocks.len() {
                draw_prepared_hint(
                    canvas,
                    sidebar,
                    width,
                    font,
                    y,
                    chat,
                    prepared_accounts,
                    clip_top,
                    clip_bottom,
                );
            } else if layout.provider_activity_index() == Some(index) {
                if let Some(activity) = layout.provider_activity.as_ref() {
                    draw_provider_activity_block(
                        canvas,
                        sidebar,
                        width,
                        font,
                        y,
                        chat,
                        activity,
                        layout.trailing_activity_line_start(),
                        find.as_ref().map(|view| view.find),
                        clip_top,
                        clip_bottom,
                    );
                }
            } else if layout.background_tasks_index() == Some(index) {
                if let Some(tasks) = layout.background_tasks {
                    draw_background_tasks_block(
                        canvas,
                        sidebar,
                        width,
                        font,
                        y,
                        chat,
                        now_unix_ms(),
                        tasks,
                        clip_top,
                        clip_bottom,
                    );
                }
            } else if let Some(step) = thinking {
                draw_thinking_indicator(
                    canvas,
                    agent_bubble_left(sidebar),
                    y + THINKING_TOP_GAP,
                    chat.voice
                        .map_or_else(|| chat.agent.accent(), AgentModel::accent),
                    step,
                    clip_top,
                    clip_bottom,
                );
            }
            continue;
        };
        draw_message_block(
            canvas,
            sidebar,
            width,
            font,
            chat,
            index,
            y,
            block,
            line_starts[index],
            today,
            hovered_inlay,
            code_copy,
            find.as_ref().map(|view| view.find),
            clip_top,
            clip_bottom,
        );
        if let Some(activity) = block.activity_after.as_ref() {
            draw_provider_activity_block(
                canvas,
                sidebar,
                width,
                font,
                y.saturating_add(block.block_height),
                chat,
                activity,
                line_starts[index] + block.lines.len(),
                find.as_ref().map(|view| view.find),
                clip_top,
                clip_bottom,
            );
        }
    }
    let bar = layout.scrollbar_for_chat(sidebar, width, chat);
    draw_scrollbar(canvas, bar);
    let marks = transcript_marks_for_chat(&layout, chat);
    if controls {
        draw_transcript_marks(canvas, sidebar, &marks, reading, hovered_mark);
    }
    // Last of the conversation, over the messages rather than among them: both
    // controls float above whatever the reader scrolled away from, which is
    // what makes them findable without reading the text under them.
    for (end, area) in transcript_jump_layout(sidebar, width, bar) {
        if let Some(area) = area.filter(|_| controls) {
            draw_transcript_jump(canvas, font, area, end, hovered_jump == Some(end));
        }
    }
    if controls && chat.has_no_messages() {
        if let Some(area) =
            empty_chat_template_area(sidebar, width, layout.band_top, layout.band_bottom)
        {
            let theme = mutator_theme();
            skins::on(canvas).button(
                area,
                &looks::transcript::use_template(area.height / 2),
                State::REST,
            );
            draw_centered_text(
                canvas,
                font,
                area.x + area.width / 2,
                area.y + 24,
                crate::ui::view::panels_localization::text("p1600"),
                theme.text(theme.typography().transcript.use_template),
                theme.color(theme.palette().transcript.use_template_text),
            );
        }
    }
    if let Some(mark) =
        hovered_mark.and_then(|hovered| marks.iter().copied().find(|mark| mark.block == hovered))
    {
        let block = mark
            .block
            .checked_sub(layout.base)
            .and_then(|index| layout.blocks.get(index));
        let message = block.map(|block| block.message.as_ref()).or_else(|| {
            mark.block
                .checked_sub(chat.core.transcript_base)
                .and_then(|index| chat.core.messages.get(index))
        });
        let heading = message.map_or_else(
            || mark.kind.card_heading().to_owned(),
            |message| transcript_mark_card_heading(mark.kind, message, today),
        );
        let (_, widest) = transcript_mark_card_room(sidebar, width);
        let lines = block.map_or_else(
            || vec![crate::ui::view::panels_localization::text("transcript.read_mark").to_owned()],
            |block| {
                transcript_mark_card_lines(font, block, (widest - HOVER_CARD_PADDING * 2).max(1))
            },
        );
        render_hover_card(
            canvas,
            font,
            transcript_mark_card(font, sidebar, width, height, mark, &heading, &lines),
            &heading,
            &lines,
        );
    }
    if let Some((area, expansion)) = hovered_inlay.and_then(|key| {
        let inlay = laid_out_inlay(&layout, key)?;
        if !matches!(&inlay.kind, MessageInlayKind::Widget { .. }) {
            return None;
        }
        Some((
            placed_inlay_area(
                &layout,
                sidebar,
                width,
                layout.offset_from_end(chat.scroll),
                key,
            )?,
            laid_out_inlay_expansion(&layout, key)?,
        ))
    }) {
        let lines = message_inlay_card_lines(font, expansion, width, height);
        render_hover_card(
            canvas,
            font,
            message_inlay_card(font, width, height, area, &lines),
            message_inlay_card_heading(),
            &lines,
        );
    }
}

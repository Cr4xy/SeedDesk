use super::support::*;
use crate::ui::view::panels_localization::text as panel_text;
use crate::{themed, themed_metric, themed_text};

thread_local! {
    /// The share of its designed spacing the transcript is laid out with
    /// right now: all of it, except while a pane drawn more tightly than an
    /// open conversation lays out, draws or hit-tests its chat.
    static TRANSCRIPT_SPACING_PERCENT: std::cell::Cell<i32> = const { std::cell::Cell::new(100) };
    /// Whether the conversation being laid out folds what is least worth
    /// its room: a turn's tool activity to its one summary line, a long
    /// message to its first lines. Only the densest pane does.
    static TRANSCRIPT_FOLDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether the conversation being laid out is one of several shown side
    /// by side, whose pane answers no press but the ones it was given:
    /// controls the open conversation offers there are not drawn in it.
    static TRANSCRIPT_IN_PANE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn spaced(original: i32) -> i32 {
    let percent = TRANSCRIPT_SPACING_PERCENT.with(std::cell::Cell::get);
    if percent == 100 {
        return original;
    }
    (original * percent + 50) / 100
}

pub(crate) fn with_transcript_density<T>(percent: i32, folds: bool, run: impl FnOnce() -> T) -> T {
    struct Restore(i32, bool, bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            TRANSCRIPT_SPACING_PERCENT.with(|held| held.set(self.0));
            TRANSCRIPT_FOLDS.with(|held| held.set(self.1));
            TRANSCRIPT_IN_PANE.with(|held| held.set(self.2));
        }
    }
    let _restore = Restore(
        TRANSCRIPT_SPACING_PERCENT.with(|held| held.replace(percent.clamp(1, 100))),
        TRANSCRIPT_FOLDS.with(|held| held.replace(folds)),
        TRANSCRIPT_IN_PANE.with(|held| held.replace(true)),
    );
    run()
}

pub(crate) fn transcript_in_pane() -> bool {
    TRANSCRIPT_IN_PANE.with(std::cell::Cell::get)
}

pub(crate) fn transcript_folds() -> bool {
    TRANSCRIPT_FOLDS.with(std::cell::Cell::get)
}

/// The lines a folded message keeps before its **Open message** control.
pub(crate) const FOLDED_MESSAGE_LINES: usize = 12;

/// The share of its designed spacing the transcript keeps right now, which
/// every cached layout is keyed by.
pub(crate) fn transcript_spacing_percent() -> i32 {
    TRANSCRIPT_SPACING_PERCENT.with(std::cell::Cell::get)
}

/// Max bubble width as a percentage of conversation width: 70% reading measure in an open
/// conversation, widened to 88% in tighter panes so narrow panes do not waste a third of their
/// width.
pub(crate) fn bubble_width_share() -> i32 {
    if transcript_spacing_percent() < 100 {
        88
    } else {
        70
    }
}

pub(crate) const PREPARED_HINT_BOTTOM_GAP: i32 = 8;
pub(crate) fn prepared_hint_block_height(models: usize) -> i32 {
    let lines = i32::try_from(models.saturating_add(1)).unwrap_or(i32::MAX);
    PREPARED_HINT_TOP_GAP
        .saturating_add(message_line_height().saturating_mul(lines))
        .saturating_add(PREPARED_HINT_BOTTOM_GAP)
}

pub(crate) const FIND_BAR_BOTTOM_GAP: i32 = 10;
pub(crate) const HANDOVER_GAP: i32 = 12;
pub(crate) const WIDGET_BADGE_MARK_GAP: i32 = 5;
/// Reserved scrollbar gutter so growing the composer does not re-wrap messages or invalidate
/// caches.
pub(crate) const TRANSCRIPT_SURFACE_GUTTER: i32 = 20;
#[cfg(test)]
pub(crate) fn chat_menu_fill_color() -> Color {
    themed(|palette| palette.menu.fill)
}
#[cfg(test)]
pub(crate) fn content_top() -> i32 {
    content_column_top(crate::DEFAULT_SIDEBAR_WIDTH, crate::INITIAL_WIDTH)
}
/// Keep the theme's gap below the header even when its controls wrap.
pub(crate) fn content_column_top(sidebar: i32, width: u32) -> i32 {
    content_column_top_below(crate::header_height(sidebar, width))
}
pub(crate) fn content_column_top_below(header: i32) -> i32 {
    let gap =
        themed_metric(|spacing| (spacing.transcript.content_top - spacing.header.height).max(0));
    header.saturating_add(gap)
}
/// A notice grows by whole wrapped lines instead of cutting its diagnostic off
/// at the window's right edge. The minimum holds one line; every additional
/// line moves the content below it by the same amount it draws.
pub(crate) const NOTICE_MIN_HEIGHT: i32 = 34;
pub(crate) fn notice_text_size() -> f32 {
    themed_text(|typography| typography.transcript.notice)
}
pub(crate) use seeddesk_mutator_paint::{failure_accent_color, failure_bubble_color};
pub(crate) const NOTICE_HORIZONTAL_INSET: i32 = 28;
pub(crate) const NOTICE_VERTICAL_PADDING: i32 = 7;
pub(crate) const NOTICE_BOTTOM_GAP: i32 = 4;
pub(crate) fn message_line_height() -> i32 {
    themed_metric(|spacing| spacing.transcript.message_line_height)
}
/// The conversation-bubble text size, which selection geometry is measured
/// against. Markdown sizes everything else in a message from it, so a heading
/// grows with the body it heads.
pub(crate) use seeddesk_mutator_paint::message_text_size;
/// The rows between the top of a bubble and the top of its first line, and the
/// rows a bubble adds to its lines altogether.
pub(crate) const BUBBLE_TEXT_TOP: i32 = 8;
pub(crate) const BUBBLE_TEXT_ROOM: i32 = 28;
pub(crate) fn bubble_text_top() -> i32 {
    spaced(BUBBLE_TEXT_TOP)
}
pub(crate) fn bubble_text_room() -> i32 {
    spaced(BUBBLE_TEXT_ROOM)
}
/// The rows between the top of a message block and the top of the bubble in
/// it, which is the row the speaker's name and the time are written in.
pub(crate) const BUBBLE_BLOCK_DROP: i32 = 20;
/// `BUBBLE_BLOCK_DROP` scaled by transcript spacing, clamped so tight panes still fit the speaker
/// label (`+ 4` px) while 100% spacing keeps the exact designed drop.
pub(crate) fn bubble_block_drop() -> i32 {
    if transcript_spacing_percent() == 100 {
        return BUBBLE_BLOCK_DROP;
    }
    spaced(BUBBLE_BLOCK_DROP).max(message_label_size().ceil() as i32 + 4)
}
/// The rows between the top of a body line and the baseline its glyphs rest
/// on. Every other size in a message keeps this proportion.
pub(crate) fn message_text_baseline() -> i32 {
    themed_metric(|spacing| spacing.transcript.message_text_baseline)
}
pub(crate) fn message_label_size() -> f32 {
    themed_text(|typography| typography.transcript.message_label)
}
/// The space between the speaker's name and the timestamp beside it.
pub(crate) const MESSAGE_LABEL_GAP: i32 = 8;
pub(crate) const BUBBLE_TEXT_INSET: i32 = 17;
pub(crate) fn bubble_text_inset() -> i32 {
    spaced(BUBBLE_TEXT_INSET)
}
// Recovery footer for deferred rows when memory pressure prevents viewport replacement: offers full
// retained text in a bounded window, and is part of the message block so scrolling, drawing, and
// hit testing reserve space for it.
pub(crate) fn open_message_button_width() -> i32 {
    crate::localization::transcript_button_width(
        crate::localization::TranscriptButton::OpenMessage,
        themed_metric(|spacing| spacing.transcript.open_message_button_width),
    )
}
pub(crate) fn save_template_button_width() -> i32 {
    crate::localization::transcript_button_width(
        crate::localization::TranscriptButton::SaveTemplate,
        themed_metric(|spacing| spacing.transcript.save_template_button_width),
    )
}
pub(crate) fn open_message_button_label() -> &'static str {
    panel_text("transcript.open_message")
}
pub(crate) fn empty_chat_template_button_width() -> i32 {
    crate::localization::transcript_button_width(
        crate::localization::TranscriptButton::UseTemplate,
        themed_metric(|spacing| spacing.transcript.empty_chat_template_button_width),
    )
}
#[cfg(test)]
pub(crate) fn empty_chat_template_button_height() -> i32 {
    themed_metric(|spacing| spacing.transcript.empty_chat_template_button_height)
}
/// The columns between a bubble and the side of the conversation it hangs on,
/// which is also the room the far side keeps clear of the widest bubble.
pub(crate) const BUBBLE_SIDE_MARGIN: i32 = 34;
pub(crate) fn bubble_side_margin() -> i32 {
    spaced(BUBBLE_SIDE_MARGIN)
}
/// Vertical inset and horizontal gap around rich inlay items inside a bubble; matches the draft
/// input field's `PICTURE_INSET`/`PICTURE_GAP` so items read identically in both.
pub(crate) const MESSAGE_INLAY_INSET: i32 = PICTURE_INSET;
pub(crate) const MESSAGE_INLAY_GAP: i32 = PICTURE_GAP;

pub(crate) fn hover_card_heading_height() -> i32 {
    themed_metric(|spacing| spacing.menu.hover_card_heading_height)
}

pub(crate) fn hover_card_line_height() -> i32 {
    themed_metric(|spacing| spacing.menu.hover_card_line_height)
}

pub(crate) fn hover_card_text_size() -> f32 {
    themed_text(|typography| typography.menu.hover_card)
}

pub(super) const HOVER_CARD_GAP: i32 = 6;

pub(crate) const HOVER_CARD_MARGIN: i32 = 12;

/// Shared padding for all transcript hover cards (rich-item payload cards and rail-mark preview
/// cards) so both card types share identical chrome and window/anchor clearances.
pub(crate) const HOVER_CARD_PADDING: i32 = 10;
pub(crate) const MESSAGE_INLAY_CARD_MAX_WIDTH: i32 = 720;
pub(crate) fn message_inlay_card_heading() -> &'static str {
    panel_text("transcript.sent_as")
}
/// The color a code span and a fenced code block are drawn in, warm enough to
/// read as machine text against every bubble color.
pub(crate) const CODE_TEXT_COLOR: Color = Color(247, 214, 165); // theme-ratchet: content
/// How far a quotation's text is taken back toward the bubble behind it, out
/// of 255, so it reads as something the writer is reporting rather than
/// saying.
pub(crate) const QUOTED_TEXT_SHARE: u16 = 78;
/// The thickness of a thematic break, a table's heading rule, and the rule
/// through struck-out text, and how far above the bottom of its line a
/// heading rule is drawn.
pub(crate) const RULE_THICKNESS: i32 = 1;
pub(crate) const RULE_DROP: i32 = 3;
pub(crate) fn quote_bar_width() -> i32 {
    themed_metric(|spacing| spacing.transcript.quote_bar_width)
}
/// The columns a code span's pill reaches past its text on each side, and the
/// rows it keeps clear at the top and bottom of its line.
pub(crate) const CODE_PILL_INSET: i32 = 3;
pub(crate) const CODE_PILL_DROP: i32 = 2;
/// Where the rule through struck-out text crosses it, as a share of the size
/// it is drawn at above the baseline.
pub(crate) const STRIKE_HEIGHT: f32 = 0.3;
/// Fade factors into the background for written-but-unsent prepared messages: muted enough to
/// distinguish from sent/agent messages while remaining legible for editing.
pub(crate) const PREPARED_BUBBLE_FADE: f32 = 0.68;
pub(crate) const PREPARED_TEXT_FADE: f32 = 0.5;
/// Text size and top gap for the prepared-messages hint block below prepared drafts; its layout
/// spans `PREPARED_HINT_TOP_GAP`, one line per model plus the hint sentence, and a message-block
/// bottom gap.
pub(crate) fn prepared_hint_text_size() -> f32 {
    themed_text(|typography| typography.transcript.block_text)
}
pub(crate) const PREPARED_HINT_TOP_GAP: i32 = 4;
/// Size and gap for the per-model launch-count stepper on prepared-hint lines. The count occupies a
/// fixed-width slot rather than fitting its digits so +/- buttons never shift during repeated
/// clicks.
pub(crate) const PREPARED_STARTS_BUTTON_SIZE: i32 = 18;
pub(crate) const PREPARED_STARTS_GAP: i32 = 10;
/// Label for the add-model button ending the prepared-hint sentence line; sits in a fixed-width
/// slot rather than fitting its text so the button never shifts.
pub(crate) fn prepared_fleet_add_label() -> &'static str {
    panel_text("transcript.add_model")
}
pub(crate) const PREPARED_ACCOUNT_PADDING: i32 = 7;
pub(crate) fn prepared_account_auto_label() -> &'static str {
    panel_text("transcript.account_auto")
}
/// How far above the baseline the middle of a button's sign is drawn, at the
/// size the line is written in. Both signs are math symbols standing on the
/// same axis, which is what a button is centered on.
pub(crate) const PREPARED_STARTS_SIGN_RISE: i32 = 4;
/// The stepper's fill color, shared by the other small transcript controls.
#[cfg(test)]
pub(crate) fn prepared_starts_button_color() -> Color {
    themed(|palette| palette.transcript.small_control)
}
/// Height of a single-row message input strip (field plus bottom margin, which matches side
/// margins); multi-row fields keep their bottom edge fixed and grow upward via `message_field_top`.
pub(crate) fn input_area_height() -> i32 {
    themed_metric(|spacing| spacing.transcript.input_area_height)
}
pub(crate) const HANDOVER_ROWS: i32 = 2;
/// Max buttons per handover row (`ceil(models / HANDOVER_ROWS)`); an incomplete final row stretches
/// its buttons across the same width so all rows align with the message field.
pub(crate) fn handover_columns(models: usize) -> i32 {
    let rows = usize::try_from(HANDOVER_ROWS).unwrap_or(1).max(1);
    i32::try_from(models.max(1).div_ceil(rows)).unwrap_or(i32::MAX)
}
pub(crate) const HANDOVER_ROW_GAP: i32 = 8;
pub(crate) fn handover_band() -> i32 {
    themed_metric(|spacing| spacing.transcript.handover_height) * HANDOVER_ROWS
        + HANDOVER_ROW_GAP * (HANDOVER_ROWS - 1)
        + HANDOVER_GAP
}
pub(crate) const HANDOVER_BUTTON_GAP: i32 = 10;
pub(crate) const TRANSCRIPT_BOTTOM_GAP: i32 = 28;
/// Fixed width for the jump-to-top and jump-to-bottom pills; kept uniform rather than fitted to
/// each label so both controls share identical shape.
#[cfg(test)]
pub(crate) fn transcript_jump_width() -> i32 {
    themed_metric(|spacing| spacing.transcript.jump_width)
}
#[cfg(test)]
pub(crate) fn transcript_jump_height() -> i32 {
    themed_metric(|spacing| spacing.transcript.jump_height)
}
pub(crate) const TRANSCRIPT_JUMP_INSET: i32 = 12;
pub(crate) const TRANSCRIPT_JUMP_TEXT_INSET: i32 = 14;
#[cfg(test)]
pub(crate) fn transcript_jump_text_size() -> f32 {
    themed_text(|typography| typography.transcript.jump)
}
/// Jump-pill border/fill colors: chosen to lift cleanly off all three possible backdrops beneath
/// the floating control (window background, agent bubble, and user bubble).
#[cfg(test)]
pub(crate) fn transcript_jump_edge_color() -> Color {
    themed(|palette| palette.transcript.jump_edge)
}
#[cfg(test)]
pub(crate) fn transcript_jump_color() -> Color {
    themed(|palette| palette.transcript.jump)
}
#[cfg(test)]
pub(crate) fn transcript_jump_hover_color() -> Color {
    themed(|palette| palette.transcript.jump_hover)
}
/// A resting control leaves the conversation beneath it prominent. Hovering
/// restores the entire control to full opacity before it can be pressed.
pub(crate) const TRANSCRIPT_JUMP_RESTING_OPACITY: u8 = u8::MAX / 5;

/// What the card writes where the bubble draws a picture, so a message that
/// was one picture and nothing else still reads as something.
pub(super) fn transcript_mark_card_picture() -> &'static str {
    panel_text("transcript.picture")
}

pub(crate) const TRANSCRIPT_MARK_CARD_LINES: usize = 6;

/// How far a gate's mark at rest is faded from its bubble's accent toward the
/// window, which leaves the full accent to say its bubble is on screen.
pub(crate) const TRANSCRIPT_GATE_MARK_REST_FADE: f32 = 0.45;

/// Hit-test radius from a rail mark's center; clicks beyond this pass through to underlying
/// content, and marks closer than `2 * TRANSCRIPT_MARK_REACH` split overlap so the nearest mark
/// wins.
pub(crate) const TRANSCRIPT_MARK_REACH: i32 = 10;

/// Center-to-center spacing for rail marks: centered and uniformly spaced regardless of message
/// length, compressing evenly when a run exceeds band height so no message silently loses its mark.
pub(crate) const TRANSCRIPT_MARK_SPACING: i32 = 12;

/// The clear rows the rail keeps at either end of the band, so a mark at
/// either end of a conversation is drawn whole rather than against an edge.
pub(crate) const TRANSCRIPT_MARK_INSET: i32 = 8;

pub(crate) const TRANSCRIPT_MARK_HOVER_SIZE: i32 = 11;

/// How wide a mark is drawn at rest, and while the pointer is on it. It grows
/// rather than only changing colour, so which one the card belongs to is
/// legible from the shape alone.
pub(super) const TRANSCRIPT_MARK_SIZE: i32 = 7;

/// Width of the left-edge mark rail (one mark per user message and finished gate); set to
/// `BUBBLE_SIDE_MARGIN` so the rail occupies existing margin without shifting transcript layout.
pub(crate) const TRANSCRIPT_MARK_RAIL_WIDTH: i32 = BUBBLE_SIDE_MARGIN;
pub(crate) fn transcript_mark_rail_width() -> i32 {
    bubble_side_margin()
}
/// The Copy pill in a fenced code block's bar; inside the panel rather than outside so it never
/// overflows the bubble or overlaps surrounding text.
pub(crate) const CODE_COPY_INSET: i32 = 4;
pub(crate) const CODE_COPY_TEXT_INSET: i32 = 8;
#[cfg(test)]
pub(crate) fn code_copy_text_size() -> f32 {
    themed_text(|typography| typography.transcript.code_copy)
}
#[cfg(test)]
pub(crate) fn code_copy_edge_color() -> Color {
    themed(|palette| palette.transcript.code_copy_edge)
}
#[cfg(test)]
pub(crate) fn code_copy_color() -> Color {
    themed(|palette| palette.transcript.code_copy)
}
#[cfg(test)]
pub(crate) fn code_copy_hover_color() -> Color {
    themed(|palette| palette.transcript.code_copy_hover)
}
/// What the control says before it has handed the block over, and what it
/// says for as long as the clipboard is still holding what it handed over.
pub(crate) fn code_copy_label(held: bool) -> &'static str {
    panel_text(if held {
        "transcript.copied"
    } else {
        "transcript.copy"
    })
}
/// The clear columns before and after the language in a code block's bar.
pub(crate) const CODE_BAR_LABEL_INSET: i32 = 8;
/// How a conversation stands its fenced blocks: under a bar with the language
/// and the Copy control, tall enough to keep the control clear of the code.
/// The control is as wide as its longer label needs.
pub(crate) fn code_bar_style(font: &Font) -> crate::markdown::FenceStyle {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let size = theme.text(theme.typography().transcript.code_copy);
    let label = [false, true]
        .map(|held| text_width(font, code_copy_label(held), size).ceil() as i32)
        .into_iter()
        .fold(0, i32::max);
    crate::markdown::FenceStyle {
        bar: theme.metric(spacing.code_copy_height) + CODE_COPY_INSET * 2,
        control: theme
            .metric(spacing.code_copy_width)
            .max(label + CODE_COPY_TEXT_INSET * 2),
        label_size: size,
        label_inset: CODE_BAR_LABEL_INSET,
    }
}
/// What the conversation says over a chart it cannot draw and in place of a
/// message still being laid out.
pub(crate) fn markdown_captions() -> crate::markdown::Captions<'static> {
    crate::markdown::Captions {
        unclosed_chart: panel_text("transcript.chart_unclosed"),
        undrawable_chart: panel_text("transcript.chart_undrawable"),
        loading: panel_text("transcript.loading"),
    }
}
pub(crate) const FIND_BAR_TOP_GAP: i32 = 2;
/// Vertical band reserved at the top of the transcript for the find bar; laid out above the
/// conversation rather than floating over it so matched lines near the top are not obscured.
pub(crate) fn find_bar_band() -> i32 {
    FIND_BAR_TOP_GAP
        + themed_metric(|spacing| spacing.transcript.find_bar_height)
        + FIND_BAR_BOTTOM_GAP
}
pub(crate) const FIND_BAR_INSET: i32 = 10;
pub(crate) const FIND_BAR_GAP: i32 = 8;
/// Default width of the find-bar query field; narrow windows drop adjacent bar controls before
/// shrinking the field below its minimum because it has no keyboard substitute.
#[cfg(test)]
pub(crate) fn find_field_width() -> i32 {
    themed_metric(|spacing| spacing.transcript.find_field_width)
}
pub(crate) const FIND_FIELD_MIN_WIDTH: i32 = 96;
pub(crate) const FIND_FIELD_TEXT_INSET: i32 = 10;
pub(crate) fn find_text_size() -> f32 {
    themed_text(|typography| typography.transcript.find_bar)
}
/// Highlight color for the active find match; drawn behind glyphs (like selection) and
/// intentionally warm to stay distinct from cool `selection_color()` when both appear together.
#[cfg(test)]
pub(crate) fn find_current_match_color() -> Color {
    themed(|palette| palette.transcript.find_current_match)
}
/// How tall the edge along the foot of a match is, in logical pixels: the
/// match the reader is standing on, `current`, carries it twice as tall.
pub(crate) const fn find_match_edge(current: bool) -> i32 {
    if current {
        2
    } else {
        1
    }
}
/// The clear space a revealed match keeps from the edges of the band, so the
/// line it stands in is read with the conversation round it rather than
/// against an edge.
pub(crate) fn find_reveal_margin() -> i32 {
    message_line_height()
}
/// The clear space between the conversation's scrollbar and the right edge of
/// the window, which is also what everything drawn inside the band stops short
/// of so the track is never reached through something else.
pub(crate) const SCROLLBAR_TRANSCRIPT_MARGIN: i32 = 6;
/// The message-field text size, which the caret is measured against.
pub(crate) fn input_text_size() -> f32 {
    themed_text(|typography| typography.transcript.message_field)
}
/// The message field's first text column, relative to the content area.
pub(crate) const INPUT_TEXT_LEFT: i32 = 50;
pub(crate) use seeddesk_mutator_paint::{caret_height, caret_width};
#[cfg(test)]
pub(crate) fn input_text_baseline() -> i32 {
    themed_metric(|spacing| spacing.transcript.input_text_baseline)
}
/// The clear space above the field's first row and below its last.
pub(crate) const INPUT_FIELD_PADDING: i32 = 17;
/// How far above the message field, or above a mixed chat's model buttons,
/// the darker band the field is drawn in begins.
pub(crate) const INPUT_BAND_MARGIN: i32 = 18;
/// Auto-grow row cap before the message field scrolls; users can expand past it by dragging the top
/// edge, which `message_field_rows_for_height` treats as a floor.
pub(crate) const INPUT_MAX_ROWS: i32 = 4;
/// Hit-test reach in px below the message field's top edge for drag-resizing (added to the band
/// margin above); extends into `INPUT_FIELD_PADDING` without reaching the first text row.
pub(crate) const MESSAGE_FIELD_EDGE_GRAB: i32 = 5;
/// The gap between the message field's right edge and the scrollbar a draft
/// too tall to fit is scrolled by, and the gap below and above its track.
pub(crate) const INPUT_SCROLLBAR_INSET: i32 = 8;
/// Clear space above the bubble, on top of the gap the message before it
/// already ends with.
pub(crate) const THINKING_TOP_GAP: i32 = 6;
/// The block the indicator occupies at the end of the conversation: the gap
/// above the bubble, the bubble, its tail, and the same clear space below that
/// a message block ends with.
pub(crate) fn thinking_block_height() -> i32 {
    THINKING_TOP_GAP + thinking_bubble_height() + thinking_tail_drop() + 8
}
/// Fade toward background for agent progress notes (rendered without a bubble, using a left accent
/// rule); retains answer-bubble geometry so selection, search, and source inspector measure it
/// identically.
pub(crate) const PROGRESS_TEXT_FADE: f32 = 0.35;
/// How far the label above a progress line and the rule beside it are taken
/// back from the model's own color toward the background.
pub(crate) const PROGRESS_ACCENT_FADE: f32 = 0.4;
pub(crate) const PROGRESS_RULE_INSET: i32 = 5;
/// The clear columns on each side of a picture, which are also what shows a
/// selected picture as selected around the opaque image itself.
pub(crate) const PICTURE_GAP: i32 = 4;
/// Height of an inline pointed-widget badge: sized to one input row minus `PICTURE_INSET` padding
/// rather than `PICTURE_ROWS` so short widget names fit inline.
pub(crate) fn widget_badge_height() -> i32 {
    input_line_height() - PICTURE_INSET * 2
}
pub(crate) fn widget_badge_text_size() -> f32 {
    themed_text(|typography| typography.transcript.badge)
}
pub(crate) const WIDGET_BADGE_PADDING: i32 = 7;
/// The crosshair the badge opens with, drawn in a square this wide, and the
/// clear columns between it and the label.
pub(crate) const WIDGET_BADGE_MARK: i32 = 10;
pub(crate) const WIDGET_BADGE_LABEL_LEFT: i32 =
    WIDGET_BADGE_PADDING + WIDGET_BADGE_MARK + WIDGET_BADGE_MARK_GAP;
/// A chat dragged out of the sidebar is shown as a related but distinct rich
/// badge. Its violet family follows chat links, while the pointed widget keeps
/// its blue crosshair family.
pub(crate) fn chat_badge_accent_color() -> Color {
    themed(|palette| palette.transcript.chat_badge_accent)
}
/// The linked-chat glyph occupies the same opening square as the widget
/// crosshair, so either rich item wraps at the same point for the same label.
pub(crate) const CHAT_BADGE_MARK: i32 = WIDGET_BADGE_MARK;
pub(crate) const CHAT_BADGE_LABEL_LEFT: i32 =
    WIDGET_BADGE_PADDING + CHAT_BADGE_MARK + WIDGET_BADGE_MARK_GAP;
/// Hint under prepared messages explaining the non-obvious empty-field Enter trigger; placed
/// directly before the Start button, which does the same.
pub(crate) fn prepared_messages_hint() -> &'static str {
    crate::ui::view::panels_localization::text("prepared.hint")
}
/// The clear columns between the Edit and the Delete of one prepared message.
pub(crate) const PREPARED_MESSAGE_BUTTON_GAP: i32 = 8;

/// Returns `(line_height, baseline_offset)` for `size` text; keeps body metrics exact and scales
/// headings proportionally from `message_text_size()`.
pub(crate) fn message_line_box(size: f32) -> (i32, i32) {
    let scale = size / message_text_size();
    (
        (message_line_height() as f32 * scale).round() as i32,
        (message_text_baseline() as f32 * scale).round() as i32,
    )
}

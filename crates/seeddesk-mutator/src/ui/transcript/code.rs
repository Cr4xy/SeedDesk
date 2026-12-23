use super::{layout::build::*, layout::model::*, render::markdown::*, style::*, support::*};
use crate::markdown::Decoration;
use crate::ui::skins::{self, looks};
use seeddesk_ui::appearance::skin::State;

/// Draw the bar a fenced block stands over its code: the language its writer
/// named and, where `copy` says how it stands, the Copy control. It is drawn
/// after the code, because the bar of a block scrolled partly away stays at
/// the top of what is left of it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_code_bar(
    canvas: &mut Canvas<'_>,
    font: &Font,
    bar: Area,
    fence: &markdown::CodeFence,
    bubble: Color,
    fade: f32,
    copy: Option<CodeCopyState>,
    clip_top: i32,
    clip_bottom: i32,
) {
    let theme = mutator_theme();
    let text_size = theme.text(theme.typography().transcript.code_copy);
    let baseline =
        bar.y + bar.height / 2 + theme.metric(theme.spacing().transcript.code_copy_baseline_drop);
    rounded_rect_clipped(
        canvas,
        bar.x,
        bar.y,
        bar.width,
        bar.height,
        0,
        code_fill(bubble),
        clip_top,
        clip_bottom,
    );
    rounded_rect_clipped(
        canvas,
        bar.x,
        bar.y + bar.height - RULE_THICKNESS,
        bar.width,
        RULE_THICKNESS,
        0,
        code_bar_rule(bubble),
        clip_top,
        clip_bottom,
    );
    if let Some(language) = &fence.language {
        let room = bar.width - CODE_BAR_LABEL_INSET * 3 - fence.control;
        draw_text_clipped(
            canvas,
            font,
            bar.x + CODE_BAR_LABEL_INSET,
            baseline,
            &fit_text_prefix(font, language, room.max(1), text_size),
            text_size,
            mix_color(message_text_color(), window_background_color(), fade),
            clip_top,
            clip_bottom,
        );
    }
    let Some((copy, area)) = copy.zip(code_copy_area(bar, fence)) else {
        return;
    };
    let palette = &theme.palette().transcript;
    skins::on(canvas).rows(clip_top, clip_bottom).button(
        area,
        &looks::transcript::code_copy(
            theme.color(if copy.hovered {
                palette.code_copy_hover
            } else {
                palette.code_copy
            }),
            theme.color(palette.code_copy_edge),
            area.height / 2,
        ),
        State::REST.hovered(copy.hovered),
    );
    let label = fit_text_prefix(
        font,
        code_copy_label(copy.holding),
        area.width - CODE_COPY_TEXT_INSET * 2,
        text_size,
    );
    draw_text_clipped(
        canvas,
        font,
        area.x + (area.width - text_width(font, &label, text_size).ceil() as i32) / 2,
        baseline,
        &label,
        text_size,
        theme.color(palette.code_copy_text),
        clip_top,
        clip_bottom,
    );
}

/// How a block's Copy control stands: under the pointer, and whether the
/// clipboard still holds what it copied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CodeCopyState {
    pub(crate) hovered: bool,
    pub(crate) holding: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CodeCopyView<'a> {
    pub(crate) hovered: Option<CodeHit>,
    /// Live clipboard text served by this window; comparing against it rather than tracking clicks
    /// resets the "copied" state whenever anything else is copied anywhere.
    pub(crate) clipboard: Option<&'a str>,
}

/// Stable Copy identifier for a fenced code block within a layout: (block, source_byte) is unique
/// per block, and text is re-read from the message on click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CodeBlockKey {
    pub(in crate::ui::transcript) block: usize,
    pub(in crate::ui::transcript) source: usize,
}

/// Shared by press routing, hover invalidation, and rendering so all three agree on the hovered
/// block and copy control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CodeHit {
    pub(crate) block: CodeBlockKey,
    pub(crate) control: bool,
    /// On the block's bar beside its control, where the language is written
    /// and no code is.
    pub(crate) bar: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodePanel {
    pub(in crate::ui::transcript) code: Range<usize>,
    /// The block's panel, clipped to the band. A block scrolled halfway out
    /// of the conversation offers its control over the half still on screen
    /// rather than off the edge of the band with the rest of itself.
    pub(crate) panel: Area,
    pub(crate) fence: Arc<markdown::CodeFence>,
    /// The block's bar, over its first line, or at the top of the band while
    /// that line is scrolled out of it and the block is not. `None` where the
    /// surface stands no bar. Not clipped to the band.
    pub(crate) bar: Option<Area>,
}

/// Returns visible fenced code panels between clip_top and clip_bottom in reading order; contiguous
/// lines sharing a source range are merged into one panel.
pub(crate) fn code_panels(
    block: &MessageBlock,
    bubble_y: i32,
    text_left: i32,
    clip_top: i32,
    clip_bottom: i32,
) -> Vec<CodePanel> {
    let mut panels: Vec<CodePanel> = Vec::new();
    for line_index in block.visible_line_range(bubble_y, clip_top, clip_bottom) {
        let line = &block.lines[line_index];
        let (Some(code), Some(Decoration::Panel(width)), Some(fence)) =
            (line.code.as_ref(), line.decoration, line.fence.as_ref())
        else {
            continue;
        };
        let line_top = block.line_top(bubble_y, line_index);
        let line_bottom = line_top.saturating_add(line.height);
        let top = line_top.max(clip_top);
        let bottom = line_bottom.min(clip_bottom);
        if bottom <= top {
            continue;
        }
        let height = fence.fence.bar;
        // A block already under way holds its bar at the top of the band,
        // until its last line pushes the bar out with it.
        let bar = |from: i32| {
            (height > 0).then(|| Area {
                x: text_left,
                y: from.max(clip_top).min(line_bottom - height),
                width,
                height,
            })
        };
        match panels
            .last_mut()
            .filter(|panel| panel.code == *code && panel.panel.y + panel.panel.height == top)
        {
            Some(panel) => {
                panel.panel.height = bottom.saturating_sub(panel.panel.y);
                if panel.bar.is_some_and(|held| held.y < clip_top) {
                    panel.bar = bar(clip_top);
                }
            }
            None => panels.push(CodePanel {
                code: code.clone(),
                panel: Area {
                    x: text_left,
                    y: top,
                    width,
                    height: bottom.saturating_sub(top),
                },
                fence: fence.fence.clone(),
                bar: bar(line_top),
            }),
        }
    }
    panels
}

/// Reads the original message source for key rather than rendered lines, because rendered lines
/// wrap long lines and expand tabs to 4 spaces.
pub(crate) fn laid_out_code(layout: &TranscriptLayout, key: CodeBlockKey) -> Option<&str> {
    let block = layout.blocks.get(key.block)?;
    let code = block
        .lines
        .iter()
        .filter_map(|line| line.code.as_ref())
        .find(|code| code.start == key.source)?;
    block.message.text.get(code.clone())
}

pub(crate) fn code_copy_control(
    layout: &TranscriptLayout,
    sidebar: i32,
    width: i32,
    scroll: TranscriptScroll,
    key: CodeBlockKey,
) -> Option<Area> {
    let top = layout
        .visible_blocks(layout.offset_from_end(scroll))
        .find(|(index, _)| *index == key.block)
        .map(|(_, top)| top)?;
    let block = layout.blocks.get(key.block)?;
    let text_left = bubble_left(sidebar, width, block) + bubble_text_inset();
    let panel = code_panels(
        block,
        top + bubble_block_drop(),
        text_left,
        layout.band_top,
        layout.band_bottom,
    )
    .into_iter()
    .find(|panel| panel.code.start == key.source)?;
    let area = code_copy_area(panel.bar?, &panel.fence)?;
    let top = area.y.max(layout.band_top);
    let bottom = (area.y + area.height).min(layout.band_bottom);
    (bottom > top).then_some(Area {
        y: top,
        height: bottom - top,
        ..area
    })
}

/// The Copy control at the right of a block's bar, or `None` where a very
/// narrow conversation leaves the bar no room for it.
pub(crate) fn code_copy_area(bar: Area, fence: &markdown::CodeFence) -> Option<Area> {
    (bar.width >= fence.control.saturating_add(CODE_COPY_INSET * 2)).then(|| Area {
        x: bar.x + bar.width - CODE_COPY_INSET - fence.control,
        y: bar.y + CODE_COPY_INSET,
        width: fence.control,
        height: bar.height - CODE_COPY_INSET * 2,
    })
}
/// Hit-tests fenced code blocks, their bars and their copy controls; a press on the code itself
/// falls through to text selection.
pub(crate) fn placed_code_block_at(
    layout: &TranscriptLayout,
    sidebar: i32,
    width: i32,
    offset_from_end: i32,
    x: f64,
    y: f64,
) -> Option<CodeHit> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    for (index, top) in layout.visible_blocks(offset_from_end) {
        let Some(block) = layout.blocks.get(index) else {
            continue;
        };
        let text_left = bubble_left(sidebar, width, block) + bubble_text_inset();
        let bubble_y = top + bubble_block_drop();
        let Some(panel) = code_panels(
            block,
            bubble_y,
            text_left,
            layout.band_top,
            layout.band_bottom,
        )
        .into_iter()
        .find(|panel| panel.panel.contains(x, y)) else {
            continue;
        };
        return Some(CodeHit {
            block: CodeBlockKey {
                block: index,
                source: panel.code.start,
            },
            control: panel
                .bar
                .and_then(|bar| code_copy_area(bar, &panel.fence))
                .is_some_and(|area| area.contains(x, y)),
            bar: panel.bar.is_some_and(|bar| bar.contains(x, y)),
        });
    }
    None
}

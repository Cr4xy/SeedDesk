use super::{layout::build::*, layout::model::*, style::*, support::*};
use crate::markdown::Decoration;
use crate::ui::skins::{self, looks};
use seeddesk_ui::appearance::skin::State;

pub(crate) fn draw_code_copy(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: Area,
    hovered: bool,
    holding: bool,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let text_size = theme.text(theme.typography().transcript.code_copy);
    skins::on(canvas).button(
        area,
        &looks::transcript::code_copy(
            theme.color(if hovered {
                palette.code_copy_hover
            } else {
                palette.code_copy
            }),
            theme.color(palette.code_copy_edge),
            area.height / 2,
        ),
        State::REST.hovered(hovered),
    );
    draw_centered_text(
        canvas,
        font,
        area.x + area.width / 2,
        area.y + area.height / 2 + theme.metric(theme.spacing().transcript.code_copy_baseline_drop),
        &fit_text_prefix(
            font,
            if holding {
                CODE_COPY_HELD_LABEL
            } else {
                CODE_COPY_LABEL
            },
            area.width - CODE_COPY_TEXT_INSET * 2,
            text_size,
        ),
        text_size,
        theme.color(palette.code_copy_text),
    );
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodePanel {
    pub(in crate::ui::transcript) code: Range<usize>,
    /// The block's panel, clipped to the band. A block scrolled halfway out
    /// of the conversation offers its control over the half still on screen
    /// rather than off the edge of the band with the rest of itself.
    pub(crate) panel: Area,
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
        let (Some(code), Some(Decoration::Panel(width))) = (line.code.as_ref(), line.decoration)
        else {
            continue;
        };
        let top = block.line_top(bubble_y, line_index).max(clip_top);
        let bottom = block
            .line_top(bubble_y, line_index)
            .saturating_add(line.height)
            .min(clip_bottom);
        if bottom <= top {
            continue;
        }
        match panels
            .last_mut()
            .filter(|panel| panel.code == *code && panel.panel.y + panel.panel.height == top)
        {
            Some(panel) => panel.panel.height = bottom.saturating_sub(panel.panel.y),
            None => panels.push(CodePanel {
                code: code.clone(),
                panel: Area {
                    x: text_left,
                    y: top,
                    width,
                    height: bottom.saturating_sub(top),
                },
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
    code_copy_area(panel.panel)
}

/// Returns the top-right copy control rect for panel, or None if too small so the button never
/// obscures short code blocks.
pub(crate) fn code_copy_area(panel: Area) -> Option<Area> {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let width = theme.metric(spacing.code_copy_width);
    let height = theme.metric(spacing.code_copy_height);
    if panel.width < width.saturating_add(CODE_COPY_INSET * 2) || panel.height < height {
        return None;
    }
    Some(Area {
        x: panel
            .x
            .saturating_add(panel.width)
            .saturating_sub(CODE_COPY_INSET + width),
        // Inset from the top of the panel, and never past its bottom: a block
        // of one line is shorter than the inset the control would like.
        y: panel
            .y
            .saturating_add(CODE_COPY_INSET.min(panel.height - height)),
        width,
        height,
    })
}
/// Hit-tests fenced code blocks and their copy controls; hovering anywhere on a block reveals its
/// control, while non-control clicks fall through to text selection.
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
            control: code_copy_area(panel.panel).is_some_and(|area| area.contains(x, y)),
        });
    }
    None
}

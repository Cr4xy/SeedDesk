use super::super::{layout::inlays::*, style::*, support::*};
use crate::markdown::Decoration;
use crate::themed;

/// Everything a conversation line draws behind its own glyphs: the panel a
/// fenced code block stands on, the bar down a quotation, a thematic break,
/// the rule under a table's heading, and the pill behind every code span.
///
/// Rules and bands are mixed out of the bubble's own color. Code in light
/// themes uses the transcript's declared readable ground instead.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_line_background(
    canvas: &mut Canvas<'_>,
    font: &Font,
    line: &markdown::Line,
    inlays: &[MessageInlay],
    text_left: i32,
    line_top: i32,
    bubble: Color,
    clip_top: i32,
    clip_bottom: i32,
) {
    if let Some(diagram) = &line.diagram {
        rounded_rect_clipped(
            canvas,
            text_left,
            line_top,
            line.width,
            line.height,
            0,
            code_fill(bubble),
            clip_top,
            clip_bottom,
        );
        draw_flowchart(
            canvas,
            font,
            diagram,
            text_left,
            line_top + line.head(),
            bubble,
            clip_top,
            clip_bottom,
        );
        return;
    }
    let mut box_at = |x: i32, y: i32, width: i32, height: i32, radius: i32, color: Color| {
        rounded_rect_clipped(
            canvas,
            x,
            y,
            width,
            height,
            radius,
            color,
            clip_top,
            clip_bottom,
        );
    };
    match line.decoration {
        None => {}
        Some(Decoration::Panel(width)) => box_at(
            text_left,
            line_top,
            width,
            line.height,
            0,
            code_fill(bubble),
        ),
        Some(Decoration::Break(width)) => box_at(
            text_left,
            line_top + (line.height - RULE_THICKNESS) / 2,
            width,
            RULE_THICKNESS,
            0,
            rule_color(bubble),
        ),
        Some(Decoration::Underline(width)) => box_at(
            text_left,
            line_top + line.height - RULE_DROP,
            width,
            RULE_THICKNESS,
            0,
            rule_color(bubble),
        ),
        Some(Decoration::Band(width)) => box_at(
            text_left,
            line_top,
            width,
            line.height,
            0,
            band_color(bubble),
        ),
        Some(Decoration::Quote) => box_at(
            text_left,
            line_top,
            quote_bar_width(),
            line.height,
            0,
            rule_color(bubble),
        ),
    }
    // Skip inline code pills on `Decoration::Panel(_)` fenced blocks where every glyph is already
    // on the code panel.
    // Table row bands still receive pills so row banding and code spans stay visually distinct.
    if matches!(line.decoration, Some(Decoration::Panel(_))) {
        return;
    }
    for run in line.runs.iter().filter(|run| run.emphasis.code) {
        let width = message_text_width(font, inlays, &line.text[run.range.clone()], line.size);
        box_at(
            text_left + run.x - CODE_PILL_INSET,
            line_top + CODE_PILL_DROP,
            width.ceil() as i32 + CODE_PILL_INSET * 2,
            line.height - CODE_PILL_DROP * 2,
            5,
            code_fill(bubble),
        );
    }
}

/// One run of a conversation line: its glyphs in the color its emphasis calls
/// for, and the rule through them when it is struck out.
///
/// A run is taken `fade` of the way back toward the background behind it: all
/// of a message not said yet, as everything else that message draws is, and
/// some of a progress line, which is quieter than an answer. The markdown
/// colors are named here rather than derived from the bubble, so they are the
/// one thing the faded bubble color handed in does not already carry.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_message_run(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    line_top: i32,
    line: &markdown::Line,
    run: &markdown::Run,
    bubble: Color,
    fade: f32,
    clip_top: i32,
    clip_bottom: i32,
    paint: Option<&seeddesk_ui::text_layout::LineLayout>,
) {
    let font = font.for_line(line);
    let text = &line.text[run.range.clone()];
    let color = if run.link.is_some() {
        link_text_color()
    } else if let Some(fence) = line.fence.as_ref().filter(|_| run.emphasis.code) {
        diff_text_color(fence.tone, bubble)
    } else if run.emphasis.code {
        code_text_color()
    } else if run.emphasis.quoted {
        mixed(message_text_color(), bubble, QUOTED_TEXT_SHARE)
    } else {
        message_text_color()
    };
    let color = mix_color(color, window_background_color(), fade);
    if let Some(layout) = paint.or(line.shaped.as_deref()) {
        crate::ui::paint::draw_layout(
            canvas,
            font,
            x - run.x,
            line_top + line.baseline,
            layout,
            run.range.clone(),
            line.size,
            color,
            run.emphasis,
            clip_top,
            clip_bottom,
        );
    } else {
        draw_emphasized_text(
            canvas,
            font,
            x,
            line_top + line.baseline,
            text,
            line.size,
            color,
            run.emphasis,
            clip_top,
            clip_bottom,
        );
    }
    if run.link.is_some() {
        rounded_rect_clipped(
            canvas,
            x,
            line_top + line.baseline + 2,
            text_width(font, text, line.size).round() as i32,
            RULE_THICKNESS,
            0,
            color,
            clip_top,
            clip_bottom,
        );
    }
    if run.emphasis.struck {
        rounded_rect_clipped(
            canvas,
            x,
            line_top + line.baseline - (line.size * STRIKE_HEIGHT).round() as i32,
            text_width(font, text, line.size).round() as i32,
            RULE_THICKNESS,
            0,
            color,
            clip_top,
            clip_bottom,
        );
    }
}

/// Code in a light theme uses the transcript's declared text/ground pair.
/// The fixed amber ink on a darkened light bubble otherwise reads as pale
/// text on grey. Dark themes keep the established amber code treatment.
pub(crate) fn code_text_color() -> Color {
    if seeddesk_ui::appearance::scheme() == seeddesk_ui::appearance::theme::Scheme::Light {
        message_text_color()
    } else {
        CODE_TEXT_COLOR
    }
}

/// The colour of a fenced line: the Changes card's own for what a diff adds
/// and removes, the comparison window's for where a change stands in its file,
/// and the ordinary code ink for everything else. Each is taken towards the
/// message's text only as far as it needs to read on the block's ground, which
/// a theme declares them against no pair for.
pub(crate) fn diff_text_color(tone: markdown::DiffTone, bubble: Color) -> Color {
    let wanted = match tone {
        markdown::DiffTone::Plain => return code_text_color(),
        markdown::DiffTone::Added => themed(|palette| palette.review.lines_added),
        markdown::DiffTone::Removed => themed(|palette| palette.review.lines_removed),
        markdown::DiffTone::Hunk => themed(|palette| palette.review.hunk),
    };
    readable_towards(wanted, message_text_color(), code_fill(bubble))
}

/// `color`, or the nearest step from it towards `ink` that reads on `ground`
/// at the contrast ordinary text needs.
fn readable_towards(color: Color, ink: Color, ground: Color) -> Color {
    const STEPS: u16 = 16;
    (0..=STEPS)
        .map(|step| mixed(color, ink, step * 255 / STEPS))
        .find(|candidate| {
            let rgb = |color: &Color| [color.0, color.1, color.2];
            seeddesk_ui::appearance::contrast_ratio(rgb(candidate), rgb(&ground))
                >= MINIMUM_TEXT_CONTRAST
        })
        .unwrap_or(ink)
}

/// The contrast ordinary text needs on what stands behind it.
pub(crate) const MINIMUM_TEXT_CONTRAST: f64 = 4.5;

/// The rule between a fenced block's bar and its code. The bar itself has the
/// panel's own fill, so the two read as one block on every bubble.
pub(crate) fn code_bar_rule(bubble: Color) -> Color {
    mixed(code_fill(bubble), message_text_color(), 48)
}

/// The fill shared by code spans, fenced blocks and flowcharts. Light
/// themes use the existing transcript ground that declares their ink;
/// Original and other dark themes retain the bubble's shaded panel.
pub(crate) fn code_fill(bubble: Color) -> Color {
    if seeddesk_ui::appearance::scheme() == seeddesk_ui::appearance::theme::Scheme::Light {
        crate::themed(|palette| palette.transcript.system_bubble)
    } else {
        mixed(bubble, Color(0, 0, 0), 96) // theme-ratchet: content
    }
}

pub(crate) fn rule_color(bubble: Color) -> Color {
    mixed(bubble, message_text_color(), 110)
}

/// Alternating table row band: deliberately lifted toward text color rather than darkened like
/// [`code_fill`] so inline code pills remain darker.
pub(crate) fn band_color(bubble: Color) -> Color {
    mixed(bubble, message_text_color(), 22)
}

/// The fill inside a flowchart group's frame: the chart's panel lifted a
/// little toward its ink, so a group reads as one area while the nodes in it,
/// which keep the panel's own darker fill, still stand out.
pub(crate) fn group_fill(bubble: Color) -> Color {
    mixed(code_fill(bubble), rule_color(bubble), 40)
}

/// Paint the cached geometry using the same logical coordinates and text face
/// as the surrounding transcript. No browser, SVG engine or external process.
#[allow(clippy::too_many_arguments)]
fn draw_flowchart(
    canvas: &mut Canvas<'_>,
    font: &Font,
    diagram: &markdown::mermaid::Diagram,
    left: i32,
    top: i32,
    bubble: Color,
    clip_top: i32,
    clip_bottom: i32,
) {
    let theme = mutator_theme();
    let shape = &theme.shape().transcript;
    let group_radius = shape.flowchart_group;
    let node_radius = shape.flowchart_node;
    let label_radius = shape.flowchart_label;
    let text_color = theme.color(theme.palette().transcript.message_text);
    let ink = rule_color(bubble);
    let panel = code_fill(bubble);
    let group = group_fill(bubble);
    // Groups first, so every route and node of a group is drawn over its
    // frame rather than under it.
    for frame in &diagram.groups {
        rounded_rect_clipped(
            canvas,
            left + frame.x,
            top + frame.y,
            frame.width,
            frame.height,
            group_radius,
            ink,
            clip_top,
            clip_bottom,
        );
        rounded_rect_clipped(
            canvas,
            left + frame.x + 1,
            top + frame.y + 1,
            frame.width - 2,
            frame.height - 2,
            group_radius - 1,
            group,
            clip_top,
            clip_bottom,
        );
    }
    // Orthogonal edges use the clipped rectangle primitive, so a tall
    // offscreen route costs only its visible pixels. Only the short diagonal
    // arrowheads need a pixel walk. Stroke width scales with the text.
    let segment = |canvas: &mut Canvas<'_>, a: (i32, i32), b: (i32, i32)| {
        if a.0 == b.0 || a.1 == b.1 {
            rounded_rect_clipped(
                canvas,
                left + a.0.min(b.0),
                top + a.1.min(b.1),
                (b.0 - a.0).abs() + 1,
                (b.1 - a.1).abs() + 1,
                0,
                ink,
                clip_top,
                clip_bottom,
            );
            return;
        }
        let a = (canvas.device(left + a.0), canvas.device(top + a.1));
        let b = (canvas.device(left + b.0), canvas.device(top + b.1));
        let min_y = canvas.device(clip_top).max(0);
        let max_y = canvas.device(clip_bottom).min(canvas.device_height);
        let steps = (b.0 - a.0).abs().max((b.1 - a.1).abs()).max(1);
        // Chart dimensions have strict parser/layout bounds; horizontal rows
        // entirely outside the visible clip need no walk at all.
        if a.1.max(b.1) < min_y || a.1.min(b.1) >= max_y {
            return;
        }
        // The arrowhead is walked pixel by pixel, so the frame is told about
        // the stroke rather than about each of its pixels. The reach below
        // covers the rows one stroke lays down under each stepped point.
        let reach = canvas.scale.round().max(1.0) as i32;
        if canvas.skip(
            DeviceRect::new(
                a.0.min(b.0),
                a.1.min(b.1).max(min_y),
                a.0.max(b.0) + 1,
                (a.1.max(b.1) + reach).min(max_y),
            ),
            Signature::of(call::DIAGONAL)
                .color(ink)
                .i32(a.0)
                .i32(a.1)
                .i32(b.0)
                .i32(b.1)
                .i32(reach)
                .i32(min_y)
                .i32(max_y)
                .value(),
        ) {
            return;
        }
        for step in 0..=steps {
            let x = a.0 + (b.0 - a.0) * step / steps;
            let y = a.1 + (b.1 - a.1) * step / steps;
            for offset in 0..reach {
                if y + offset >= min_y && y + offset < max_y {
                    set_pixel(canvas, x, y + offset, ink);
                }
            }
        }
    };
    for edge in &diagram.edges {
        for pair in edge.points.windows(2) {
            segment(canvas, pair[0], pair[1]);
        }
        let mut arrow = |tip: (i32, i32), previous: (i32, i32)| {
            let dx = (tip.0 - previous.0).signum();
            let dy = (tip.1 - previous.1).signum();
            segment(
                canvas,
                tip,
                (tip.0 - dx * 7 + dy * 4, tip.1 - dy * 7 - dx * 4),
            );
            segment(
                canvas,
                tip,
                (tip.0 - dx * 7 - dy * 4, tip.1 - dy * 7 + dx * 4),
            );
        };
        if edge.start_arrow {
            if let Some(&next) = edge.points.iter().find(|&&p| p != edge.points[0]) {
                arrow(edge.points[0], next);
            }
        }
        if edge.end_arrow {
            let tip = *edge.points.last().expect("an edge has endpoints");
            if let Some(&previous) = edge.points.iter().rev().find(|&&p| p != tip) {
                arrow(tip, previous);
            }
        }
    }
    for node in &diagram.nodes {
        rounded_rect_clipped(
            canvas,
            left + node.x,
            top + node.y,
            node.width,
            node.height,
            node_radius,
            ink,
            clip_top,
            clip_bottom,
        );
        rounded_rect_clipped(
            canvas,
            left + node.x + 1,
            top + node.y + 1,
            node.width - 2,
            node.height - 2,
            node_radius - 1,
            panel,
            clip_top,
            clip_bottom,
        );
    }
    let (height, baseline) = message_line_box(diagram.size);
    for label in &diagram.labels {
        if label.text.is_empty() {
            continue;
        }
        let y = top + label.baseline;
        if y + height - baseline < clip_top || y - baseline >= clip_bottom {
            continue;
        }
        let ground = match label.ground {
            markdown::mermaid::Ground::Panel => panel,
            markdown::mermaid::Ground::Group => group,
        };
        rounded_rect_clipped(
            canvas,
            left + label.span.0 - 3,
            y - baseline,
            label.span.1 - label.span.0 + 6,
            height,
            label_radius,
            ground,
            clip_top,
            clip_bottom,
        );
        draw_text_clipped(
            canvas,
            font,
            left + label.x,
            y,
            &label.text,
            diagram.size,
            text_color,
            clip_top,
            clip_bottom,
        );
    }
}

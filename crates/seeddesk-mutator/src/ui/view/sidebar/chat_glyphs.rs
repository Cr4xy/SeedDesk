//! Sidebar row glyphs use window-wide colors in a fixed second-line order (queue, identity, VM lab)
//! with live broker state in a separate top-left slot.
//! chat_card.rs pairs each glyph with its full text description.

use super::*;
#[cfg(test)]
use crate::themed;
use crate::themed_metric;

/// Where every glyph's box stands below its row's top. The box is centred on
/// the second line's letters, which rest on `CHAT_ROW_LINE_BASELINE`.
pub(crate) const CHAT_GLYPH_TOP: i32 = 29;
pub(crate) fn chat_glyph_size() -> i32 {
    themed_metric(|spacing| spacing.sidebar.chat_glyph_size)
}
pub(crate) const CHAT_GLYPH_GAP: i32 = 5;
pub(crate) const CHAT_FIGURE_GAP: i32 = 7;
pub(crate) const CHAT_ROW_LINE_END_INSET: i32 = 6;

/// The colour of everything that says a chat is a Priority chat: its row's
/// glyph, the tint of its row, and the tag Test Jobs gives it.
#[cfg(test)]
pub(crate) fn chat_high_priority_color() -> Color {
    themed(|palette| palette.sidebar.chat_high_priority)
}
/// How much of that red a Priority chat's row is tinted with. Enough to pick
/// the marked rows out of a long list at a glance, little enough that the row
/// still reads as a row and its own marks keep their colours.
pub(crate) const CHAT_HIGH_PRIORITY_TINT: f32 = 0.16;
/// The water blue of everything that says a chat is in the side queue: its
/// row's waves, and the water Test Jobs draws in that queue.
#[cfg(test)]
pub(crate) fn chat_side_queue_color() -> Color {
    themed(|palette| palette.sidebar.chat_side_queue)
}
pub(crate) fn chat_gate_running_icon_color() -> Color {
    gate_running_accent_color()
}
#[cfg(test)]
pub(crate) fn chat_focused_command_icon_color() -> Color {
    gate_running_accent_color()
}
#[cfg(test)]
pub(crate) fn chat_vm_access_icon_color() -> Color {
    themed(|palette| palette.sidebar.chat_vm_access_icon)
}

#[cfg(test)]
pub(crate) fn chat_gate_running_icon_width() -> i32 {
    themed_metric(|spacing| spacing.sidebar.chat_gate_running_icon_width)
}
/// Where the portcullis, the prompt that shares its box, and the monitor
/// start below the top of a line of glyphs: each centred in the glyph box.
pub(crate) const CHAT_GATE_ICON_TOP: i32 = CHAT_GLYPH_TOP + 2;
pub(crate) const CHAT_VM_ICON_TOP: i32 = CHAT_GLYPH_TOP + 1;
/// Top-left corner of the leading-column gate-mark slot, positioned above the status disc and its
/// replacements so neither occludes the other.
pub(crate) const CHAT_GATE_MARK_LEFT: i32 = SIDEBAR_PADDING + 2;
pub(crate) const CHAT_GATE_MARK_TOP: i32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatGlyph {
    HighPriority,
    SideQueue,
    Coordinator,
    TakenOver,
    AutoMerge,
    Gate,
    FlakeGate {
        tests_done: u32,
        tests_total: u32,
    },
    FlakeGateOwed,
    FocusedCommand,
    /// Its task is finished, as its agent or its person said: a flag in
    /// the portcullis's box, filled once nothing of its work is left to
    /// land and hollow until then (`crate::done`).
    Done {
        landed: bool,
    },
    VmLab,
    /// A Quarantine chat reviewing untrusted code: a shield, in the failure
    /// red, ahead of every other glyph the chat has.
    Quarantine,
    /// It controls windows the person shared with it: a dot in the colour
    /// those windows' frames and badges wear.
    WindowControl {
        tint: u8,
    },
}

impl ChatGlyph {
    pub(crate) fn color(self) -> Color {
        let theme = mutator_theme();
        let palette = theme.palette();
        match self {
            Self::HighPriority => theme.color(palette.sidebar.chat_high_priority),
            Self::SideQueue => theme.color(palette.sidebar.chat_side_queue),
            Self::Coordinator => theme.color(palette.sidebar.chat_coordinator),
            Self::TakenOver => theme.color(palette.sidebar.chat_taken_over),
            Self::AutoMerge => theme.color(palette.sidebar.chat_auto_merge),
            Self::Gate | Self::FlakeGate { .. } | Self::FocusedCommand => {
                gate_running_accent_color()
            }
            Self::FlakeGateOwed => flake_gate_required_color(),
            Self::Done { .. } => canon_color(),
            Self::VmLab => theme.color(palette.sidebar.chat_vm_access_icon),
            // Quarantine's shield reuses the failure colour so every shipped
            // theme keeps untrusted review chats distinct on the row and card.
            Self::Quarantine => theme.color(palette.status.failed),
            Self::WindowControl { tint } => seeddesk_mutator_paint::themed_window_tint(tint),
        }
    }

    /// How wide the glyph is drawn. The marks made from rectangles keep the
    /// width they have always had; the ones made from curves are square.
    pub(crate) fn width(self) -> i32 {
        let theme = mutator_theme();
        let spacing = &theme.spacing().sidebar;
        match self {
            Self::Gate
            | Self::FlakeGate { .. }
            | Self::FlakeGateOwed
            | Self::FocusedCommand
            | Self::Done { .. } => theme.metric(spacing.chat_gate_running_icon_width),
            Self::VmLab => theme.metric(spacing.chat_vm_access_icon_screen_width),
            _ => theme.metric(spacing.chat_glyph_size),
        }
    }

    pub(crate) fn paint(self, canvas: &mut Canvas<'_>, x: i32, row_top: i32, background: Color) {
        match self {
            Self::Gate
            | Self::FlakeGate { .. }
            | Self::FlakeGateOwed
            | Self::FocusedCommand
            | Self::Done { .. } => {
                self.paint_gate_mark(canvas, x, row_top + CHAT_GATE_ICON_TOP);
            }
            Self::VmLab => {
                render_chat_vm_access_icon(canvas, x, row_top + CHAT_VM_ICON_TOP, background);
            }
            Self::HighPriority
            | Self::SideQueue
            | Self::Coordinator
            | Self::TakenOver
            | Self::AutoMerge
            | Self::Quarantine
            | Self::WindowControl { .. } => {
                paint_curved_glyph(canvas, self, x, row_top + CHAT_GLYPH_TOP, self.color());
            }
        }
    }

    /// Paints a curved glyph standalone (sharing the Quarantine shield with the Review PR button);
    /// rectangle-drawn glyphs are an intentional no-op.
    pub(crate) fn paint_mark(self, canvas: &mut Canvas<'_>, x: i32, top: i32, color: Color) {
        paint_curved_glyph(canvas, self, x, top, color);
    }

    fn paint_gate_mark(self, canvas: &mut Canvas<'_>, left: i32, top: i32) {
        match self {
            Self::Gate => render_chat_gate_running_icon(canvas, left, top),
            Self::FlakeGate {
                tests_done,
                tests_total,
            } => render_chat_flake_gate_icon(
                canvas,
                left,
                top,
                FlakeGateMark::Running {
                    tests_done,
                    tests_total,
                },
            ),
            Self::FlakeGateOwed => {
                render_chat_flake_gate_icon(canvas, left, top, FlakeGateMark::Required);
            }
            Self::FocusedCommand => render_chat_focused_command_icon(canvas, left, top),
            Self::Done { landed } => render_chat_done_icon(canvas, left, top, landed),
            _ => {}
        }
    }
}

pub(crate) fn render_chat_gate_mark(
    canvas: &mut Canvas<'_>,
    indent: i32,
    row_top: i32,
    glyph: ChatGlyph,
) {
    glyph.paint_gate_mark(
        canvas,
        indent + CHAT_GATE_MARK_LEFT,
        row_top + CHAT_GATE_MARK_TOP,
    );
}

/// Returns the single gate/done glyph for a row: broker ops run one at a time, a running Flake Gate
/// outranks an owed one, and active broker ops outrank Done.
pub(crate) fn chat_gate_glyph(entry: &ChatEntry) -> Option<ChatGlyph> {
    if let Some(mark) = chat_flake_gate_mark(entry) {
        return Some(match mark {
            FlakeGateMark::Running {
                tests_done,
                tests_total,
            } => ChatGlyph::FlakeGate {
                tests_done,
                tests_total,
            },
            FlakeGateMark::Required => ChatGlyph::FlakeGateOwed,
        });
    }
    if entry.authoritative_gate_is_running() {
        Some(ChatGlyph::Gate)
    } else if entry.focused_command_is_running() {
        Some(ChatGlyph::FocusedCommand)
    } else {
        entry.chat.done.as_ref().map(|done| ChatGlyph::Done {
            landed: done.finished(),
        })
    }
}

pub(crate) fn chat_row_glyphs(
    entry: &ChatEntry,
    merge: Option<ChatMergeIndicator>,
) -> Vec<ChatGlyph> {
    let mut glyphs = Vec::new();
    if entry.chat.high_priority {
        glyphs.push(ChatGlyph::HighPriority);
    }
    if entry.chat.side_queue {
        glyphs.push(ChatGlyph::SideQueue);
    }
    glyphs.extend(
        chat_row_suffixes(entry, merge)
            .into_iter()
            .filter_map(|suffix| suffix.glyph),
    );
    if entry.has_vm_access() {
        glyphs.push(ChatGlyph::VmLab);
    }
    if let Some(status) = entry
        .shared
        .window_control
        .as_ref()
        .filter(|status| status.holds_a_grant() && !status.label.is_empty())
    {
        glyphs.push(ChatGlyph::WindowControl { tint: status.tint });
    }
    glyphs
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ChatRowPiece {
    Text { text: String, color: Color },
    Glyph(ChatGlyph),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatRowPlaced {
    pub(crate) piece: ChatRowPiece,
    pub(crate) x: i32,
    pub(crate) width: i32,
}

impl ChatRowPlaced {
    #[cfg(test)]
    pub(crate) fn end(&self) -> i32 {
        self.x + self.width
    }

    #[cfg(test)]
    pub(crate) fn text(&self) -> Option<&str> {
        match &self.piece {
            ChatRowPiece::Text { text, .. } => Some(text),
            ChatRowPiece::Glyph(_) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn glyph(&self) -> Option<ChatGlyph> {
        match self.piece {
            ChatRowPiece::Glyph(glyph) => Some(glyph),
            ChatRowPiece::Text { .. } => None,
        }
    }
}

/// Lays out the second line without overlap; when narrow, drops figures first (still on the hover
/// card), then truncates the model name, then drops trailing glyphs.
pub(crate) fn chat_row_strip(
    font: &Font,
    left: i32,
    right: i32,
    model: (&str, Color),
    glyphs: &[ChatGlyph],
    figures: &[String],
) -> Vec<ChatRowPlaced> {
    let theme = mutator_theme();
    let size = theme.text(theme.typography().sidebar.chat_row_line);
    let figure_color = theme.color(theme.palette().sidebar.chat_figures);
    let width = |text: &str| text_width(font, text, size).ceil() as i32;
    let glyph_room = |kept: &[ChatGlyph]| -> i32 {
        kept.iter()
            .map(|glyph| CHAT_GLYPH_GAP + glyph.width())
            .sum()
    };
    let figures_room =
        |kept: &[String]| -> i32 { kept.iter().map(|text| CHAT_FIGURE_GAP + width(text)).sum() };
    let room = right - left;
    let mut kept_figures = figures.len();
    while kept_figures > 0
        && width(model.0)
            + glyph_room(glyphs)
            + figures_room(&figures[figures.len() - kept_figures..])
            > room
    {
        kept_figures -= 1;
    }
    let figures = &figures[figures.len() - kept_figures..];
    let mut kept_glyphs = glyphs.len();
    let model_text = if width(model.0) + glyph_room(glyphs) + figures_room(figures) <= room {
        model.0.to_owned()
    } else {
        while kept_glyphs > 0 && glyph_room(&glyphs[..kept_glyphs]) > room {
            kept_glyphs -= 1;
        }
        let cut = fit_text_prefix(
            font,
            model.0,
            room - glyph_room(&glyphs[..kept_glyphs]),
            size,
        );
        // An ellipsis with nothing before it names no model; the glyphs say
        // more in its place.
        if cut == "…" {
            String::new()
        } else {
            cut
        }
    };
    let mut placed = Vec::new();
    let mut x = left;
    if !model_text.is_empty() {
        let advance = width(&model_text);
        placed.push(ChatRowPlaced {
            piece: ChatRowPiece::Text {
                text: model_text,
                color: model.1,
            },
            x,
            width: advance,
        });
        x += advance;
    }
    for glyph in &glyphs[..kept_glyphs] {
        // The model's name may have been cut to nothing, and then the first
        // glyph needs no gap before it.
        if !placed.is_empty() {
            x += CHAT_GLYPH_GAP;
        }
        placed.push(ChatRowPlaced {
            piece: ChatRowPiece::Glyph(*glyph),
            x,
            width: glyph.width(),
        });
        x += glyph.width();
    }
    let mut end = right;
    for figure in figures.iter().rev() {
        let advance = width(figure);
        end -= advance;
        placed.push(ChatRowPlaced {
            piece: ChatRowPiece::Text {
                text: figure.clone(),
                color: figure_color,
            },
            x: end,
            width: advance,
        });
        end -= CHAT_FIGURE_GAP;
    }
    placed
}

pub(crate) fn render_chat_row_strip(
    canvas: &mut Canvas<'_>,
    font: &Font,
    row_top: i32,
    background: Color,
    placed: &[ChatRowPlaced],
) {
    let theme = mutator_theme();
    let size = theme.text(theme.typography().sidebar.chat_row_line);
    for piece in placed {
        match &piece.piece {
            ChatRowPiece::Text { text, color } => draw_text(
                canvas,
                font,
                piece.x,
                row_top + CHAT_ROW_LINE_BASELINE,
                text,
                size,
                *color,
            ),
            ChatRowPiece::Glyph(glyph) => glyph.paint(canvas, piece.x, row_top, background),
        }
    }
}

/// Renders curved glyphs in a square box using signed-distance unions of strokes and discs so edges
/// stay smooth at every display scale.
fn paint_curved_glyph(canvas: &mut Canvas<'_>, glyph: ChatGlyph, x: i32, top: i32, color: Color) {
    let size = chat_glyph_size();
    // The glyphs are designed on a twelve-pixel square; a larger appearance
    // scales the design rather than its strokes alone.
    let unit = size as f32 / 12.0;
    let (left, upper) = (x as f32, top as f32);
    let at = |px: f32, py: f32| (left + px * unit, upper + py * unit);
    let stroke = unit;
    let area = Area {
        x,
        y: top,
        width: size,
        height: size,
    };
    let kind = match glyph {
        ChatGlyph::HighPriority => 1.0,
        ChatGlyph::SideQueue => 2.0,
        ChatGlyph::Coordinator => 3.0,
        ChatGlyph::TakenOver => 4.0,
        ChatGlyph::AutoMerge => 5.0,
        ChatGlyph::Quarantine => 6.0,
        ChatGlyph::WindowControl { .. } => 7.0,
        _ => 0.0,
    };
    let segment = move |px: f32, py: f32, from: (f32, f32), to: (f32, f32)| {
        segment_distance(px, py, at(from.0, from.1), at(to.0, to.1), stroke)
    };
    let disc = move |px: f32, py: f32, center: (f32, f32), radius: f32| {
        let (cx, cy) = at(center.0, center.1);
        circle_distance(px, py, cx, cy, radius * unit)
    };
    let distance = move |px: f32, py: f32| -> f32 {
        match glyph {
            ChatGlyph::HighPriority => [
                segment(px, py, (2.0, 6.0), (6.0, 2.0)),
                segment(px, py, (6.0, 2.0), (10.0, 6.0)),
                segment(px, py, (2.0, 10.5), (6.0, 6.5)),
                segment(px, py, (6.0, 6.5), (10.0, 10.5)),
            ]
            .into_iter()
            .fold(f32::INFINITY, f32::min),
            ChatGlyph::SideQueue => {
                let (wave_left, _) = at(1.0, 0.0);
                let (wave_right, _) = at(11.0, 0.0);
                [3.5, 8.5]
                    .into_iter()
                    .map(|middle| {
                        wave_distance(
                            px,
                            py,
                            (wave_left, wave_right),
                            upper + middle * unit,
                            1.6 * unit,
                            7.0 * unit,
                            stroke,
                        )
                    })
                    .fold(f32::INFINITY, f32::min)
            }
            ChatGlyph::Coordinator => [
                disc(px, py, (6.0, 2.6), 2.4),
                disc(px, py, (2.4, 9.6), 2.4),
                disc(px, py, (9.6, 9.6), 2.4),
                segment(px, py, (6.0, 2.6), (6.0, 6.0)),
                segment(px, py, (2.4, 6.0), (9.6, 6.0)),
                segment(px, py, (2.4, 6.0), (2.4, 9.6)),
                segment(px, py, (9.6, 6.0), (9.6, 9.6)),
            ]
            .into_iter()
            .fold(f32::INFINITY, f32::min),
            ChatGlyph::TakenOver => {
                let head = disc(px, py, (6.0, 3.2), 2.8);
                let (cx, cy) = at(6.0, 11.0);
                let shoulders =
                    crate::rounded_box_distance(px, py, cx, cy, 5.0 * unit, 4.0 * unit, 4.0 * unit)
                        .max(py - (upper + 12.0 * unit));
                head.min(shoulders)
            }
            ChatGlyph::AutoMerge => [
                segment(px, py, (2.0, 1.5), (6.0, 6.0)),
                segment(px, py, (10.0, 1.5), (6.0, 6.0)),
                segment(px, py, (6.0, 6.0), (6.0, 9.0)),
                triangle_distance(px, py, [at(2.8, 8.0), at(9.2, 8.0), at(6.0, 11.8)]),
            ]
            .into_iter()
            .fold(f32::INFINITY, f32::min),
            ChatGlyph::Quarantine => {
                let (cx, cy) = at(6.0, 4.0);
                let shoulder =
                    crate::rounded_box_distance(px, py, cx, cy, 4.6 * unit, 3.0 * unit, 1.2 * unit);
                let point = triangle_distance(px, py, [at(1.4, 5.5), at(10.6, 5.5), at(6.0, 11.6)]);
                shoulder.min(point)
            }
            ChatGlyph::WindowControl { .. } => disc(px, py, (6.0, 6.0), 4.5),
            _ => f32::INFINITY,
        }
    };
    blend_shape(
        canvas,
        area,
        i32::MIN,
        i32::MAX,
        color,
        &[left, upper, unit, kind],
        distance,
    );
}

fn wave_distance(
    x: f32,
    y: f32,
    span: (f32, f32),
    middle: f32,
    amplitude: f32,
    wavelength: f32,
    half_thickness: f32,
) -> f32 {
    let phase = std::f32::consts::TAU / wavelength;
    let height = |at: f32| middle - amplitude * ((at - span.0) * phase).sin();
    if x < span.0 || x > span.1 {
        let end = if x < span.0 { span.0 } else { span.1 };
        return (x - end).hypot(y - height(end)) - half_thickness;
    }
    let slope = -amplitude * phase * ((x - span.0) * phase).cos();
    (y - height(x)).abs() / slope.hypot(1.0) - half_thickness
}

/// Paints the VM lab monitor icon from rectangles rather than a font glyph so its shape stays
/// consistent across fonts and display scales.
pub(crate) fn render_chat_vm_access_icon(
    canvas: &mut Canvas<'_>,
    left: i32,
    top: i32,
    background: Color,
) {
    let theme = mutator_theme();
    let spacing = &theme.spacing().sidebar;
    let screen_width = theme.metric(spacing.chat_vm_access_icon_screen_width);
    let screen_height = theme.metric(spacing.chat_vm_access_icon_screen_height);
    let color = theme.color(theme.palette().sidebar.chat_vm_access_icon);
    fill_rect(canvas, left, top, screen_width, screen_height, color);
    fill_rect(
        canvas,
        left + 2,
        top + 2,
        screen_width - 4,
        screen_height - 4,
        background,
    );
    let center = left + screen_width / 2;
    fill_rect(canvas, center - 1, top + screen_height, 2, 2, color);
    fill_rect(canvas, center - 4, top + screen_height + 2, 8, 1, color);
}

/// Flake Gate row state: color distinguishes an active gate (violet) from an owed Flake Gate
/// (warning), and an active Flake Gate adds a test-progress bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlakeGateMark {
    Running { tests_done: u32, tests_total: u32 },
    Required,
}

/// Returns the row's Flake Gate mark, letting an active run outrank an owed requirement since the
/// run is actively resolving it.
pub(crate) fn chat_flake_gate_mark(entry: &ChatEntry) -> Option<FlakeGateMark> {
    if let Some(run) = entry.live_flake_gate_run() {
        return Some(FlakeGateMark::Running {
            tests_done: run.tests_done,
            tests_total: run.tests_total,
        });
    }
    entry
        .flake_gate_is_required()
        .then_some(FlakeGateMark::Required)
}

pub(crate) fn render_chat_flake_gate_icon(
    canvas: &mut Canvas<'_>,
    left: i32,
    top: i32,
    mark: FlakeGateMark,
) {
    let color = match mark {
        FlakeGateMark::Running { .. } => chat_gate_running_icon_color(),
        FlakeGateMark::Required => flake_gate_required_color(),
    };
    render_chat_gate_icon(canvas, left, top, color);
    let FlakeGateMark::Running {
        tests_done,
        tests_total,
    } = mark
    else {
        return;
    };
    // A run with no tests in it is a run this window cannot draw progress
    // for. The portcullis above already says one is going on.
    if tests_total == 0 {
        return;
    }
    let theme = mutator_theme();
    let spacing = &theme.spacing().sidebar;
    let width = theme.metric(spacing.chat_gate_running_icon_width);
    let rail_height = theme.metric(spacing.chat_gate_running_icon_rail_height);
    let bar_height = theme.metric(spacing.chat_gate_running_icon_bar_height);
    let bar = top + rail_height * 2 + bar_height + 1;
    // The unfilled track is lightened row background rather than dimmed mark
    // colour, so an empty bar reads as a track and never as a fifth state.
    fill_rect(
        canvas,
        left,
        bar,
        width,
        rail_height,
        theme.color(theme.palette().sidebar.flake_gate_track),
    );
    let done = i64::from(tests_done.min(tests_total));
    let filled = i32::try_from(i64::from(width) * done / i64::from(tests_total)).unwrap_or(width);
    if filled > 0 {
        fill_rect(canvas, left, bar, filled, rail_height, color);
    }
}

/// Paints the authoritative-gate portcullis from rectangles rather than a font glyph so it stays
/// crisp across fonts and display scales.
pub(crate) fn render_chat_gate_running_icon(canvas: &mut Canvas<'_>, left: i32, top: i32) {
    render_chat_gate_icon(canvas, left, top, chat_gate_running_icon_color());
}

fn render_chat_gate_icon(canvas: &mut Canvas<'_>, left: i32, top: i32, color: Color) {
    let theme = mutator_theme();
    let spacing = &theme.spacing().sidebar;
    let width = theme.metric(spacing.chat_gate_running_icon_width);
    let rail_height = theme.metric(spacing.chat_gate_running_icon_rail_height);
    let bar_width = theme.metric(spacing.chat_gate_running_icon_bar_width);
    let bar_height = theme.metric(spacing.chat_gate_running_icon_bar_height);
    fill_rect(canvas, left, top, width, rail_height, color);
    fill_rect(canvas, left, top + 4, width, rail_height, color);
    for offset in [1, 6, 11] {
        fill_rect(
            canvas,
            left + offset,
            top + rail_height,
            bar_width,
            bar_height,
            color,
        );
        fill_rect(
            canvas,
            left + offset + 1,
            top + rail_height + bar_height,
            1,
            1,
            color,
        );
    }
}

/// Paints the finished-task flag in the portcullis box: filled once all work has landed, outlined
/// until then.
pub(crate) fn render_chat_done_icon(canvas: &mut Canvas<'_>, left: i32, top: i32, landed: bool) {
    let theme = mutator_theme();
    let spacing = &theme.spacing().sidebar;
    let pole = theme.metric(spacing.chat_gate_running_icon_bar_width);
    let cloth_height = theme.metric(spacing.chat_gate_running_icon_bar_height);
    let height = theme.metric(spacing.chat_gate_running_icon_rail_height) + cloth_height + 1;
    let color = canon_color();
    fill_rect(canvas, left + 1, top, pole, height, color);
    let cloth_left = left + 1 + pole + 1;
    let cloth_width = left + theme.metric(spacing.chat_gate_running_icon_width) - 1 - cloth_left;
    if landed {
        fill_rect(canvas, cloth_left, top, cloth_width, cloth_height, color);
        return;
    }
    for (x, y, width, height) in [
        (cloth_left, top, cloth_width, 1),
        (cloth_left, top + cloth_height - 1, cloth_width, 1),
        (cloth_left + cloth_width - 1, top, 1, cloth_height),
    ] {
        fill_rect(canvas, x, y, width, height, color);
    }
}

pub(crate) fn render_chat_focused_command_icon(canvas: &mut Canvas<'_>, left: i32, top: i32) {
    let theme = mutator_theme();
    let spacing = &theme.spacing().sidebar;
    let stroke = theme.metric(spacing.chat_gate_running_icon_bar_width);
    let height = theme.metric(spacing.chat_gate_running_icon_rail_height)
        + theme.metric(spacing.chat_gate_running_icon_bar_height)
        + 1;
    let color = gate_running_accent_color();
    for row in 0..height {
        let step = row.min(height - 1 - row);
        fill_rect(canvas, left + step, top + row, stroke, 1, color);
    }
    let cursor_left = left + height / 2 + stroke + 1;
    fill_rect(
        canvas,
        cursor_left,
        top + height - stroke,
        left + theme.metric(spacing.chat_gate_running_icon_width) - cursor_left,
        stroke,
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    const ALL: [ChatGlyph; 13] = [
        ChatGlyph::HighPriority,
        ChatGlyph::SideQueue,
        ChatGlyph::Coordinator,
        ChatGlyph::TakenOver,
        ChatGlyph::AutoMerge,
        ChatGlyph::Gate,
        ChatGlyph::FlakeGate {
            tests_done: 3,
            tests_total: 7,
        },
        ChatGlyph::FlakeGateOwed,
        ChatGlyph::FocusedCommand,
        ChatGlyph::Done { landed: true },
        ChatGlyph::Done { landed: false },
        ChatGlyph::VmLab,
        ChatGlyph::WindowControl { tint: 2 },
    ];

    /// The pixels a glyph leaves in its own colour, each relative to the
    /// glyph box's top left corner.
    type Ink = Vec<(i32, i32)>;

    fn painted(glyph: ChatGlyph) -> Ink {
        let (width, height) = (40_i32, chat_row_height());
        let mut pixels = vec![0_u8; usize::try_from(width * height * 4).unwrap()];
        let background = themed(|palette| palette.sidebar.row_fill);
        {
            let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
            fill(&mut canvas, background);
            glyph.paint(&mut canvas, 10, 0, background);
        }
        let color = glyph.color();
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(index, pixel)| {
                let index = i32::try_from(index).unwrap();
                (*pixel == [color.2, color.1, color.0, 255])
                    .then_some((index % width - 10, index / width))
            })
            .collect()
    }

    #[test]
    fn every_glyph_paints_solid_ink_inside_its_own_box_on_the_second_line() {
        for glyph in ALL {
            let ink = painted(glyph);
            assert!(
                ink.len() >= 12,
                "{glyph:?} must leave solid ink in its own colour, not only blended edges: {ink:?}"
            );
            for &(x, y) in &ink {
                assert!(
                    (0..glyph.width()).contains(&x),
                    "{glyph:?} paints outside its width at x={x}"
                );
                assert!(
                    y >= CHAT_GLYPH_TOP && y < CHAT_GLYPH_TOP + chat_glyph_size() + 2,
                    "{glyph:?} paints outside the second line's band at y={y}"
                );
            }
        }
    }

    #[test]
    fn no_two_glyphs_look_alike() {
        let shapes: Vec<(ChatGlyph, Color, Ink)> = ALL
            .into_iter()
            .map(|glyph| (glyph, glyph.color(), painted(glyph)))
            .collect();
        for (at, (glyph, color, ink)) in shapes.iter().enumerate() {
            for (other, other_color, other_ink) in &shapes[at + 1..] {
                assert!(
                    color != other_color || ink != other_ink,
                    "{glyph:?} and {other:?} are the same picture"
                );
            }
        }
        // Colour alone tells the facts a chat keeps apart; the gate marks
        // share the violet of live work and differ in shape and bar.
        for (at, left) in ALL[..5].iter().enumerate() {
            for right in &ALL[at + 1..5] {
                assert_ne!(left.color(), right.color(), "{left:?} and {right:?}");
            }
        }
    }

    #[test]
    fn the_done_flag_keeps_to_the_gate_slot_and_fills_once_its_work_has_landed() {
        let ink = |landed: bool| -> Ink {
            let (width, height) = (40_i32, chat_row_height());
            let mut pixels = vec![0_u8; usize::try_from(width * height * 4).unwrap()];
            let background = Color(30, 33, 42);
            {
                let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
                fill(&mut canvas, background);
                render_chat_gate_mark(&mut canvas, 0, 0, ChatGlyph::Done { landed });
            }
            let color = canon_color();
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter_map(|(index, pixel)| {
                    let index = i32::try_from(index).unwrap();
                    (*pixel == [color.2, color.1, color.0, 255])
                        .then_some((index % width, index / width))
                })
                .collect()
        };
        let (filled, hollow) = (ink(true), ink(false));
        for (x, y) in filled.iter().chain(&hollow) {
            assert!(
                (CHAT_GATE_MARK_LEFT..CHAT_GATE_MARK_LEFT + chat_gate_running_icon_width())
                    .contains(x)
                    && (CHAT_GATE_MARK_TOP..CHAT_GATE_MARK_TOP + 8).contains(y),
                "the flag stays in the box the portcullis fills: ({x}, {y})"
            );
        }
        assert!(
            hollow.iter().all(|pixel| filled.contains(pixel)) && hollow.len() < filled.len(),
            "the hollow flag is the filled one's outline"
        );
        assert_ne!(canon_color(), chat_gate_running_icon_color());
    }

    #[test]
    fn a_running_flake_gate_shows_how_far_it_has_got() {
        let bar = |done: u32| {
            painted(ChatGlyph::FlakeGate {
                tests_done: done,
                tests_total: 4,
            })
            .len()
        };
        assert!(
            bar(0) < bar(2) && bar(2) < bar(4),
            "the bar fills as tests pass"
        );
        assert_eq!(
            bar(0),
            painted(ChatGlyph::Gate).len(),
            "an empty bar is only the track, never the gate's colour"
        );
    }

    #[test]
    fn compact_figures_are_short_and_never_round_a_cost_away() {
        assert_eq!(storage_bytes_compact_label(0), "0B");
        assert_eq!(storage_bytes_compact_label(640_000_000), "610M");
        assert_eq!(storage_bytes_compact_label(2_300_000_000), "2.1G");
        assert_eq!(storage_bytes_compact_label(21_400_000_000), "20G");
        assert_eq!(storage_bytes_compact_label(3 * (1 << 40)), "3.0T");
        let spend = |usd: f64| {
            ChatSpend {
                claude_usd: usd,
                codex_usd: BTreeMap::new(),
            }
            .compact_label()
        };
        assert_eq!(spend(0.0), None, "nothing reported shows no figure");
        assert_eq!(spend(0.004).as_deref(), Some("<1¢"));
        assert_eq!(spend(0.40).as_deref(), Some("40¢"));
        assert_eq!(spend(3.10).as_deref(), Some("$3.1"));
        assert_eq!(spend(12.48).as_deref(), Some("$12"));
        assert_eq!(spend(1_234.0).as_deref(), Some("$1.2k"));
    }

    #[test]
    fn the_line_gives_way_figures_first_then_the_model_then_glyphs() {
        let font = test_font();
        let glyphs = [
            ChatGlyph::SideQueue,
            ChatGlyph::Coordinator,
            ChatGlyph::AutoMerge,
            ChatGlyph::VmLab,
        ];
        let figures = ["20G".to_owned(), "$12".to_owned()];
        let model = ("Opus 5.5", Color(1, 2, 3));
        let layout = |right: i32| chat_row_strip(&font, 0, right, model, &glyphs, &figures);
        let texts = |placed: &[ChatRowPlaced]| -> Vec<String> {
            placed
                .iter()
                .filter_map(|piece| piece.text().map(str::to_owned))
                .collect()
        };
        let glyph_count = |placed: &[ChatRowPlaced]| {
            placed
                .iter()
                .filter(|piece| piece.glyph().is_some())
                .count()
        };
        for right in 0..400 {
            let placed = layout(right);
            for (at, piece) in placed.iter().enumerate() {
                assert!(
                    piece.x >= 0 && piece.end() <= right,
                    "{piece:?} leaves the line at {right}"
                );
                for other in &placed[at + 1..] {
                    assert!(
                        piece.end() <= other.x || other.end() <= piece.x,
                        "{piece:?} runs into {other:?} at {right}"
                    );
                }
            }
        }
        let wide = layout(400);
        assert_eq!(texts(&wide), ["Opus 5.5", "$12", "20G"]);
        assert_eq!(glyph_count(&wide), 4);
        let everything = (0..400)
            .find(|&right| texts(&layout(right)).len() == 3)
            .expect("some width holds everything");
        // Room for everything but the storage figure: the cost stays, in
        // the corner it has always had.
        let placed = layout(everything - 1);
        assert_eq!(texts(&placed), ["Opus 5.5", "$12"]);
        assert_eq!(
            placed.iter().map(ChatRowPlaced::end).max(),
            Some(everything - 1),
            "cost keeps the corner"
        );
        let glyphs_alone: i32 = glyphs
            .iter()
            .map(|glyph| glyph.width() + CHAT_GLYPH_GAP)
            .sum();
        let placed = layout(glyphs_alone + 20);
        assert_eq!(glyph_count(&placed), 4);
        assert!(texts(&placed)[0].ends_with('…'), "{placed:?}");
        let placed = layout(chat_glyph_size() * 2 + CHAT_GLYPH_GAP * 2);
        assert_eq!(
            placed
                .iter()
                .filter_map(ChatRowPlaced::glyph)
                .collect::<Vec<_>>(),
            glyphs[..2]
        );
    }
}

use super::{style::*, support::*};
use crate::ui::skins::{self, looks};
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use seeddesk_ui::appearance::skin::State;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FindControl {
    Previous,
    Next,
    Close,
}

impl FindControl {
    /// Outermost last; dropped in this order when too narrow.
    pub(crate) const ALL: [FindControl; 3] =
        [FindControl::Previous, FindControl::Next, FindControl::Close];

    pub(crate) fn label(self) -> &'static str {
        panel_text(match self {
            Self::Previous => "find.previous",
            Self::Next => "find.next",
            Self::Close => "find.close",
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct FindView<'a> {
    pub(crate) find: &'a TranscriptFind,
    pub(crate) hovered: Option<FindControl>,
    /// The blink phase the query field's caret is drawn in. The message field
    /// below keeps its draft but not its caret for as long as this bar holds
    /// the keyboard, so exactly one field in the window is ever writing.
    pub(crate) caret_visible: bool,
}

/// Find bar layout rectangles; narrow windows drop controls outside-in (Done, step buttons,
/// counter) to keep the query field at least FIND_FIELD_MIN_WIDTH.
pub(crate) struct FindBarLayout {
    pub(crate) bar: Area,
    pub(crate) field: Area,
    pub(crate) counter: Option<Area>,
    pub(crate) previous: Option<Area>,
    pub(crate) next: Option<Area>,
    pub(crate) close: Option<Area>,
}

impl FindBarLayout {
    pub(crate) fn control(&self, control: FindControl) -> Option<Area> {
        match control {
            FindControl::Previous => self.previous,
            FindControl::Next => self.next,
            FindControl::Close => self.close,
        }
    }

    pub(crate) fn control_at(&self, position: (f64, f64)) -> Option<FindControl> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        FindControl::ALL.into_iter().find(|control| {
            self.control(*control)
                .is_some_and(|area| area.contains(x, y))
        })
    }
}

pub(crate) fn find_bar_layout(sidebar: i32, width: i32, content_top: i32) -> FindBarLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let bar_height = theme.metric(spacing.find_bar_height);
    let control_height = theme.metric(spacing.find_control_height);
    // The bar stops where the conversation's own scrollbar margin starts, so
    // it ends on the same column every message below it does.
    let right_edge = width
        .saturating_sub(scrollbar_width() + SCROLLBAR_TRANSCRIPT_MARGIN)
        .max(sidebar);
    let bar = Area {
        x: sidebar + FIND_BAR_INSET,
        y: content_top + FIND_BAR_TOP_GAP,
        // Clamp minimum width to FIND_BAR_INSET * 2 + 1 so narrow windows never produce a
        // negative-width bar for downstream measurements.
        width: right_edge
            .saturating_sub(sidebar + FIND_BAR_INSET * 2)
            .max(FIND_BAR_INSET * 2 + 1),
        height: bar_height,
    };
    let control_y = bar.y + (bar_height - control_height) / 2;
    let field_left = bar.x + FIND_BAR_INSET;
    let mut right = bar.x.saturating_add(bar.width) - FIND_BAR_INSET;
    let mut place = |wanted: i32| {
        let least = field_left + FIND_FIELD_MIN_WIDTH + FIND_BAR_GAP + wanted;
        (right >= least).then(|| {
            right -= wanted + FIND_BAR_GAP;
            Area {
                x: right + FIND_BAR_GAP,
                y: control_y,
                width: wanted,
                height: control_height,
            }
        })
    };
    let close = place(theme.metric(spacing.find_close_width));
    let button_width = theme.metric(spacing.find_button_width);
    let next = place(button_width);
    let previous = place(button_width);
    let counter = place(theme.metric(spacing.find_counter_width));
    FindBarLayout {
        bar,
        field: Area {
            x: field_left,
            y: control_y,
            width: right
                .saturating_sub(field_left)
                .clamp(1, theme.metric(spacing.find_field_width)),
            height: control_height,
        },
        counter,
        previous,
        next,
        close,
    }
}

pub(crate) fn find_counter_label(find: &TranscriptFind) -> String {
    if find.query.text().is_empty() {
        return String::new();
    }
    let Some(current) = find.current() else {
        return panel_text("find.none").to_owned();
    };
    panel_format(
        if find.truncated {
            "find.position_more"
        } else {
            "find.position"
        },
        &[
            ("current", &(current + 1).to_string()),
            ("total", &find.matches.len().to_string()),
        ],
    )
}

pub(crate) fn draw_find_bar(
    canvas: &mut Canvas<'_>,
    font: &Font,
    layout: &FindBarLayout,
    find: &TranscriptFind,
    caret_visible: bool,
    hovered: Option<FindControl>,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let bar_radius = theme.shape().transcript.find_bar;
    let text_size = theme.text(theme.typography().transcript.find_bar);
    let baseline_drop = theme.metric(theme.spacing().transcript.find_baseline_drop);
    rounded_rect(
        canvas,
        layout.bar.x,
        layout.bar.y,
        layout.bar.width,
        layout.bar.height,
        bar_radius,
        theme.color(palette.transcript.find_bar_edge),
    );
    rounded_rect(
        canvas,
        layout.bar.x + 1,
        layout.bar.y + 1,
        layout.bar.width - 2,
        layout.bar.height - 2,
        bar_radius - 1,
        theme.color(palette.transcript.find_bar),
    );
    skins::on(canvas).field(
        layout.field,
        &looks::transcript::find_field(theme.color(palette.field.fill)),
        State::REST,
    );
    let text_left = layout.field.x + FIND_FIELD_TEXT_INSET;
    let text_room = (layout.field.width - FIND_FIELD_TEXT_INSET * 2).max(1);
    let baseline = layout.field.y + layout.field.height / 2 + baseline_drop;
    let text = find.query.text();
    if text.is_empty() {
        draw_text(
            canvas,
            font,
            text_left,
            baseline,
            &fit_text_prefix(font, panel_text("find.placeholder"), text_room, text_size),
            text_size,
            theme.color(palette.transcript.find_placeholder),
        );
    }
    crate::ui::paint::text_layout::paint_editor(
        canvas,
        font,
        &find.query,
        Area {
            x: text_left,
            y: layout.field.y + 3,
            width: text_room.max(1),
            height: layout.field.height - 6,
        },
        baseline,
        text_size,
        theme.color(palette.field.text),
        caret_visible,
    );
    if let Some(area) = layout.counter {
        let label = find_counter_label(find);
        if !label.is_empty() {
            draw_text(
                canvas,
                font,
                area.x,
                area.y + area.height / 2 + baseline_drop,
                &fit_text_prefix(font, &label, area.width, text_size),
                text_size,
                theme.color(if find.matches.is_empty() {
                    palette.transcript.find_no_match
                } else {
                    palette.transcript.find_counter
                }),
            );
        }
    }
    let button_text_color = theme.color(palette.button.on_plain);
    for control in FindControl::ALL {
        let Some(area) = layout.control(control) else {
            continue;
        };
        let is_hovered = hovered == Some(control);
        skins::on(canvas).button(
            area,
            &looks::transcript::find_button(theme.color(if is_hovered {
                palette.transcript.find_button_hover
            } else {
                palette.button.plain
            })),
            State::REST.hovered(is_hovered),
        );
        draw_centered_text(
            canvas,
            font,
            area.x + area.width / 2,
            area.y + area.height / 2 + baseline_drop,
            &fit_text_prefix(font, control.label(), area.width - 8, text_size),
            text_size,
            button_text_color,
        );
    }
}

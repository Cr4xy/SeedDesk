//! Reads theme metrics and colors live per frame (never cached) so preference changes apply to the
//! next frame, and scales sizes with text size to avoid label clipping and hit-target mismatches.
//! Only selection/focus/active-control colors follow the accent; other surfaces stay fixed dark,
//! and per-form overrides live in `Style`.
use crate::shared::controls::{ButtonStyle, FieldStyle, Look};
use seeddesk_ui::appearance::{metric, text_pixels};

pub fn initial_width() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_initial_width
    }))
}
pub fn initial_height() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_initial_height
    }))
}
pub fn minimum_width() -> u32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_minimum_width
    }))
    .max(1) as u32
}
pub fn minimum_height() -> u32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_minimum_height
    }))
    .max(1) as u32
}
pub const WHEEL_ROWS: usize = 3;
pub fn row_height() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_row_height
    }))
}

pub fn title_pixels() -> f32 {
    text_pixels(seeddesk_ui::appearance::theme::with(|t| {
        t.typography.forms.window_title_pixels
    }))
}
pub fn heading_pixels() -> f32 {
    text_pixels(seeddesk_ui::appearance::theme::with(|t| {
        t.typography.forms.window_heading_pixels
    }))
}
pub fn group_heading_pixels() -> f32 {
    text_pixels(seeddesk_ui::appearance::theme::with(|t| {
        t.typography.forms.window_group_heading_pixels
    }))
}
pub fn body_pixels() -> f32 {
    text_pixels(seeddesk_ui::appearance::theme::with(|t| {
        t.typography.forms.window_body_pixels
    }))
}
pub fn line_height() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_line_height
    }))
}
pub fn title_height() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_title_height
    }))
}
pub fn row_padding() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_row_padding
    }))
}
pub fn row_gap() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_row_gap
    }))
}
pub fn text_row_extra() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_text_row_extra
    }))
}
pub fn heading_row_extra() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_heading_row_extra
    }))
}
pub fn group_heading_row_extra() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_group_heading_row_extra
    }))
}
pub fn group_heading_line_height() -> i32 {
    let line = line_height();
    let grown = (f64::from(line) * f64::from(group_heading_pixels()) / f64::from(body_pixels()))
        .round() as i32;
    grown.max(line)
}
pub fn button_row_extra() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_button_row_extra
    }))
}
pub fn field_row_extra() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_field_row_extra
    }))
}
pub fn button_label_inset() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_button_label_inset
    }))
}
pub fn radio_size() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_radio_size
    }))
}
pub fn choice_inset() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_choice_inset
    }))
}
/// Editable field box, caret, and selection metrics; the caret stays a fixed hairline width
/// regardless of text size, while its height matches a line.
pub fn field_height() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_field_height
    }))
}
pub fn field_gap() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_field_gap
    }))
}
pub fn track_inset() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_track_inset
    }))
}
/// The narrowest scrollbar a pointer takes hold of comfortably, unscaled.
pub const TRACK_WIDTH: i32 = 8;
pub fn track_width() -> i32 {
    metric(
        seeddesk_ui::appearance::theme::with(|t| t.spacing.forms.window_track_width)
            .max(TRACK_WIDTH),
    )
}
/// Room kept between the rows and the scrollbar.
pub fn track_gap() -> i32 {
    metric(4)
}
/// The widest the column of rows grows, so that a line stays readable and a control near its
/// label on a wide window.
pub fn content_maximum_width() -> i32 {
    metric(740)
}
pub fn button_minimum_width() -> i32 {
    metric(140)
}
/// A number, its unit and its arrows, side by side.
pub fn number_width() -> i32 {
    metric(220)
}
/// How far one notch of a wheel scrolls the form: three lines of text.
pub fn wheel_notch() -> i32 {
    WHEEL_ROWS as i32 * line_height()
}
pub fn notice_padding() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_notice_padding
    }))
}
pub fn notice_inset() -> i32 {
    metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.forms.window_notice_inset
    }))
}

#[derive(Clone, Copy, Debug)]
pub struct Style {
    /// True for standalone titled windows; false when embedded as a page whose parent window draws
    /// the heading.
    pub titled: bool,
    /// Unscaled base side margin before text-size scaling (`side_margin()`).
    pub margin: i32,
    /// Unscaled base corner radius for notices only (`0` for square); buttons, options, and fields
    /// use the shared window theme radii.
    pub radius: i32,
    /// Unscaled width of the scrollbar; `None` takes the form's own ([`track_width`]).
    pub track: Option<i32>,
    /// Evaluated on every draw rather than cached as a `Palette` so accent color changes take
    /// effect immediately.
    pub palette: fn() -> Palette,
}

impl Style {
    pub fn window() -> Self {
        Self {
            margin: seeddesk_ui::appearance::theme::with(|t| t.spacing.forms.window_margin),
            radius: seeddesk_ui::appearance::theme::with(|t| t.shape.forms.window_radius),
            ..Self::WINDOW
        }
    }

    pub const WINDOW: Self = Self {
        titled: true,
        margin: seeddesk_ui::appearance::theme::forms::FormSpacing::ORIGINAL.window_margin,
        radius: seeddesk_ui::appearance::theme::forms::FormShape::ORIGINAL.window_radius,
        track: None,
        palette: window_palette,
    };

    pub fn side_margin(self) -> i32 {
        metric(self.margin)
    }

    pub fn content_top(self) -> i32 {
        if self.titled {
            metric(seeddesk_ui::appearance::theme::with(|t| {
                t.spacing.forms.window_content_top
            }))
        } else {
            metric(seeddesk_ui::appearance::theme::with(|t| {
                t.spacing.forms.window_content_top_14
            }))
        }
    }

    /// How far the notice's corners are rounded off.
    pub fn corner(self) -> i32 {
        metric(self.radius)
    }

    pub fn track_width(self) -> i32 {
        self.track
            .map_or_else(track_width, |width| metric(width.max(TRACK_WIDTH)))
    }

    /// The scrollbar thumb's corners: the shared scrollbar's on a form whose
    /// notices are round, none on a square one.
    pub fn track_corner(self) -> i32 {
        if self.radius > 0 {
            crate::shared::scrollbar::Look::standard().radius
        } else {
            0
        }
    }

    /// What **Point at...** calls the form as a whole.
    pub const fn role(self) -> &'static str {
        if self.titled {
            "window"
        } else {
            "form"
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub background: u32,
    pub text: u32,
    pub muted: u32,
    pub heading: u32,
    /// Style for button and option rows; the form overrides text rendering to use its own size,
    /// left-aligned and wrapped.
    pub button: ButtonStyle,
    /// Style for field row boxes; the form renders field text at its own size.
    pub field: FieldStyle,
    pub chosen: u32,
    pub track: u32,
    pub thumb: u32,
    /// Error notice background and text colors; intentionally fixed (never follows the accent
    /// color) so failure state keeps its meaning.
    pub notice: u32,
    pub notice_text: u32,
    pub warning_edge: u32,
}

fn window_palette() -> Palette {
    Palette {
        background: seeddesk_ui::appearance::theme::with(|t| {
            t.palette.forms.window_background.argb()
        }),
        text: seeddesk_ui::appearance::theme::with(|t| t.palette.forms.window_text.argb()),
        muted: seeddesk_ui::appearance::theme::with(|t| t.palette.forms.window_muted.argb()),
        heading: seeddesk_ui::appearance::theme::with(|t| t.palette.forms.window_heading.argb()),
        button: ButtonStyle::standard(Look::Plain),
        field: FieldStyle::standard(),
        chosen: seeddesk_ui::appearance::theme::with(|t| t.palette.forms.window_chosen.argb()),
        track: seeddesk_ui::appearance::theme::with(|t| t.palette.forms.window_track.argb()),
        thumb: seeddesk_ui::appearance::theme::with(|t| t.palette.forms.window_thumb.argb()),
        notice: seeddesk_ui::appearance::theme::with(|t| t.palette.forms.window_notice.argb()),
        notice_text: seeddesk_ui::appearance::theme::with(|t| {
            t.palette.forms.window_notice_text.argb()
        }),
        warning_edge: seeddesk_ui::appearance::theme::with(|t| {
            t.palette.widgets.shared_text_error.argb()
        }),
    }
}

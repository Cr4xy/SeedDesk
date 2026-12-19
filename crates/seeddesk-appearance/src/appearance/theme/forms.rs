//! Theme roles for forms, including each surface's distinct Original values.

use super::super::Role;
use super::readability::{Pair, Status};
use super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormPalette {
    pub window_chosen: Color,
    pub window_background: Color,
    pub window_text: Color,
    pub window_muted: Color,
    pub window_heading: Color,
    pub window_track: Color,
    pub window_thumb: Color,
    pub window_notice: Color,
    pub window_notice_text: Color,
}

impl FormPalette {
    pub const ORIGINAL: Self = Self {
        window_chosen: Color::from_argb(0xff5d8ff0),
        window_background: Color::from_argb(0xff16191f),
        window_text: Color::from_argb(0xffe8ecf4),
        window_muted: Color::from_argb(0xffa9b3c5),
        window_heading: Color::from_argb(0xffe8ecf4),
        window_track: Color::from_argb(0xff303846),
        window_thumb: Color::from_argb(0xff8191ac),
        window_notice: Color::from_argb(0xff35262a),
        window_notice_text: Color::from_argb(0xffffced3),
    };
}

impl Default for FormPalette {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormShape {
    pub window_radius: i32,
}

impl FormShape {
    pub const ORIGINAL: Self = Self { window_radius: 0 };
}

impl Default for FormShape {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormSpacing {
    pub window_initial_width: i32,
    pub window_initial_height: i32,
    pub window_minimum_width: i32,
    pub window_minimum_height: i32,
    pub window_row_height: i32,
    pub window_line_height: i32,
    pub window_title_height: i32,
    pub window_row_padding: i32,
    pub window_row_gap: i32,
    pub window_text_row_extra: i32,
    pub window_heading_row_extra: i32,
    /// What a heading over several sections adds to its words, most of it
    /// above them, so a group stands apart from the one before it. A theme
    /// file written before group headings existed takes Original's.
    #[serde(default = "original_group_heading_row_extra")]
    pub window_group_heading_row_extra: i32,
    pub window_button_row_extra: i32,
    pub window_field_row_extra: i32,
    pub window_button_label_inset: i32,
    pub window_radio_size: i32,
    pub window_choice_inset: i32,
    pub window_field_height: i32,
    pub window_field_gap: i32,
    pub window_track_inset: i32,
    pub window_track_width: i32,
    pub window_notice_padding: i32,
    pub window_notice_inset: i32,
    pub window_content_top: i32,
    pub window_content_top_14: i32,
    pub window_margin: i32,
}

impl FormSpacing {
    pub const ORIGINAL: Self = Self {
        window_initial_width: 780,
        window_initial_height: 700,
        window_minimum_width: 400,
        window_minimum_height: 320,
        window_row_height: 44,
        window_line_height: 24,
        window_title_height: 34,
        window_row_padding: 10,
        window_row_gap: 6,
        window_text_row_extra: 12,
        window_heading_row_extra: 20,
        window_group_heading_row_extra: 34,
        window_button_row_extra: 18,
        window_field_row_extra: 46,
        window_button_label_inset: 9,
        window_radio_size: 16,
        window_choice_inset: 28,
        window_field_height: 38,
        window_field_gap: 2,
        window_track_inset: 12,
        window_track_width: 3,
        window_notice_padding: 6,
        window_notice_inset: 8,
        window_content_top: 52,
        window_content_top_14: 14,
        window_margin: 20,
    };
}

fn original_group_heading_row_extra() -> i32 {
    FormSpacing::ORIGINAL.window_group_heading_row_extra
}

impl Default for FormSpacing {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormTypography {
    pub window_title_pixels: f32,
    pub window_heading_pixels: f32,
    /// A heading over several sections, each under its own heading: larger
    /// than theirs, so the page's outline shows at a glance. A theme file
    /// written before group headings existed takes Original's.
    #[serde(default = "original_group_heading_pixels")]
    pub window_group_heading_pixels: f32,
    pub window_body_pixels: f32,
}

impl FormTypography {
    pub const ORIGINAL: Self = Self {
        window_title_pixels: 22.0,
        window_heading_pixels: 15.0,
        window_group_heading_pixels: 19.0,
        window_body_pixels: 14.0,
    };
}

fn original_group_heading_pixels() -> f32 {
    FormTypography::ORIGINAL.window_group_heading_pixels
}

impl Default for FormTypography {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormElevation {}

impl FormElevation {
    pub const ORIGINAL: Self = Self {};
}

impl Default for FormElevation {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

impl FormPalette {
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.window_chosen = accent.recolor(self.window_chosen, Role::Accent);
    }
}

/// The pairs of this family's colours drawn one on the other, which every
/// shipped theme has to keep readable ([`super::readability`]).
pub(super) const PAIRS: &[Pair] = &[
    Pair::text("forms.window_text", "forms.window_background"),
    Pair::text("forms.window_heading", "forms.window_background"),
    Pair::text("forms.window_muted", "forms.window_background"),
    // An option row: the shared button's words and the ring, with no face at rest.
    Pair::text("widgets.shared_text_strong", "forms.window_background"),
    Pair::inactive("widgets.shared_text_muted", "forms.window_background"),
    Pair::mark("forms.window_chosen", "forms.window_background"),
    Pair::mark("forms.window_chosen", "widgets.shared_field"),
    // The focus edge, and a number field's edge while it holds no number.
    Pair::mark(
        "widgets.shared_field_edge_focused",
        "forms.window_background",
    ),
    Pair::mark("widgets.shared_text_error", "forms.window_background"),
    Pair::text("forms.window_notice_text", "forms.window_notice"),
    Pair::mark("forms.window_thumb", "forms.window_track"),
];

/// This family's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(super) const STATUS: &[Status] = &[];

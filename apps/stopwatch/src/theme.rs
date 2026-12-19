//! Window-specific layout metrics (surface-local logical pixels) and semantic colours (u32 ARGB8888
//! for wl_shm), sharing standard controls/surfaces with seeddesk_app_widgets. Teal = stopwatch;
//! countdown shifts blue -> amber (last minute) -> red (run out).

use seeddesk_app_drawing::canvas::mix;
use seeddesk_app_ui::ButtonPalette;
use seeddesk_app_widgets::controls::{ButtonEdge, ButtonStyle, Look};
use seeddesk_app_widgets::split_pane::Sizes;
use seeddesk_app_widgets::table::TableStyle;
use seeddesk_app_widgets::tabs::{TabStyle, TabWidth};
use seeddesk_app_widgets::theme::RADIUS;
pub use seeddesk_app_widgets::theme::{
    button_height, field_height, heading_text_size, role_background, role_button_disabled,
    role_divider, role_gap, role_radius, role_text, role_text as role_dial_lap, role_text_muted,
    role_text_strong, small_text_size, text_size, GAP,
};
use seeddesk_ui::appearance::{
    self,
    theme::{
        self,
        widgets::{WidgetPalette, WidgetSpacing, WidgetTypography},
        Color,
    },
};

fn palette(pick: impl FnOnce(&WidgetPalette) -> Color) -> u32 {
    theme::with(|t| pick(&t.palette.widgets).argb())
}

fn spacing(pick: impl FnOnce(&WidgetSpacing) -> i32) -> i32 {
    theme::with(|t| pick(&t.spacing.widgets))
}

fn scaled_spacing(pick: impl FnOnce(&WidgetSpacing) -> i32) -> i32 {
    appearance::metric(spacing(pick))
}

fn text_pixels(pick: impl FnOnce(&WidgetTypography) -> f32) -> f32 {
    appearance::text_pixels(theme::with(|t| pick(&t.typography.widgets)))
}

pub const CLOSING_AT_MILLIS: u64 = 60_000;

/// Accent mix fractions for the primary (Enter-key) button; kept below 1.0 so the dial ring remains
/// the brightest element.
pub const PRIMARY_IDLE: f64 = 0.56;
pub const PRIMARY_PRESSED: f64 = 0.44;
pub const PRIMARY_EDGE: f64 = 0.85;

#[must_use]
pub fn primary_button(accent: u32) -> ButtonStyle {
    let ground = palette(|p| p.stopwatch_shade_ground);
    let shade = |part: f64| mix(ground, accent, part);
    ButtonStyle {
        palette: ButtonPalette::new(
            shade(PRIMARY_IDLE),
            shade(PRIMARY_PRESSED),
            role_button_disabled(),
        ),
        edge: ButtonEdge::Outlined {
            radius: RADIUS,
            width: 1,
            colour: shade(PRIMARY_EDGE),
        },
        ..ButtonStyle::standard(Look::Plain)
    }
}

#[must_use]
pub fn chip() -> ButtonStyle {
    ButtonStyle {
        label_size: small_text_size(),
        ..ButtonStyle::standard(Look::Plain)
    }
}

pub fn tab_strip() -> TabStyle {
    TabStyle {
        width: TabWidth::Fixed(tab_width()),
        minimum: tab_width(),
        ..TabStyle::standard()
    }
}

#[must_use]
pub fn laps_table() -> TableStyle {
    TableStyle {
        ground: role_panel(),
        alternate: Some(role_lap_alternate()),
        row_height: lap_row_height(),
        ..TableStyle::standard()
    }
}

pub fn face_size() -> f32 {
    text_pixels(|t| t.app_stopwatch_face_size)
}
/// Minimum dial-digit font height when digits no longer fit the ring (e.g. with hours in front, or
/// in a small window).
pub fn face_minimum_size() -> f32 {
    text_pixels(|t| t.app_stopwatch_face_minimum_size)
}
/// How much of the room inside the ring a line of text may take. The rest is
/// what keeps it clear of a curve that is closing in on it from both sides.
pub const FACE_SHARE: f32 = 0.92;

pub fn tab_height() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_tab_height)
}
pub fn tab_width() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_tab_width)
}
pub fn chime_width() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_chime_width)
}

pub fn dial_thickness() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_dial_thickness)
}
pub const DIAL_MINIMUM: i32 = 120;
pub fn dial_margin() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_dial_margin)
}
pub fn note_height() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_note_height)
}
pub fn tick_length() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_tick_length)
}
pub fn tick_length_strong() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_tick_length_strong)
}
/// How far inside its square the ring itself runs, which is the room the marks
/// round the outside of it stand in.
pub fn dial_inset() -> i32 {
    tick_length_strong() + 5
}
pub const LAP_MARK_TURNS: f64 = 0.008;

pub fn control_height() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_control_height)
}
pub fn control_width() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_control_width)
}
pub fn control_row_height() -> i32 {
    control_height() + GAP * 2
}

/// Bottom panel (laps list / countdown settings) defaults to TAIL_SHARE within [TAIL_MINIMUM,
/// TAIL_MAXIMUM], giving room back in short windows rather than squeezing faces. Once user-dragged,
/// it clamps between TAIL_MINIMUM and leaving FACE_MINIMUM above controls.
pub const TAIL_SHARE: f64 = 0.40;
pub const TAIL_MAXIMUM: i32 = 320;
pub const TAIL_MINIMUM: i32 = 96;
pub const FACE_MINIMUM: i32 = 168;

pub fn laps_sizes() -> Sizes {
    Sizes::share(
        TAIL_SHARE,
        TAIL_MINIMUM,
        TAIL_MAXIMUM,
        TAIL_MINIMUM,
        FACE_MINIMUM + control_row_height(),
    )
}
pub fn lap_row_height() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_lap_row_height)
}
/// Lap-number column width and minimum; it gives up width first before the two time columns shrink
/// below theirs.
pub fn lap_number_width() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_lap_number_width)
}
pub fn lap_number_minimum() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_lap_number_minimum)
}
pub fn lap_time_minimum() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_lap_time_minimum)
}

pub fn field_width() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_field_width)
}
pub fn field_label_width() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_field_label_width)
}
pub fn name_label_width() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_name_label_width)
}
pub fn name_field_width() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_name_field_width)
}
pub fn chip_width() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_chip_width)
}

/// Grid cell dial spacing: keeps tile_margin() clear, dropping ticks and using tighter
/// tile_ring_inset() below ticks_from() where ticks become noise. Lines narrower than LINE_MINIMUM
/// are omitted rather than ellipsized.
pub fn tile_margin() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_tile_margin)
}
pub fn tile_ring_inset() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_tile_ring_inset)
}
pub fn ticks_from() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_ticks_from)
}
pub const LINE_MINIMUM: i32 = 40;
pub fn remove_width() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_remove_width)
}
pub fn remove_height() -> i32 {
    scaled_spacing(|s| s.app_stopwatch_remove_height)
}

/// The size the window asks for, which is what `seeddesk-app.toml` requests.
pub const INITIAL_WIDTH: i32 = 820;
pub const INITIAL_HEIGHT: i32 = 620;
pub const MINIMUM_WIDTH: u32 = 520;
pub const MINIMUM_HEIGHT: u32 = 400;

pub fn role_panel() -> u32 {
    palette(|p| p.app_stopwatch_panel)
}
pub fn role_running() -> u32 {
    palette(|p| p.app_stopwatch_running)
}
pub fn role_stopped() -> u32 {
    palette(|p| p.app_stopwatch_stopped)
}
pub fn role_pending() -> u32 {
    palette(|p| p.app_stopwatch_pending)
}
pub fn role_pending_deep() -> u32 {
    palette(|p| p.app_stopwatch_pending_deep)
}
pub fn role_closing() -> u32 {
    palette(|p| p.app_stopwatch_closing)
}
pub fn role_rung() -> u32 {
    palette(|p| p.app_stopwatch_rung)
}
pub fn role_dial_track() -> u32 {
    palette(|p| p.app_stopwatch_dial_track)
}
pub fn role_dial_tick() -> u32 {
    palette(|p| p.app_stopwatch_dial_tick)
}
pub fn role_dial_tick_strong() -> u32 {
    palette(|p| p.app_stopwatch_dial_tick_strong)
}
pub fn role_lap_alternate() -> u32 {
    palette(|p| p.app_stopwatch_lap_alternate)
}
pub fn role_lap_quickest() -> u32 {
    palette(|p| p.app_stopwatch_lap_quickest)
}
pub fn role_lap_slowest() -> u32 {
    palette(|p| p.app_stopwatch_lap_slowest)
}
pub fn role_tile_picked() -> u32 {
    palette(|p| p.app_stopwatch_tile_picked)
}
pub fn role_tile_hovered() -> u32 {
    palette(|p| p.app_stopwatch_tile_hovered)
}
pub fn role_padding() -> i32 {
    spacing(|s| s.app_stopwatch_padding)
}

//! Window colours (u32 in wl_shm ARGB8888 order) and measurements (surface-local logical pixels);
//! diverging field colours encode sign and ROOT matches answer amber.

use seeddesk_app_widgets::chart::readout::ReadoutStyle;
use seeddesk_app_widgets::chart::{ChartStyle, FrameLook};
use seeddesk_app_widgets::controls::ButtonEdge;
pub use seeddesk_app_widgets::theme::{
    role_background, role_button_idle as role_key, role_text, role_text as role_key_text,
    role_text_error as role_key_clear_text, role_text_error as role_trouble, role_text_muted,
    row_height as history_row_height,
};
use seeddesk_ui::appearance::{
    self,
    theme::{
        self,
        widgets::{WidgetPalette, WidgetShape, WidgetSpacing, WidgetTypography},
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

fn shape(pick: impl FnOnce(&WidgetShape) -> i32) -> i32 {
    theme::with(|t| pick(&t.shape.widgets))
}

fn text_pixels(pick: impl FnOnce(&WidgetTypography) -> f32) -> f32 {
    appearance::text_pixels(theme::with(|t| pick(&t.typography.widgets)))
}

#[cfg(test)]
pub const TEXT_FAINT: u32 = WidgetPalette::ORIGINAL.app_calculator_text_faint.argb();

pub fn key_pressed() -> u32 {
    palette(|p| p.app_calculator_key_pressed)
}
pub fn key_operator_pressed() -> u32 {
    palette(|p| p.app_calculator_key_operator_pressed)
}
/// The edge that says a key is a toggle and is switched on.
pub fn key_accent() -> u32 {
    palette(|p| p.app_calculator_key_accent)
}

/// Compiled Original plot background, retained for domain-plot marker halos.
pub const PLOT_BACKGROUND: u32 = WidgetPalette::ORIGINAL
    .app_calculator_plot_background
    .argb();

/// A one-name expression, or the left side of a one-name equation.
pub const CURVE: u32 = 0xff6fd3ff; // theme-ratchet: content
pub const EQUATION_RIGHT: u32 = 0xffc6a0ff; // theme-ratchet: content
/// The line where a two-name expression is zero.
pub const CONTOUR: u32 = 0xffe9f4ff; // theme-ratchet: content
pub const FIELD_COLD: u32 = 0xff2f6fd0; // theme-ratchet: content
pub const FIELD_WARM: u32 = 0xffe0793a; // theme-ratchet: content
/// A solution, marked on the axis it was solved along.
pub const ROOT: u32 = 0xffffd08a; // theme-ratchet: content

pub fn plot_chart() -> ChartStyle {
    ChartStyle {
        frame: FrameLook::Flat {
            edge: Some(palette(|p| p.app_calculator_plot_edge)),
        },
        face: role_plot_background(),
        grid: role_grid(),
        axis: palette(|p| p.app_calculator_axis),
        label: role_text_faint(),
        crosshair: role_crosshair(),
        ..ChartStyle::standard()
    }
}

pub fn plot_readout() -> ReadoutStyle {
    ReadoutStyle {
        face: role_readout(),
        edge: ButtonEdge::Outlined {
            radius: shape(|s| s.app_calculator_radius),
            width: 1,
            colour: palette(|p| p.app_calculator_readout_edge),
        },
        name: role_text_faint(),
        value: role_text(),
        ..ReadoutStyle::standard()
    }
}

pub fn typing_text_size() -> f32 {
    text_pixels(|t| t.app_calculator_typing_text_size)
}
pub fn answer_text_size() -> f32 {
    text_pixels(|t| t.app_calculator_answer_text_size)
}
pub fn text_size() -> f32 {
    text_pixels(|t| t.app_calculator_text_size)
}
pub fn small_text_size() -> f32 {
    text_pixels(|t| t.app_calculator_small_text_size)
}
/// A key's label, and the smaller one a two-line key gets.
pub fn key_text_size() -> f32 {
    text_pixels(|t| t.app_calculator_key_text_size)
}
pub fn key_small_text_size() -> f32 {
    text_pixels(|t| t.app_calculator_key_small_text_size)
}

pub fn field_height() -> i32 {
    scaled_spacing(|s| s.app_calculator_field_height)
}
pub fn answer_height() -> i32 {
    scaled_spacing(|s| s.app_calculator_answer_height)
}
/// The quieter line under the answer, for what a search had to say.
pub fn note_height() -> i32 {
    scaled_spacing(|s| s.app_calculator_note_height)
}
pub fn key_row_height() -> i32 {
    scaled_spacing(|s| s.app_calculator_key_row_height)
}
/// Keypad split-pane sizing: defaults to ROWS * key_row_height(), bounded so keys stay usable and
/// the stage retains a strip of plot.
pub fn keypad_sizes() -> seeddesk_app_widgets::split_pane::Sizes {
    let rows = i32::try_from(crate::keypad::ROWS).unwrap_or(6);
    seeddesk_app_widgets::split_pane::Sizes::new(
        rows * key_row_height(),
        rows * scaled_spacing(|s| s.app_calculator_keypad_sizes),
        scaled_spacing(|s| s.app_calculator_keypad_sizes_64),
    )
}
/// The divider between the stage and the keypad: the gap that was always
/// between them, lit only while it is used.
pub fn keypad_split_style() -> seeddesk_app_widgets::split_pane::SplitStyle {
    seeddesk_app_widgets::split_pane::SplitStyle {
        thickness: role_gap(),
        line: None,
        ..seeddesk_app_widgets::split_pane::SplitStyle::standard()
    }
}

/// The size the window asks for, which is what `seeddesk-app.toml` requests.
pub const INITIAL_WIDTH: i32 = 780;
pub const INITIAL_HEIGHT: i32 = 680;
/// Below this the keypad's six columns stop being pressable and the plot stops
/// being a plot, so the window asks never to be given less.
pub const MINIMUM_WIDTH: u32 = 380;
pub const MINIMUM_HEIGHT: u32 = 320;

pub fn role_panel() -> u32 {
    palette(|p| p.app_calculator_panel)
}
pub fn role_text_faint() -> u32 {
    palette(|p| p.app_calculator_text_faint)
}
pub fn role_answer() -> u32 {
    palette(|p| p.app_calculator_answer)
}
pub fn role_key_operator() -> u32 {
    palette(|p| p.app_calculator_key_operator)
}
pub fn role_key_name_text() -> u32 {
    palette(|p| p.app_calculator_key_name_text)
}
pub fn role_plot_background() -> u32 {
    palette(|p| p.app_calculator_plot_background)
}
pub fn role_grid() -> u32 {
    palette(|p| p.app_calculator_grid)
}
pub fn role_crosshair() -> u32 {
    palette(|p| p.app_calculator_crosshair)
}
pub fn role_readout() -> u32 {
    palette(|p| p.app_calculator_readout)
}
pub fn role_history_line() -> u32 {
    palette(|p| p.app_calculator_history_line)
}
pub fn role_history_hovered() -> u32 {
    palette(|p| p.app_calculator_history_hovered)
}
pub fn role_key_gap() -> i32 {
    spacing(|s| s.app_calculator_key_gap)
}
pub fn role_gap() -> i32 {
    spacing(|s| s.app_calculator_gap)
}
pub fn role_padding() -> i32 {
    spacing(|s| s.app_calculator_padding)
}
pub fn role_key_radius() -> i32 {
    shape(|s| s.app_calculator_key_radius)
}

//! Single shared palette for all Settings pages so backgrounds, surfaces, dividers, text, and
//! buttons stay unified.
//! Accent-following colours still use `seeddesk_ui::appearance::color`, while backgrounds,
//! surfaces, and text keep their theme roles.

use seeddesk_ui::appearance::{
    self, color,
    theme::{
        self,
        settings::{SettingsPalette, SettingsShape, SettingsSpacing, SettingsTypography},
        Color,
    },
    Role,
};

/// Compiled Original muted text colour, retained for callers that read a
/// compile-time constant.
pub const TEXT_MUTED: u32 = SettingsPalette::ORIGINAL.app_settings_text_muted.argb();

pub fn palette(pick: impl FnOnce(&SettingsPalette) -> Color) -> u32 {
    theme::with(|t| pick(&t.palette.settings).argb())
}

pub fn spacing(pick: impl FnOnce(&SettingsSpacing) -> i32) -> i32 {
    theme::with(|t| pick(&t.spacing.settings))
}

pub fn scaled_spacing(pick: impl FnOnce(&SettingsSpacing) -> i32) -> i32 {
    appearance::metric(spacing(pick))
}

pub fn shape(pick: impl FnOnce(&SettingsShape) -> i32) -> i32 {
    theme::with(|t| pick(&t.shape.settings))
}

pub fn text_pixels(pick: impl FnOnce(&SettingsTypography) -> f32) -> f32 {
    appearance::text_pixels(theme::with(|t| pick(&t.typography.settings)))
}

pub fn text() -> u32 {
    color(role_text(), Role::Text)
}

pub fn muted() -> u32 {
    color(role_text_muted(), Role::MutedText)
}

pub fn accent() -> u32 {
    palette(|p| p.app_settings_accent)
}

pub fn selection() -> u32 {
    palette(|p| p.app_settings_selection)
}

pub fn pressed() -> u32 {
    palette(|p| p.app_settings_pressed)
}

pub fn focus() -> u32 {
    palette(|p| p.app_settings_focus)
}

pub fn field(size: f32) -> seeddesk_app_widgets::controls::FieldStyle {
    let (face, edge) = theme::with(|t| {
        (
            t.palette.settings.app_settings_field_paper.argb(),
            t.palette.settings.app_settings_field_edge.argb(),
        )
    });
    seeddesk_app_widgets::controls::FieldStyle {
        face,
        edge,
        hovered_edge: edge,
        focused_edge: focus(),
        ink: text(),
        selection: selection(),
        caret: text(),
        hint: muted(),
        size,
        ..seeddesk_app_widgets::controls::FieldStyle::standard()
    }
}

pub fn button(
    look: seeddesk_app_widgets::controls::Look,
    size: f32,
) -> seeddesk_app_widgets::controls::ButtonStyle {
    seeddesk_app_widgets::controls::ButtonStyle {
        label_size: size,
        ..seeddesk_app_widgets::controls::ButtonStyle::standard(look)
    }
}

pub fn buttons() -> seeddesk_app_ui::ButtonPalette {
    seeddesk_app_ui::ButtonPalette::new(role_button_idle(), pressed(), role_button_disabled())
}

pub fn role_background() -> u32 {
    palette(|p| p.app_settings_background)
}

pub fn role_sidebar() -> u32 {
    palette(|p| p.app_settings_sidebar)
}

pub fn role_surface() -> u32 {
    palette(|p| p.app_settings_surface)
}

pub fn role_surface_edge() -> u32 {
    palette(|p| p.app_settings_surface_edge)
}

pub fn role_divider() -> u32 {
    palette(|p| p.app_settings_divider)
}

pub fn role_text() -> u32 {
    palette(|p| p.app_settings_text)
}

pub fn role_text_muted() -> u32 {
    palette(|p| p.app_settings_text_muted)
}

pub fn role_text_strong() -> u32 {
    palette(|p| p.app_settings_text_strong)
}

pub fn role_text_error() -> u32 {
    palette(|p| p.app_settings_text_error)
}

/// A button at rest. The hover tint is the shared palette's own.
pub fn role_button_idle() -> u32 {
    palette(|p| p.app_settings_button_idle)
}

pub fn role_button_disabled() -> u32 {
    palette(|p| p.app_settings_button_disabled)
}

//! Window palette and layout metrics: dark toolkit set as `u32` in `wl_shm` `ARGB8888` order, with
//! all measurements in surface-local logical pixels.

use crate::bevel::Bevel;
use crate::text::Text;

pub const BACKGROUND: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_background
    .argb();
pub const CHROME: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_chrome
    .argb();
pub const DIVIDER: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_divider
    .argb();
pub const ROW_HOVERED: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_row_hovered
    .argb();
pub fn row_selected() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_row_selected.argb())
}
/// The edge around the list's keyboard cursor, which can move independently
/// of the selected rows.
pub fn row_focused() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_row_focused.argb())
}
pub const ROW_ALTERNATE: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_row_alternate
    .argb();
/// Grid tile, border, and hover colours; `TILE_HOVERED` needs its own step because a tile already
/// stands out from the background and would hide `ROW_HOVERED`.
pub const TILE: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_tile
    .argb();
pub const TILE_EDGE: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_tile_edge
    .argb();
pub const TILE_HOVERED: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_tile_hovered
    .argb();
/// The page a quoted text is drawn on, so a preview of a file reads as
/// something taken out of it rather than as more of the window.
pub const PAPER: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_paper
    .argb();
/// The mark drawn for a file this window cannot show the inside of.
pub const PAGE_MARK: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_page_mark
    .argb();

pub const TEXT: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_text
    .argb();
pub const TEXT_MUTED: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_text_muted
    .argb();
pub const TEXT_STRONG: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_text_strong
    .argb();
/// A directory's name, so the two kinds of row are told apart without an icon.
pub fn text_directory() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_text_directory.argb())
}
pub const TEXT_ERROR: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_text_error
    .argb();
pub const TEXT_SUCCESS: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_text_success
    .argb();
pub const LINK: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_link
    .argb();
pub const QUOTE_BAR: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_quote_bar
    .argb();

pub const BUTTON_IDLE: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_button_idle
    .argb();
pub fn button_pressed() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_button_pressed.argb())
}
pub const BUTTON_DISABLED: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_button_disabled
    .argb();
pub const BUTTON_EDGE: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_button_edge
    .argb();
/// The one button in a dialog that the Enter key presses.
pub fn button_primary() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_button_primary.argb())
}
pub fn button_primary_pressed() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_button_primary_pressed.argb())
}
pub const BUTTON_DANGER: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_button_danger
    .argb();
pub const BUTTON_DANGER_PRESSED: u32 =
    seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
        .shared_button_danger_pressed
        .argb();

pub const FIELD: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_field
    .argb();
pub const FIELD_EDGE: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_field_edge
    .argb();
pub fn field_edge_focused() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_field_edge_focused.argb())
}
pub const CARET: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_caret
    .argb();
pub fn field_selection() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_field_selection.argb())
}

pub const SCROLL_TRACK: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_scroll_track
    .argb();
pub const SCROLL_THUMB: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_scroll_thumb
    .argb();

/// Two bevel tones: light on top/left for raised controls (buttons, scrollbar thumb), and light on
/// bottom/right for sunken panels (lists, fields).
pub const BEVEL_LIGHT: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_bevel_light
    .argb();
pub const BEVEL_SHADOW: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_bevel_shadow
    .argb();
pub fn bevel_depth() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_bevel_depth
    }))
}
pub fn bevel() -> Bevel {
    Bevel {
        thickness: bevel_depth(),
        light: role_bevel_light(),
        shadow: role_bevel_shadow(),
    }
}
/// A bevelled button's face while it is held down. Darker than at rest
/// rather than lighter, because the turned-over bevel already says the button
/// is pressed and the face only follows it into the window.
pub fn button_pushed() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_button_pushed.argb())
}
pub const TEXT_DISABLED: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_text_disabled
    .argb();

pub const DIALOG: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_dialog
    .argb();
pub const DIALOG_EDGE: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_dialog_edge
    .argb();
pub const SCRIM: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_scrim
    .argb();
pub const SCRIM_ALPHA: f64 = seeddesk_ui::appearance::theme::widgets::WidgetElevation::ORIGINAL
    .scrim_opacity as f64
    / 1000.0;
pub fn role_scrim_alpha() -> f64 {
    f64::from(seeddesk_ui::appearance::theme::with(|t| {
        t.elevation.widgets.scrim_opacity
    })) / 1000.0
}

pub fn role_command_palette_scrim_alpha() -> f64 {
    f64::from(seeddesk_ui::appearance::theme::with(|t| {
        t.elevation.widgets.command_palette_scrim_opacity
    })) / 1000.0
}

/// The badge on a tray icon counting or reading something out, and the badge
/// of one asking to be looked at: what an app's tray icon is filled with
/// when it carries a word or a number (`seeddesk_app_window::tray::Icon::badge`).
pub fn role_tray_badge() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.tray_badge.argb())
}
pub fn role_tray_badge_attention() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.tray_badge_attention.argb())
}

pub fn progress() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_progress.argb())
}
pub const PROGRESS_TRACK: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_progress_track
    .argb();

pub fn drop_target() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_drop_target.argb())
}
pub fn drop_edge() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_drop_edge.argb())
}

pub const LOCKED: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_locked
    .argb();
pub const UNLOCKED: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .shared_unlocked
    .argb();

pub fn text_size() -> f32 {
    seeddesk_ui::appearance::text_pixels(seeddesk_ui::appearance::theme::with(|t| {
        t.typography.widgets.shared_text_size
    }))
}
pub fn small_text_size() -> f32 {
    seeddesk_ui::appearance::text_pixels(seeddesk_ui::appearance::theme::with(|t| {
        t.typography.widgets.shared_small_text_size
    }))
}
pub fn heading_text_size() -> f32 {
    seeddesk_ui::appearance::text_pixels(seeddesk_ui::appearance::theme::with(|t| {
        t.typography.widgets.shared_heading_text_size
    }))
}

/// Shared height for buttons and one-line text fields so adjacent controls align; scales with text
/// size to prevent label clipping and hit-target mismatch.
pub fn button_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_button_height
    }))
}
pub fn field_height() -> i32 {
    button_height()
}
pub fn small_button_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_small_button_height
    }))
}
pub fn small_field_height() -> i32 {
    small_button_height()
}
pub fn button_padding() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_button_padding
    }))
}
pub fn button_width(text: &Text, label: &str) -> i32 {
    text.measure(label, text_size()) + button_padding() * 2
}
pub fn small_button_width(text: &Text, label: &str) -> i32 {
    text.measure(label, small_text_size()) + button_padding() * 2
}

pub fn row_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_row_height
    }))
}
pub fn sidebar_row_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_sidebar_row_height
    }))
}
/// Leading entry mark in a list row, sized smaller than preview/tile art boxes so a row remains one
/// text line tall.
pub fn row_mark() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_row_mark
    }))
}
pub fn preview_row_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_preview_row_height
    }))
}
pub const TILE_WIDTH: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetSpacing::ORIGINAL.shared_tile_width;
pub const TILE_HEIGHT: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetSpacing::ORIGINAL.shared_tile_height;
pub const PREVIEW_ROW_ART: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetSpacing::ORIGINAL.shared_preview_row_art;
pub const TILE_ART_HEIGHT: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetSpacing::ORIGINAL.shared_tile_art_height;
/// Drag-preview file icon size and max label width before truncation, sized to stay recognizable
/// over other windows without obscuring drop targets.
pub const DRAG_ART: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetSpacing::ORIGINAL.shared_drag_art;
pub const DRAG_LABEL_WIDTH: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetSpacing::ORIGINAL.shared_drag_label_width;
pub const DRAG_THRESHOLD: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetSpacing::ORIGINAL.shared_drag_threshold;
pub fn sidebar_heading_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_sidebar_heading_height
    }))
}
pub fn toolbar_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_toolbar_height
    }))
}
pub fn status_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_status_height
    }))
}
/// Status-bar meter width, indeterminate spinner slot, and reserved message width; on narrow
/// windows the meter and spinner are omitted so the message keeps the bar.
pub fn status_meter_width() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_status_meter_width
    }))
}
pub fn status_meter_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_status_meter_height
    }))
}
pub fn status_mark() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_status_mark
    }))
}
pub fn status_least_message() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_status_least_message
    }))
}
pub fn drop_edge_width() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_drop_edge_width
    }))
}
pub fn header_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_header_height
    }))
}
pub const SCROLLBAR_WIDTH: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetSpacing::ORIGINAL.shared_scrollbar_width;
pub const GAP: i32 = seeddesk_ui::appearance::theme::widgets::WidgetSpacing::ORIGINAL.shared_gap;
pub const PADDING: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetSpacing::ORIGINAL.shared_padding;
pub const RADIUS: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetShape::ORIGINAL.shared_radius;
pub const DIALOG_RADIUS: i32 =
    seeddesk_ui::appearance::theme::widgets::WidgetShape::ORIGINAL.shared_dialog_radius;

/// The size the window asks for, which is what `seeddesk-app.toml` requests.
pub const INITIAL_WIDTH: i32 = 1000;
pub const INITIAL_HEIGHT: i32 = 640;
/// Below this the sidebar, the list, and a dialog stop being able to share the
/// window, so it asks never to be given less.
pub const MINIMUM_WIDTH: u32 = 480;
pub const MINIMUM_HEIGHT: u32 = 320;

pub fn role_background() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_background.argb())
}
pub fn role_chrome() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_chrome.argb())
}
pub fn role_divider() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_divider.argb())
}
pub fn role_row_hovered() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_row_hovered.argb())
}
pub fn role_row_alternate() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_row_alternate.argb())
}
pub fn role_tile() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_tile.argb())
}
pub fn role_tile_edge() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_tile_edge.argb())
}
pub fn role_tile_hovered() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_tile_hovered.argb())
}
pub fn role_paper() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_paper.argb())
}
pub fn role_page_mark() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_page_mark.argb())
}
pub fn role_text() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_text.argb())
}
pub fn role_text_muted() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_text_muted.argb())
}
pub fn role_text_strong() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_text_strong.argb())
}
pub fn role_text_error() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_text_error.argb())
}
pub fn role_text_success() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_text_success.argb())
}
pub fn role_link() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_link.argb())
}
pub fn role_quote_bar() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_quote_bar.argb())
}
pub fn role_button_idle() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_button_idle.argb())
}
pub fn role_button_disabled() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_button_disabled.argb())
}
pub fn role_button_edge() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_button_edge.argb())
}
pub fn role_button_danger() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_button_danger.argb())
}
pub fn role_button_danger_pressed() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_button_danger_pressed.argb())
}
pub fn role_field() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_field.argb())
}
pub fn role_field_edge() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_field_edge.argb())
}
pub fn role_caret() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_caret.argb())
}
pub fn role_scroll_track() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_scroll_track.argb())
}
pub fn role_scroll_thumb() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_scroll_thumb.argb())
}
pub fn role_bevel_light() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_bevel_light.argb())
}
pub fn role_bevel_shadow() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_bevel_shadow.argb())
}
pub fn role_text_disabled() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_text_disabled.argb())
}
pub fn role_dialog() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_dialog.argb())
}
pub fn role_dialog_edge() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_dialog_edge.argb())
}
pub fn role_scrim() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_scrim.argb())
}
pub fn role_progress_track() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_progress_track.argb())
}
pub fn role_locked() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_locked.argb())
}
pub fn role_unlocked() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.shared_unlocked.argb())
}
pub fn role_tile_width() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_tile_width
    }))
}
pub fn role_tile_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_tile_height
    }))
}
pub fn role_preview_row_art() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_preview_row_art
    }))
}
pub fn role_tile_art_height() -> i32 {
    seeddesk_ui::appearance::metric(seeddesk_ui::appearance::theme::with(|t| {
        t.spacing.widgets.shared_tile_art_height
    }))
}
pub fn role_drag_art() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.spacing.widgets.shared_drag_art)
}
pub fn role_drag_label_width() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.spacing.widgets.shared_drag_label_width)
}
pub fn role_drag_threshold() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.spacing.widgets.shared_drag_threshold)
}
pub fn role_scrollbar_width() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.spacing.widgets.shared_scrollbar_width)
}
pub fn role_gap() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.spacing.widgets.shared_gap)
}
pub fn role_padding() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.spacing.widgets.shared_padding)
}
pub fn role_radius() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.shape.widgets.shared_radius)
}
/// How far a small mark standing in a row or on a control is rounded off —
/// a device's state, a menu item's colour, a handle — and a meter's bar.
pub fn role_mark_radius() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.shape.widgets.shared_mark_radius)
}
/// How far a smaller mark inside a control is rounded off, such as the
/// square in a chosen box.
pub fn role_small_radius() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.shape.widgets.shared_small_radius)
}
pub fn role_dialog_radius() -> i32 {
    seeddesk_ui::appearance::theme::with(|t| t.shape.widgets.shared_dialog_radius)
}

/// Resolves an app-specific colour: returns `original` under Original, or maps via `stands_for` to
/// a shared `Theme` role under other themes (theme files hold only shared roles).
/// Pass the result through `seeddesk_ui::appearance::color` when the colour should also follow the
/// user's accent.
pub fn own_role(
    original: u32,
    stands_for: impl FnOnce(
        &seeddesk_ui::appearance::theme::Theme,
    ) -> seeddesk_ui::appearance::theme::Color,
) -> u32 {
    own(original, |theme| stands_for(theme).argb())
}

/// [`own_role`] for anything else only this application draws with, such as
/// how far its own corners are rounded: `original` under Original, otherwise
/// what `stands_for` reads out of the current theme.
pub fn own<T>(
    original: T,
    stands_for: impl FnOnce(&seeddesk_ui::appearance::theme::Theme) -> T,
) -> T {
    seeddesk_ui::appearance::theme::with(|theme| own_in(theme, original, stands_for))
}

fn own_in<T>(
    theme: &seeddesk_ui::appearance::theme::Theme,
    original: T,
    stands_for: impl FnOnce(&seeddesk_ui::appearance::theme::Theme) -> T,
) -> T {
    if theme.name == seeddesk_ui::appearance::theme::ORIGINAL_NAME {
        original
    } else {
        stands_for(theme)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_ui::appearance::{self, Snapshot, TextSize};

    fn at(size: TextSize) {
        appearance::adopt(Snapshot {
            preferences: appearance::Preferences {
                text_size: size,
                ..appearance::Preferences::default()
            },
            ..Snapshot::default()
        });
    }

    #[test]
    fn a_field_lines_up_with_a_button_and_both_grow_with_the_text() {
        let mut smaller: Option<(i32, i32)> = None;
        for size in TextSize::CHECKED {
            at(size);
            assert_eq!(field_height(), button_height(), "{size:?}");
            assert_eq!(small_field_height(), small_button_height(), "{size:?}");
            assert!(small_button_height() < button_height(), "{size:?}");
            assert!(
                button_height() < toolbar_height(),
                "a toolbar holds a button with room round it at {size:?}"
            );
            assert!(
                small_button_height() as f32 > text_size(),
                "a small button still holds a line of ordinary text at {size:?}"
            );
            if let Some((button, small)) = smaller {
                assert!(button_height() > button, "{size:?}");
                assert!(small_button_height() > small, "{size:?}");
            }
            smaller = Some((button_height(), small_button_height()));
        }
        appearance::adopt(Snapshot::default());
    }

    /// Verifies theme fallback: an app with no appearance folder or an unbundled theme draws
    /// compiled-in Original, unless the generation published that theme's values.
    #[test]
    fn an_app_draws_its_compiled_in_original_unless_it_is_handed_a_theme() {
        use seeddesk_ui::appearance::theme::{self, Color, Published, ThemeName};
        let previous = appearance::current();
        let missing = std::env::temp_dir().join(format!(
            "seeddesk-app-without-appearance-{}",
            std::process::id()
        ));
        let client = appearance::Client::new(appearance::Store::new(missing.clone()))
            .expect("no appearance folder is Original");
        assert_eq!(*client.snapshot(), Snapshot::default());
        let originals = [
            (role_background(), BACKGROUND),
            (role_chrome(), CHROME),
            (role_text(), TEXT),
            (role_text_muted(), TEXT_MUTED),
            (role_button_idle(), BUTTON_IDLE),
            (role_divider(), DIVIDER),
        ];
        for (drawn, original) in originals {
            assert_eq!(drawn, original);
        }
        drop(client);
        assert!(!missing.exists());

        let neon = ThemeName::new("neon").expect("a name");
        appearance::adopt(Snapshot {
            preferences: appearance::Preferences {
                theme: neon.clone(),
                ..appearance::Preferences::default()
            },
            ..Snapshot::default()
        });
        assert_eq!(
            role_background(),
            BACKGROUND,
            "a theme it does not carry is Original"
        );

        let mut published = theme::Theme::original();
        published.name = "neon".to_owned();
        published.palette.widgets.shared_background = Color::rgb(2, 30, 40);
        appearance::adopt(Snapshot {
            preferences: appearance::Preferences {
                theme: neon,
                ..appearance::Preferences::default()
            },
            theme: Some(std::sync::Arc::new(Published {
                accent: appearance::Accent::ORIGINAL,
                theme: published,
            })),
            ..Snapshot::default()
        });
        assert_eq!(
            role_background(),
            0xff02_1e28,
            "the published values are drawn"
        );
        assert_eq!(
            BACKGROUND,
            Color::from_argb(0xff1b_1e24).argb(),
            "the constant stays Original"
        );
        appearance::adopt(previous);
    }

    #[test]
    fn a_button_is_as_wide_as_its_label_with_room_either_side() {
        let text = Text::new().expect("the font");
        let label = "Remove everything";
        assert_eq!(
            button_width(&text, label),
            text.measure(label, text_size()) + 2 * button_padding()
        );
        assert!(small_button_width(&text, label) < button_width(&text, label));
        assert!(button_width(&text, "") == 2 * button_padding());
    }

    #[test]
    fn an_applications_own_colour_is_exact_under_original_and_the_shared_role_under_another_theme()
    {
        use seeddesk_ui::appearance::theme::{Color, Theme};

        appearance::adopt(Snapshot::default());
        assert_eq!(
            own_role(0xff12_3456, |theme| theme.palette.widgets.shared_tile),
            0xff12_3456,
            "Original draws an application's own colour exactly as it was written"
        );
        assert_eq!(own(9, |theme| theme.shape.widgets.shared_radius), 9);

        let mut other = Theme::original();
        other.name = "elsewhere".to_owned();
        other.palette.widgets.shared_tile = Color::from_argb(0xffab_cdef);
        other.shape.widgets.shared_radius = 0;
        assert_eq!(
            own_in(&other, 0xff12_3456, |theme| theme
                .palette
                .widgets
                .shared_tile
                .argb()),
            0xffab_cdef,
            "another theme draws the shared role the colour stands for"
        );
        assert_eq!(
            own_in(&other, 9, |theme| theme.shape.widgets.shared_radius),
            0
        );
        assert_eq!(
            own_in(&Theme::original(), 9, |theme| theme
                .shape
                .widgets
                .shared_radius),
            9
        );
    }
}

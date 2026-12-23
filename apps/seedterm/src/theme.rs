//! Re-exports seeddesk_app_widgets::theme chrome alongside SeedTerm's tabs and 16-color palette so
//! the painter reads one module. Colors are u32 ARGB8888 (matching wl_shm), and measurements are
//! logical pixels scaled by output scale once in layout.

use seeddesk_app_widgets::tabs::{TabStyle, TabWidth};
use seeddesk_app_widgets::theme::BACKGROUND;
pub use seeddesk_app_widgets::theme::{
    field_edge_focused, role_chrome, role_drag_threshold, role_text_success,
};
use seeddesk_ui::appearance::{
    self,
    theme::{self, widgets::WidgetSpacing},
};

use crate::colour::{pixel, Palette};

fn spacing(pick: impl FnOnce(&WidgetSpacing) -> i32) -> i32 {
    theme::with(|t| pick(&t.spacing.widgets))
}

fn scaled_spacing(pick: impl FnOnce(&WidgetSpacing) -> i32) -> i32 {
    appearance::metric(spacing(pick))
}

/// The tab that is showing, in the colour of the terminal below it so that
/// the two read as one surface.
pub fn tab_active() -> u32 {
    theme::with(|t| t.palette.widgets.app_seedterm_tab_active.argb())
}

/// Tab strip styling for the shared closable document tabs, measured in scaled buffer pixels.
pub fn tab_strip(scale: i32) -> TabStyle {
    TabStyle {
        chosen: tab_active(),
        width: TabWidth::Share {
            maximum: tab_maximum_width(),
        },
        minimum: tab_minimum_width(),
        ..TabStyle::document().on(role_chrome())
    }
    .scaled(scale)
}

/// Terminal palette; the 16 ANSI colors use a vivid dark set with separated channels instead of
/// hardware primaries so they remain distinct and legible against the background.
#[must_use]
pub fn palette() -> Palette {
    Palette {
        foreground: 0xffe8edf5, // theme-ratchet: content
        background: BACKGROUND,
        named: [
            pixel(0x16, 0x1a, 0x21), // black // theme-ratchet: content
            pixel(0xf0, 0x4f, 0x64), // red // theme-ratchet: content
            pixel(0x3d, 0xcc, 0x74), // green // theme-ratchet: content
            pixel(0xe7, 0xb9, 0x4f), // yellow // theme-ratchet: content
            pixel(0x4c, 0x86, 0xf7), // blue // theme-ratchet: content
            pixel(0xc1, 0x5a, 0xe8), // magenta // theme-ratchet: content
            pixel(0x27, 0xba, 0xca), // cyan // theme-ratchet: content
            pixel(0xcd, 0xd5, 0xe3), // white // theme-ratchet: content
            pixel(0x59, 0x64, 0x77), // bright black // theme-ratchet: content
            pixel(0xff, 0x73, 0x83), // bright red // theme-ratchet: content
            pixel(0x65, 0xe2, 0x94), // bright green // theme-ratchet: content
            pixel(0xff, 0xd1, 0x6b), // bright yellow // theme-ratchet: content
            pixel(0x78, 0xa9, 0xff), // bright blue // theme-ratchet: content
            pixel(0xdc, 0x86, 0xff), // bright magenta // theme-ratchet: content
            pixel(0x5c, 0xda, 0xe8), // bright cyan // theme-ratchet: content
            pixel(0xf5, 0xf8, 0xff), // bright white // theme-ratchet: content
        ],
        selection: appearance::color(
            0xff2b5798, // theme-ratchet: content
            appearance::Role::Selection,
        ),
        cursor: 0xffe8edf5, // theme-ratchet: content
        cursor_text: BACKGROUND,
    }
}

/// The size the window asks for, which is what `seeddesk-app.toml` requests.
pub const INITIAL_WIDTH: i32 = 940;
pub const INITIAL_HEIGHT: i32 = 620;
/// Below this the tab strip and a usable grid stop sharing the window.
pub const MINIMUM_WIDTH: u32 = 360;
pub const MINIMUM_HEIGHT: u32 = 200;

/// The strip of tabs across the top, the widest one tab on it is, and the
/// narrowest before the strip scrolls instead.
pub fn tab_strip_height() -> i32 {
    scaled_spacing(|s| s.app_seedterm_tab_strip_height)
}
pub fn tab_maximum_width() -> i32 {
    scaled_spacing(|s| s.app_seedterm_tab_maximum_width)
}
pub fn tab_minimum_width() -> i32 {
    scaled_spacing(|s| s.app_seedterm_tab_minimum_width)
}

pub fn dialog_width() -> i32 {
    scaled_spacing(|s| s.app_seedterm_dialog_width)
}

/// The scrollbar, drawn only when there is scrollback to reach.
pub fn scrollbar_width() -> i32 {
    scaled_spacing(|s| s.app_seedterm_scrollbar_width)
}

/// The grid's font size bounds, in logical pixels of height.
pub const MINIMUM_TEXT_SIZE: i32 = 7;
pub const MAXIMUM_TEXT_SIZE: i32 = 48;

/// The gap between the grid and the window's edge, so a descender does not
/// touch the frame.
pub fn role_grid_margin() -> i32 {
    spacing(|s| s.app_seedterm_grid_margin)
}
pub fn role_default_text_size() -> i32 {
    spacing(|s| s.app_seedterm_default_text_size)
}

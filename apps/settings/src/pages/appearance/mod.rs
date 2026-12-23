//! Appearance settings (backgrounds, accent colour, typeface, text size) previewed locally; read
//! live from the session and changed via the desktop's authenticated service relay.

pub mod app;
pub mod inspect;
pub mod layout;
pub mod paint;
pub use seeddesk_app_drawing::geom;
pub(crate) use seeddesk_app_drawing::widget;

/// Identifies which colour target (primary accent or background fill) uses the shared
/// `seeddesk_app_widgets::colour_picker`.
pub mod picker {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Target {
        Primary,
        Background,
    }
}

pub mod theme {
    pub const WHEEL_ROWS: usize = 3;

    /// One row of the page: the room one control — a button, a field, a box to
    /// tick — stands in. The control itself is every window's, as tall as every
    /// window's button and field, in the middle of its row (`layout::control_in`).
    pub fn row_height() -> i32 {
        crate::theme::scaled_spacing(|s| s.page_appearance_row_height)
    }

    pub fn scrollbar_width() -> i32 {
        crate::theme::scaled_spacing(|s| s.page_keyboard_scrollbar_width)
    }

    /// Full-width shared tab strip whose active-tab mark uses the currently previewed accent.
    pub fn tab_strip() -> seeddesk_app_widgets::tabs::TabStyle {
        seeddesk_app_widgets::tabs::TabStyle {
            width: seeddesk_app_widgets::tabs::TabWidth::Share { maximum: i32::MAX },
            minimum: 1,
            ..seeddesk_app_widgets::tabs::TabStyle::standard()
        }
    }

    /// The smallest box this page was designed for. The window never gives it
    /// less: its own smallest size is worked out from the largest of these.
    #[cfg(test)]
    pub const MINIMUM_WIDTH: u32 = 360;
    #[cfg(test)]
    pub const MINIMUM_HEIGHT: u32 = 320;
}

mod adapter;
pub use adapter::AppearancePage;

//! Shared drawing palette plus widget-specific factories.
pub use seeddesk_app_drawing::theme::*;
/// Sidebar defaults to 210px (min 120px) and reserves >=240px for the file list (half of File
/// Explorer's `MINIMUM_WIDTH`).
/// Using a list minimum instead of capping the sidebar at 50% keeps half at minimum width and
/// prioritizes the list when too narrow for both.
pub fn sidebar_sizes() -> crate::split_pane::Sizes {
    use seeddesk_ui::appearance::metric;
    crate::split_pane::Sizes::new(
        metric(seeddesk_ui::appearance::theme::with(|t| {
            t.spacing.widgets.shared_sidebar_sizes
        })),
        metric(seeddesk_ui::appearance::theme::with(|t| {
            t.spacing.widgets.shared_sidebar_sizes_120
        })),
        metric(seeddesk_ui::appearance::theme::with(|t| {
            t.spacing.widgets.shared_sidebar_sizes_240
        })),
    )
}

//! Pure Mutator rendering, theme, skins, markdown, paragraph shaping and GPU
//! pipeline foundation, with zero Wayland/SCTK dependency.

pub mod cleanup;
pub mod events;
pub mod gpu;
pub mod ids;
pub mod international;
pub mod markdown;
pub mod paint;
pub mod shaping;
pub mod skins;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod theme;
pub mod time;

pub use cleanup::{
    defer_cleanup, defer_io_cleanup, mutator_panic_detail, on_frontend_thread, set_diagnostic_sink,
    FrontendThread,
};
pub use ids::{is_chat_identity, short_oid, wishlist_referenced_id, WISHLIST_REFERENCE_PREFIX};
pub use paint::*;
pub use skins::looks::wishlist::{WishlistChip, WishlistTone};
pub use theme::*;
pub use time::{
    days_from_civil, elapsed_milliseconds, local_broken_down_time, local_civil_time,
    message_time_label, now_unix_ms, CivilTime,
};

// The release build refuses a production executable carrying this marker
// (`seeddesk_core::test_only_features`).
#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-mutator-paint/test-support");

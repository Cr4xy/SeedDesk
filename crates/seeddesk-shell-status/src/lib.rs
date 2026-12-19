//! Desktop status observation and tray facts, independent of Settings editing workers.
pub mod system_status;
pub mod tray;

pub use seeddesk_core::{dbus, icon};
#[cfg(feature = "fault-injection")]
seeddesk_core::test_only_feature_marker!("seeddesk-shell-status/fault-injection");
#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-shell-status/test-support");
pub mod cue;
pub mod low_space;
pub mod media;
pub mod open_devices;
pub mod printing_attention;
pub mod removable_media;
pub mod sound;
pub mod theme_audio;
pub use seeddesk_portal_contract::media_relay_names;
pub mod warnings;

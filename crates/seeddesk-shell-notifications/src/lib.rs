//! Notification service, retained delivery identities and admission lifetimes.
pub mod notification_portal;
pub mod notifications;

use seeddesk_core::dbus as appearance;
pub use seeddesk_core::{dbus, icon};

#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-shell-notifications/test-support");

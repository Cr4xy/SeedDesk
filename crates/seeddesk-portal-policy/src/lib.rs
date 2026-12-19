//! Generation-owned consent authorities; all resource and UI effects are returned to the caller.
pub mod background_policy;
pub mod camera_policy;
pub mod network;

#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-portal-policy/test-support");

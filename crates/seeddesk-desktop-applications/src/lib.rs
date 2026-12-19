//! Application discovery, prepared launch descriptions and source-bound launcher publication.
pub mod activation_recipient;
pub mod application_handoff;
pub mod application_open;
pub mod autostart_observation;
pub mod dbus_activation_payload;
pub mod dynamic_launcher;
pub mod file_programs;
pub mod file_view;
pub mod native_application_payload;
pub mod program;

pub use seeddesk_core::dbus;
#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-desktop-applications/test-support");

pub mod associations;
pub mod autostart_launch;
pub mod dynamic_launcher_namespace;
#[cfg(test)]
mod file_view_tests;
pub mod native_source;
pub mod resource_open;
pub mod terminals;

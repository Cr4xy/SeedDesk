//! Bounded, validated wire formats and transports between session services, the desktop, and apps,
//! shared by `seeddesk-core` and `seeddesk-app-services`.
//! Owns no devices, windows, or policy.
pub mod application_instance;
pub mod background_portal_wire;
pub mod camera_portal;
pub mod file_chooser;
mod file_glob;
pub mod gvfs_protocol;
pub mod mime_database;
pub mod network_locations_protocol;
pub mod obex_protocol;
pub mod removable_devices_protocol;
pub mod resource_choice;
pub mod user_service_socket;

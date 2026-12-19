//! Public desktop portal backends and approved native resource custody.
pub mod appearance;
pub mod appearance_import;
pub mod camera;
pub mod camera_observer;
pub mod camera_pipewire;
pub(crate) mod dbus_endpoint;
pub mod file_manager;
pub mod idle_inhibit;
pub mod portal;
pub mod portal_dbus;
pub mod portal_documents;
pub mod portal_media;
pub mod portal_realtime;
pub mod portal_thread_authority;
pub mod portal_trash;
pub mod service_identity;
pub mod session_manager;
#[cfg(test)]
pub(crate) mod test_dbus;

pub use seeddesk_core::{dbus, icon};
pub use seeddesk_desktop_applications::{
    activation_recipient, dbus_activation_payload, dynamic_launcher, file_view, program,
};
pub use seeddesk_desktop_input::global_shortcuts;
pub use seeddesk_portal_contract::notification_portal;
pub use seeddesk_private_bus::document_services;
#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-portal-service/test-support");

#[cfg(feature = "fault-injection")]
seeddesk_core::test_only_feature_marker!("seeddesk-portal-service/fault-injection");

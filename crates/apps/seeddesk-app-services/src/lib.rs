//! Application session and service clients, with transport-neutral request values.
pub use seeddesk_host_paths::associations as association_backend;
pub mod associations;
pub mod background_portal;
pub mod broker_socket;
pub mod dbus;
pub mod default_applications;
pub mod desktop_service;
pub mod device_controls;
pub mod file_chooser;
pub mod file_question;
pub mod files;
pub mod keyring;
pub mod localization;
pub mod localtime;
pub mod open_file;
pub mod open_terminal;
pub mod open_with;
pub mod presented;
pub mod private_bus;
pub mod proxy;
pub mod refresh;
pub mod regional;
pub mod share_paths;
pub mod share_write;
pub mod warnings;
pub use seeddesk_app_storage::{base_directories, homes, owned_work, saved, watch};
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_storage::{remove_test_scratch, test_scratch_directory, test_support};
pub use seeddesk_wait as wait;

pub use seeddesk_service_wire::{
    camera_portal, network_locations_protocol, obex_protocol, removable_devices_protocol,
    resource_choice, user_service_socket,
};

/// The session's GVfs wire, with the clock an app measures a frame exchange's
/// budget on: the machine's, since an app runs on no clock of SeedDesk's.
pub mod gvfs_protocol {
    pub use seeddesk_service_wire::gvfs_protocol::*;

    pub const FRAME_CLOCK: MachineClock = MachineClock;
}

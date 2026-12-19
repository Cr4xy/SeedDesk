#[macro_use]
pub mod locations;
pub mod activation_exports;
pub mod app_sandbox_launch;
pub mod application_activation;
pub mod application_cooperation;
pub mod application_crash;
pub mod application_frames;
pub mod application_performance_protocol;
pub mod authentication;
pub mod background_portal;
pub mod beneath;
pub mod broker_credentials;
pub mod build_identity;
pub mod canonical_build;
pub mod clock;
pub mod color;
pub mod cooperation_host;
pub mod cursor_companion;
pub mod cursor_fun;
pub mod cursor_swing;
pub mod dbus;
pub mod descriptor_limit;
pub mod descriptor_slots;
pub mod desktop_contract;
pub mod desktop_observation;
pub mod desktop_protocol;
pub mod desktop_service;
pub mod diagnostics;
pub mod digest;
pub mod egress_proxy;
pub mod executable_copy;
pub mod file_mode;
pub mod gate_history;
pub mod gate_priority;
pub mod generation_bundle;
pub mod hid_access;
mod host_profile_source;
pub mod host_profiles;
pub mod host_provider_replacements;
#[cfg(test)]
mod host_provider_source;
pub mod host_repairs;
pub mod host_software;
pub mod icon;
pub mod input_stream;
pub mod journal_writers;
pub mod launch_image;
pub mod launcher;
pub mod launches;
pub mod link_free;
pub mod lock_diagnostics;
pub mod login_session;
pub mod model;
pub mod mount_assembly;
pub mod mutator_events;
pub mod native_packages;
pub mod ordered_parallel;
pub mod outside_text;
pub mod performance;
pub mod pixel_region;
pub mod png;
pub mod privileged_service;
pub mod process_facts;
pub mod process_priority;
pub mod protected_places;
pub mod read_only_view;
pub mod realtime;
pub mod recording_store;
pub mod renderer_protocol;
pub mod repository_apps;
pub mod resource_control;
pub mod root_work;
pub mod runtime_installation;
pub mod runtime_trust;
pub mod rust_toolchain_selector;
pub mod sandbox;
pub mod saved_builds;
pub mod scene;
pub mod scene_primitives;
pub mod service_principal;
pub mod session_control;
pub mod session_filesystems;
pub mod session_provenance;
pub mod session_supervisor;
pub mod shell_protocol;
pub mod socket_end;
pub mod spawner;
pub mod storage_base;
pub mod system;
pub mod system_executables;
pub mod system_fonts;
pub mod test_only_features;
pub mod thread_facts;
pub mod unix_socket;
pub mod user_profile;
pub mod vm_slots;
pub mod widget_inspection;
pub mod window_access;
pub mod window_menu_protocol;

pub use seeddesk_host_paths::{associations, base_directories};
pub use seeddesk_service_wire::{
    camera_portal, network_locations_protocol, obex_protocol, removable_devices_protocol,
    resource_choice, user_service_socket,
};

/// The session's GVfs wire, with the clock its own processes measure a frame
/// exchange's budget on.
pub mod gvfs_protocol {
    pub use seeddesk_service_wire::gvfs_protocol::*;

    /// The named watchdog every session process measures a GVfs frame
    /// exchange on, which a headless test holds.
    pub const FRAME_CLOCK: crate::clock::Watchdog = crate::clock::Watchdog::named("gvfs.frame_io");

    impl FrameClock for crate::clock::Watchdog {
        fn deadline(&self, after: std::time::Duration) -> std::time::Instant {
            crate::clock::Watchdog::deadline(*self, after)
        }

        fn remaining(&self, deadline: std::time::Instant) -> std::time::Duration {
            crate::clock::Watchdog::remaining(*self, deadline)
        }
    }
}

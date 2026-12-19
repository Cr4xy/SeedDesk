//! The root package: the stable broker's native side and the programs built
//! beside it, over the code every SeedDesk program shares in
//! `crates/seeddesk-core`.
//!
//! What stays here is what only the broker, the privileged controller and the
//! recorder run. The modules of the core that root code uses are re-exported
//! one by one under their own names, so root code keeps naming them as
//! `crate::<module>` and `seeddesk::<module>`; nothing else of the core is.

pub mod dedicated_cores;
pub mod desktop_action_command;
pub mod network_service;
pub mod privileged_hid;
pub mod restart_handoff;
#[cfg(test)]
mod restart_handoff_agreement;
// Pure constructors and reference drawing share the contract owner.
#[cfg(test)]
use seeddesk_core::scene_primitives as generation_primitives;

#[cfg(feature = "native")]
pub mod compositor;
#[cfg(feature = "native")]
pub mod input_thread;
#[cfg(feature = "native")]
pub mod protocol_servers;
#[cfg(feature = "native")]
pub mod x_drag_bridge;

pub use seeddesk_core::application_crash;
pub use seeddesk_core::application_frames;
pub use seeddesk_core::application_performance_protocol;
pub use seeddesk_core::authentication;
pub use seeddesk_core::broker_credentials;
pub use seeddesk_core::build_identity;
pub use seeddesk_core::build_identity::build_id;
pub use seeddesk_core::canonical_build;
pub use seeddesk_core::clock;
pub use seeddesk_core::dbus;
pub use seeddesk_core::desktop_observation;
pub use seeddesk_core::desktop_protocol;
pub use seeddesk_core::desktop_service;
pub use seeddesk_core::diagnostics;
pub use seeddesk_core::digest;
pub use seeddesk_core::executable_copy;
pub use seeddesk_core::gate_priority;
pub use seeddesk_core::generation_bundle;
pub use seeddesk_core::host_profiles;
pub use seeddesk_core::host_provider_replacements;
pub use seeddesk_core::host_repairs;
pub use seeddesk_core::host_software;
pub use seeddesk_core::launcher;
pub use seeddesk_core::launches;
pub use seeddesk_core::locations;
pub use seeddesk_core::lock_diagnostics;
pub use seeddesk_core::login_session;
pub use seeddesk_core::model;
pub use seeddesk_core::native_packages;
pub use seeddesk_core::ordered_parallel;
pub use seeddesk_core::performance;
pub use seeddesk_core::png;
pub use seeddesk_core::privileged_service;
pub use seeddesk_core::process_facts;
pub use seeddesk_core::process_priority;
pub use seeddesk_core::recording_store;
pub use seeddesk_core::repository_apps;
pub use seeddesk_core::resource_control;
pub use seeddesk_core::root_work;
pub use seeddesk_core::runtime_installation;
pub use seeddesk_core::runtime_trust;
pub use seeddesk_core::sandbox;
pub use seeddesk_core::saved_builds;
pub use seeddesk_core::scene;
pub use seeddesk_core::session_control;
pub use seeddesk_core::session_filesystems;
pub use seeddesk_core::session_provenance;
pub use seeddesk_core::session_supervisor;
pub use seeddesk_core::shell_protocol;
pub use seeddesk_core::socket_end;
pub use seeddesk_core::spawner;
pub use seeddesk_core::system_executables;
pub use seeddesk_core::system_fonts;
pub use seeddesk_core::unix_socket;
pub use seeddesk_core::vm_slots;
pub use seeddesk_core::widget_inspection;
pub use seeddesk_core::window_access;
pub use seeddesk_core::window_menu_protocol;
// Re-exported at root for controller-compiled sources naming seeddesk::seeddesk_location.
pub use seeddesk_core::seeddesk_location;
pub use seeddesk_core::system::owner_is_immutable_root;
/// The SHA-256 digest of the `Cargo.lock` this package was built from, which
/// the broker's startup record names (`build.rs`).
pub const LOCK_ID: &str = env!("SEEDDESK_LOCK_ID");
/// The status the broker exits with when its start found no room for its
/// program copies, read by the session supervisor.
pub const BROKER_EXIT_NO_ROOM: i32 = 73;
pub use seeddesk_core::system::SEAT_NAME;
pub use seeddesk_core::system::SERVICE_JOURNAL_IDENTIFIER;
pub use seeddesk_core::system::SERVICE_NAME;
pub use seeddesk_core::system::SYSTEMCTL_PATH;
pub use seeddesk_core::system::SYSTEMD_RUN_PATH;
pub use seeddesk_core::system::VT_NUMBER;

pub use seeddesk_core::hid_access;

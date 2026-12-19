//! The isolated controller's admission policy, without a desktop dependency.
include!(concat!(env!("OUT_DIR"), "/locations.rs"));

pub mod clock;
pub mod crash_report;
#[path = "support/digest.rs"]
mod digest;
use seeddesk_root_lock_diagnostics as lock_diagnostics;
pub use seeddesk_root_spawner_interface::launch_mode;
pub mod operation_lock;
pub mod operations;
pub mod process;

pub const KIND: &str = "seeddesk-root-controller-v1";

pub fn operation_allowed(uid: u32, operation: &str) -> bool {
    uid == 0 && matches!(operation, "stop" | "cleanup" | "uninstall" | "crash-report")
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_fixed_account_maintenance_operations_are_admitted() {
        for operation in ["stop", "cleanup", "uninstall", "crash-report"] {
            assert!(super::operation_allowed(0, operation));
            assert!(!super::operation_allowed(1000, operation));
        }
        for operation in [
            "launch",
            "restart",
            "shell",
            "uninstall-account",
            "switch-required",
            "retry-import",
            "finalize-switch",
            "",
        ] {
            assert!(!super::operation_allowed(0, operation));
        }
    }
}

#[cfg(test)]
#[path = "support/host_profile_source.rs"]
mod host_profile_source;
#[path = "support/host_provider_replacements.rs"]
pub mod host_provider_replacements;
#[cfg(test)]
#[path = "support/host_provider_source.rs"]
mod host_provider_source;
// The declaration tests compile the backend registration for its type and
// name and version rules; the uninstaller's database and tool tables, which
// the executable compiles and checks in full, serve nothing here.
#[cfg(test)]
#[allow(dead_code)]
#[path = "support/native_packages.rs"]
mod native_packages;

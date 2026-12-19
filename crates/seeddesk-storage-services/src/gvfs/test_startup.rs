//! Deterministic regressions for the actual kernel bridge startup contract.
use super::*;
use crate::gvfs::startup::{failure, mount_request, Stage};
use seeddesk_core::session_filesystems::{valid_name, Operation};
use std::io;

#[test]
fn bridge_recipe_passes_the_kernel_name_contract_and_is_writable() {
    let Operation::Mount {
        name,
        subtype,
        read_only,
    } = mount_request()
    else {
        panic!("bridge startup must request its kernel mount");
    };
    assert!(valid_name(&name));
    assert_eq!(name, crate::gvfs::startup::BRIDGE_NAME);
    assert_eq!(subtype, "gvfs");
    // Apps save on network shares through the bridge.
    assert!(!read_only);
    // The rejected startup name must remain invalid; repairing the recipe
    // never relaxes the installed name contract.
    assert!(!valid_name("4737667362726964676573656564646573"));
}

#[test]
fn setup_failure_keeps_its_stage_and_real_errno_in_the_snapshot() {
    for (code, kind) in [
        (libc::EACCES, FailureKind::Permission),
        (libc::EBUSY, FailureKind::Busy),
        (libc::ENOENT, FailureKind::Io),
    ] {
        let error =
            anyhow::Error::new(io::Error::from_raw_os_error(code)).context("outer fixture context");
        let failed = failure(Stage::Mount, &error);
        assert_eq!(failed.kind, kind);
        assert_eq!(
            failed.native.as_ref().unwrap(),
            &NativeFailure {
                domain: "posix-errno".into(),
                code,
            }
        );
        assert!(failed
            .message
            .contains("shared filesystem could not be connected"));
        assert!(!failed.message.contains("outer fixture context"));
        let service = shared();
        inject(&service, Event::Failed(failed.clone()));
        let snapshot = service.lock().unwrap().snapshot();
        assert_eq!(
            snapshot.readiness,
            Readiness::Failed {
                failure: failed.clone()
            }
        );
        assert_eq!(snapshot.discovery, Completeness::Failed { failure: failed });
    }
}

#[test]
fn broker_refusal_keeps_its_cause_without_claiming_package_absence() {
    let refusal = anyhow::anyhow!("The filesystem request was refused.");
    let failed = failure(Stage::Mount, &refusal);
    assert_eq!(failed.kind, FailureKind::Io);
    assert_eq!(failed.native, None);
    assert!(failed.message.contains("filesystem could not be connected"));
    assert!(failed
        .message
        .contains("The filesystem request was refused."));
    let service = shared();
    inject(&service, Event::Failed(failed));
    let encoded = serde_json::to_string(&service.lock().unwrap().snapshot()).unwrap();
    assert!(encoded.contains("The filesystem request was refused."));
    let oversized = anyhow::anyhow!("\n\0{}", "x".repeat(wire::MAX_TEXT * 2));
    let bounded = failure(Stage::SpawnOwner, &oversized);
    assert!(bounded.message.len() < wire::MAX_TEXT);
    assert!(bounded.message.chars().all(|c| !c.is_control()));
}

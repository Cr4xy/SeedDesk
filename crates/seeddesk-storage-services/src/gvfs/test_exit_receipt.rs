//! Closed diagnostics preserve evidence without copying backend/user text.
use super::*;
use crate::gvfs::{exit_receipt as receipt, lifecycle as host};
use serde_json::{json, Value};
use std::{cell::RefCell, io, os::unix::process::ExitStatusExt};

fn read(service: &Shared, reason: receipt::Reason) -> Value {
    let encoded = receipt::encode(&service.lock().unwrap(), reason).unwrap();
    assert!(encoded.len() <= receipt::MAX_BYTES);
    serde_json::from_str(&encoded).unwrap()
}

#[test]
fn exit_receipt_has_only_bounded_closed_fields_and_no_backend_text() {
    let service = shared();
    service.lock().unwrap().readiness = Readiness::Starting;
    let starting = read(&service, receipt::Reason::FailedDiscoverRetry);
    assert_eq!(starting["readiness"], "starting");
    assert_eq!(starting["ever_ready"], false);
    assert!(starting["failure"].is_null());
    assert!(starting["component"].is_null());
    assert!(starting["supervisor_status"].is_null());

    inject(&service, lifecycle::ready_event());
    let ready = read(&service, receipt::Reason::EventStreamEnded);
    assert_eq!(ready["readiness"], "ready");
    assert_eq!(ready["ever_ready"], true);
    assert!(ready["failure"].is_null());
    let marker = "SECRET username:password@host/private/object?label=Phone\n".repeat(100);
    for (domain, expected) in [
        ("g-io-error-quark", "gio"),
        ("g-tls-error-quark", "tls"),
        ("linux-wait-status", "linux_wait_status"),
        ("posix-errno", "linux_errno"),
        ("linux-errno", "linux_errno"),
        (marker.as_str(), "other"),
    ] {
        let original = Failure {
            kind: FailureKind::PublishedUnconfirmed,
            message: marker.clone(),
            native: Some(NativeFailure {
                domain: domain.into(),
                code: i32::MIN,
            }),
        };
        let mut model = service.lock().unwrap();
        model.native_receipt.specific = true;
        model.native_receipt.component = Some(host::Component::GvfsDaemon);
        model.native_receipt.status = Some(i32::MAX);
        model.lost(original.clone());
        let encoded = receipt::encode(&model, receipt::Reason::CommandWriteFailed).unwrap();
        assert!(encoded.len() <= receipt::MAX_BYTES);
        for secret in [
            "SECRET",
            "username",
            "password",
            "host/private",
            "Phone",
            "quark",
        ] {
            assert!(!encoded.contains(secret), "diagnostic copied backend text");
        }
        let value: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            value,
            json!({
                "event":"gvfs_owner_exit",
                "service":model.service,
                "reason":"command_write_failed",
                "phase":"serving",
                "readiness":"failed",
                "ever_ready":true,
                "failure":{"specific":true,"kind":"published_unconfirmed",
                    "native":{"domain":expected,"code":i32::MIN}},
                "component":"gvfs_daemon",
                "supervisor_status":i32::MAX
            })
        );
        assert_eq!(model.readiness, Readiness::Failed { failure: original });
    }
    service.lock().unwrap().service = marker;
    assert!(receipt::encode(&service.lock().unwrap(), receipt::Reason::NativeFailed).is_none());
}

#[test]
fn first_native_component_and_failure_survive_later_control_loss() {
    for (component, expected) in [
        (Some(host::Component::PrivateBus), json!("private_bus")),
        (Some(host::Component::GvfsDaemon), json!("gvfs_daemon")),
        (Some(host::Component::Projection), json!("projection")),
        (None, Value::Null),
    ] {
        let service = shared();
        service.lock().unwrap().readiness = Readiness::Starting;
        inject(&service, lifecycle::ready_event());
        let original = host::Component::PrivateBus.failure(9);
        let event = Event::failed(original.clone(), component);
        assert!(event.terminal());
        // Use the private framed event representation, never infer component
        // from message text (the unknown case has identical message bytes).
        let framed = serde_json::to_vec(&event).unwrap();
        inject(&service, serde_json::from_slice(&framed).unwrap());
        inject(
            &service,
            Event::failed(
                host::Component::Projection.failure(256),
                Some(host::Component::Projection),
            ),
        );
        inject(
            &service,
            Event::Failed(Failure::new(FailureKind::Io, "later failure")),
        );
        {
            let mut model = service.lock().unwrap();
            model.control_ended();
            assert_eq!(
                model.readiness,
                Readiness::Failed {
                    failure: original.clone()
                }
            );
        }
        let before_wait = read(&service, receipt::Reason::NativeFailed);
        assert!(before_wait["supervisor_status"].is_null());
        service
            .lock()
            .unwrap()
            .helper_ended(std::process::ExitStatus::from_raw(7 << 8));
        let after_wait = read(&service, receipt::Reason::SupervisorExited);
        assert_eq!(after_wait["component"], expected);
        assert_eq!(
            after_wait["failure"],
            json!({
                "specific":true,"kind":"disconnected",
                "native":{"domain":"linux_wait_status","code":9}
            })
        );
        assert_eq!(after_wait["supervisor_status"], 7 << 8);
        assert_eq!(
            service.lock().unwrap().readiness,
            Readiness::Failed { failure: original }
        );
    }
    let service = shared();
    service.lock().unwrap().control_ended();
    let loss = read(&service, receipt::Reason::EventStreamEnded);
    assert_eq!(loss["failure"]["specific"], false);
    assert!(loss["failure"]["native"].is_null());
    assert!(loss["component"].is_null());
}

#[test]
fn exit_attempts_one_nonblocking_receipt_outside_the_model_lock() {
    for refused in [false, true] {
        let service = shared();
        let before = service.lock().unwrap().snapshot().readiness;
        let order = RefCell::new(Vec::new());
        let result = receipt::finish_exit(
            &service,
            receipt::Reason::FailedDiscoverRetry,
            |message, priority| {
                assert!(service.try_lock().is_ok());
                assert!(message.len() <= receipt::MAX_BYTES);
                assert_eq!(priority, 3);
                order.borrow_mut().push("receipt");
                if refused {
                    Err(io::ErrorKind::WouldBlock.into())
                } else {
                    Ok(())
                }
            },
            |status| {
                assert!(service.try_lock().is_ok());
                assert_eq!(status, 1);
                order.borrow_mut().push("exit");
                "exited"
            },
        );
        assert_eq!(result, "exited");
        assert_eq!(*order.borrow(), ["receipt", "exit"]);
        assert_eq!(service.lock().unwrap().readiness, before);
    }
    let service = shared();
    service.lock().unwrap().service = "invalid".into();
    assert_eq!(
        receipt::finish_exit(
            &service,
            receipt::Reason::SupervisorExited,
            |_, _| panic!("invalid identity must not be logged"),
            |status| status
        ),
        1
    );
}

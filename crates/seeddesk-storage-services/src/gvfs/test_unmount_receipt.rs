//! Native error custody, exact operation correlation and nonblocking diagnostics.
use super::*;
use crate::gvfs::{native, unmount_receipt as receipt};
use serde_json::Value;
use std::{cell::Cell, io, os::unix::net::UnixStream};

fn result(boundary: receipt::Boundary) -> receipt::NativeResult {
    receipt::NativeResult::at(boundary)
}
fn event(
    handle: &Handle,
    ticket: u64,
    failure: Option<Failure>,
    receipt: receipt::NativeResult,
) -> Event {
    Event::Unmounted {
        ticket,
        handle: handle.clone(),
        failure,
        receipt: Some(receipt),
    }
}
fn pending(service: &Shared, handle: &Handle, ticket: u64) -> mpsc::Receiver<Option<Failure>> {
    let (tx, rx) = mpsc::sync_channel(1).unwrap();
    let mut model = service.lock().unwrap();
    model.mounts.get_mut(handle).unwrap().unmounting = true;
    model.pending.insert(
        ticket,
        Pending::Unmount {
            handle: handle.clone(),
            reply: Some(tx),
        },
    );
    rx
}
fn frame(event: Event) -> Event {
    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    wire::write_frame(&mut writer, &event, None, &wire::FRAME_CLOCK).unwrap();
    let (event, descriptor) = wire::read_frame::<Event>(&mut reader).unwrap();
    assert!(descriptor.is_none());
    event
}

#[test]
fn actual_glib_unmount_error_survives_freeing_and_private_frame_without_backend_text() {
    let service = shared();
    let handle = mounted(&service);
    for unknown in [false, true] {
        let (mut failure, fact) = native::unmount_error_for_test(
            unknown,
            0,
            "SECRET user:password@server/private?label=Camera",
        );
        assert_ne!(fact.quark, 0);
        assert_eq!(fact.code, 0);
        assert_eq!(
            fact.domain,
            if unknown {
                receipt::Domain::Other
            } else {
                receipt::Domain::Gio
            }
        );
        assert_eq!(failure.native.as_ref().unwrap().code, fact.code);
        if unknown {
            assert_eq!(
                failure.native.as_ref().unwrap().domain,
                "SECRET-unknown-domain"
            );
        } else {
            assert_eq!(failure.native.as_ref().unwrap().domain, "g-io-error-quark");
        }
        // Deliberately hostile text in both wire fields must stay out of the
        // detached journal record even though the original failure is retained.
        failure.message = "SECRET-credential".repeat(400);
        let rx = pending(&service, &handle, u64::MAX);
        let mut terminal = result(receipt::Boundary::GioFinish);
        terminal.native_error = Some(fact);
        let event = frame(event(&handle, u64::MAX, Some(failure.clone()), terminal));
        let record = receipt::capture(&service.lock().unwrap(), &event).unwrap();
        let encoded = receipt::encode(&record).unwrap();
        assert!(encoded.len() <= receipt::MAX_BYTES);
        for secret in [
            "SECRET",
            "credential",
            "password",
            "server",
            "private",
            "Camera",
            "error-quark",
        ] {
            assert!(!encoded.contains(secret));
        }
        let value: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(value["event"], "gvfs_unmount");
        assert_eq!(value["service"], handle.service);
        assert_eq!(value["mount_id"], handle.id);
        assert_eq!(value["mount_epoch"], handle.epoch);
        assert_eq!(value["ticket"], u64::MAX);
        assert_eq!(value["matched_pending"], true);
        assert_eq!(value["boundary"], "gio_finish");
        assert_eq!(value["native_error"]["quark"], fact.quark);
        assert_eq!(value["native_error"]["code"], 0);
        service.lock().unwrap().event(event);
        assert_eq!(rx.recv().unwrap(), Some(failure));
        assert_eq!(service.lock().unwrap().snapshot().mounts[0].handle, handle);
    }
}

#[test]
fn unmount_diagnostic_sink_runs_once_unlocked_and_cannot_change_completion() {
    for failed in [false, true] {
        let service = shared();
        let handle = mounted(&service);
        let rx = pending(&service, &handle, 7);
        let original = failed.then(busy);
        let calls = Cell::new(0);
        let (terminal, was_ready, effects) = receipt::observe(
            &service,
            event(
                &handle,
                7,
                original.clone(),
                result(if failed {
                    receipt::Boundary::TransitionRejected
                } else {
                    receipt::Boundary::LogicalAliasRelease
                }),
            ),
            |text| {
                calls.set(calls.get() + 1);
                assert!(
                    service.try_lock().is_ok(),
                    "journal sink held the model mutex"
                );
                let value: Value = serde_json::from_str(text).unwrap();
                assert_eq!(value["matched_pending"], true);
                assert!(value["native_error"].is_null());
                Err(io::Error::from(io::ErrorKind::WouldBlock))
            },
        );
        assert!(!terminal && was_ready && effects.is_empty());
        assert_eq!(calls.get(), 1);
        assert_eq!(rx.recv().unwrap(), original);
        assert_eq!(
            service.lock().unwrap().snapshot().mounts.len(),
            usize::from(failed)
        );
        assert_eq!(
            service.lock().unwrap().snapshot().bridge.unwrap().identity,
            77
        );
    }
}

#[test]
fn stale_unmount_receipts_never_certify_or_retire_a_replacement() {
    let service = shared();
    let old = mounted(&service);
    inject(
        &service,
        Event::Gone {
            handle: old.clone(),
        },
    );
    let replacement = mounted(&service);
    assert_ne!(old, replacement);
    let rx = pending(&service, &replacement, 9);
    for (ticket, handle) in [(10, old.clone()), (9, old.clone())] {
        receipt::observe(
            &service,
            event(&handle, ticket, None, result(receipt::Boundary::GioFinish)),
            |text| {
                let value: Value = serde_json::from_str(text).unwrap();
                assert_eq!(value["matched_pending"], false);
                Ok(())
            },
        );
        assert_eq!(
            service.lock().unwrap().snapshot().mounts[0].handle,
            replacement
        );
    }
    assert!(matches!(
        rx.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    assert!(service.lock().unwrap().pending.contains_key(&9));
    let mut foreign = old;
    foreign.service = "99887766554433221100aabbccddeeff0".into();
    receipt::observe(
        &service,
        event(&foreign, 11, None, result(receipt::Boundary::LeaseMissing)),
        |_| panic!("foreign service entered journal"),
    );
    let mut invalid = replacement.clone();
    invalid.id = "SECRET backend-uri".into();
    receipt::observe(
        &service,
        event(&invalid, 12, None, result(receipt::Boundary::LeaseMissing)),
        |_| panic!("invalid identity entered journal"),
    );
    let mut zero_epoch = replacement.clone();
    zero_epoch.epoch = 0;
    receipt::observe(
        &service,
        event(
            &zero_epoch,
            13,
            None,
            result(receipt::Boundary::LeaseMissing),
        ),
        |_| panic!("zero epoch entered journal"),
    );
    assert_eq!(
        service.lock().unwrap().snapshot().mounts[0].handle,
        replacement
    );
    receipt::observe(
        &service,
        event(&replacement, 9, None, result(receipt::Boundary::GioFinish)),
        |text| {
            let value: Value = serde_json::from_str(text).unwrap();
            assert_eq!(value["matched_pending"], true);
            Ok(())
        },
    );
    assert!(rx.recv().unwrap().is_none());
    assert!(service.lock().unwrap().pending.is_empty());
    assert!(service.lock().unwrap().snapshot().mounts.is_empty());
}

//! Admission for native changes and writes on network shares. The model lock
//! is held only to admit and to record the answer; the reply waits outside it
//! for the native helper's terminal event, which a lost helper also delivers.
use super::*;
use std::os::fd::{AsFd, OwnedFd};

/// Changes and writes in flight across all mounts. Each holds a native
/// worker; reads, listings and imports keep the remaining ones.
const MAX_CHANGES: usize = 6;

fn admit(service: &mut Service, object: &ObjectRef) -> Result<u64, Failure> {
    let record = service.mount(&object.mount)?;
    if !record.view.transport.changeable() {
        return Err(Failure::new(
            FailureKind::Unsupported,
            "Files on this device cannot be changed. Import them to a local folder first.",
        ));
    }
    if record.unmounting || !matches!(record.view.readiness, Readiness::Ready) {
        return Err(busy());
    }
    if service.changes.len() >= MAX_CHANGES {
        return Err(Failure::new(
            FailureKind::Limit,
            "Other changes to network shares are still running. Wait for one to finish.",
        ));
    }
    Ok(service.ticket())
}

fn answer(
    shared: &Shared,
    admitted: Result<mpsc::Receiver<Option<Failure>>, Failure>,
) -> ChangeReply {
    let failure = match admitted {
        Err(failure) => Some(failure),
        // The helper answers every admitted ticket, and losing the helper
        // answers all of them, so this wait always ends.
        Ok(rx) => rx.recv().unwrap_or_else(|_| {
            Some(Failure::new(
                FailureKind::Disconnected,
                "The connection service stopped before the change was confirmed. Check the share before trying again.",
            ))
        }),
    };
    ChangeReply {
        service: shared.lock().unwrap().service.clone(),
        failure,
    }
}

pub fn change(shared: &Shared, object: ObjectRef, change: Change) -> ChangeReply {
    let admitted = (|| {
        let mut service = shared.lock().unwrap();
        let ticket = admit(&mut service, &object)?;
        let (tx, rx) = mpsc::sync_channel(1).map_err(io_failure)?;
        service.host.send(Command::Change {
            ticket,
            object: object.clone(),
            change,
        })?;
        service.changes.insert(ticket, (object.mount, tx));
        Ok(rx)
    })();
    answer(shared, admitted)
}

pub fn write(
    shared: &Shared,
    object: ObjectRef,
    length: u64,
    source: Option<OwnedFd>,
) -> ChangeReply {
    let admitted = (|| {
        let source = source.ok_or_else(|| {
            Failure::new(
                FailureKind::Permission,
                "The data for this file did not arrive.",
            )
        })?;
        let mut service = shared.lock().unwrap();
        let ticket = admit(&mut service, &object)?;
        let (tx, rx) = mpsc::sync_channel(1).map_err(io_failure)?;
        let fd = source.as_fd().try_clone_to_owned().map_err(io_failure)?;
        service.host.send_sink(
            Command::Write {
                ticket,
                object: object.clone(),
                length,
            },
            &fd,
        )?;
        service.changes.insert(ticket, (object.mount, tx));
        Ok(rx)
    })();
    answer(shared, admitted)
}

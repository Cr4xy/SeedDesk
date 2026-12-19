//! Reserve ownership before local I/O; snapshots and cancellation stay responsive.
use super::*;
use std::os::fd::{AsFd, OwnedFd};
fn active(i: &Import) -> bool {
    matches!(
        i.state,
        ImportState::Running | ImportState::Cancelling | ImportState::Finishing
    )
}
pub fn start(
    shared: &Shared,
    object: ObjectRef,
    destination: PathBuf,
    directory: Option<OwnedFd>,
) -> Reply {
    let mut service = shared.lock().unwrap();
    let mut reply = service.reply();
    let admission = (|| -> Result<(Handle, Arc<dyn Host>, OwnedFd), Failure> {
        let record = service.mount(&object.mount)?;
        if record.unmounting
            || !record.view.capabilities.native_pull
            || !matches!(record.view.readiness, Readiness::Ready)
        {
            return Err(busy());
        }
        if service.imports.values().filter(|i| active(i)).count() + service.preparing.len() >= 4 {
            return Err(Failure::new(
                FailureKind::Limit,
                "Finish an earlier import before starting another.",
            ));
        }
        let directory = directory.ok_or_else(|| {
            Failure::new(
                FailureKind::Permission,
                "Select a local destination folder for this import.",
            )
        })?;
        // Reserve 76 KiB of escaped path metadata per preparing import before releasing the lock
        // for directory I/O.
        while service.imports.len() + service.preparing.len() >= MAX_IMPORTS
            || !service.metadata_fits((service.preparing.len() + 1) * 76 * 1024)
        {
            let oldest = service
                .imports
                .values()
                .filter(|i| !active(i))
                .min_by_key(|i| i.handle.epoch)
                .map(|i| i.handle.clone())
                .ok_or_else(|| {
                    Failure::new(
                        FailureKind::Limit,
                        "The session import metadata reached its size limit.",
                    )
                })?;
            service.imports.remove(&oldest);
            service.sinks.remove(&oldest);
        }
        let handle = service.identity();
        service.preparing.insert(handle.clone(), object.clone());
        Ok((handle, Arc::clone(&service.host), directory))
    })();
    let (handle, host, directory) = match admission {
        Ok(admission) => admission,
        Err(failure) => {
            reply.failure = Some(failure);
            return reply;
        }
    };
    drop(service);
    let prepared = host.prepare_import(&destination, directory);
    let mut service = shared.lock().unwrap();
    service.preparing.remove(&handle);
    match prepared {
        Err(failure) => reply.failure = Some(failure),
        Ok(sink) => {
            let mut import = Import {
                handle: handle.clone(),
                source: object.clone(),
                destination,
                partial: sink.display.clone(),
                bytes: 0,
                total: None,
                state: ImportState::Running,
                published: false,
            };
            let admitted = (|| -> Result<(), Failure> {
                let record = service.mount(&object.mount)?;
                if record.unmounting || !matches!(record.view.readiness, Readiness::Ready) {
                    return Err(stale());
                }
                let fd = sink.file.as_fd().try_clone_to_owned().map_err(io_failure)?;
                host.send_sink(
                    Command::Pull {
                        handle: handle.clone(),
                        source: object,
                        partial: sink.display.clone(),
                    },
                    &fd,
                )
            })();
            if let Err(failure) = admitted {
                import.state = ImportState::Failed {
                    failure: failure.clone(),
                };
                reply.failure = Some(failure);
            }
            service.sinks.insert(handle.clone(), Arc::new(sink));
            service.imports.insert(handle, import.clone());
            reply.import = Some(import);
        }
    }
    service.changed();
    reply.snapshot = service.snapshot();
    reply
}

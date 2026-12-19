//! Native whole-object Pull into private staging; public progress counts sink bytes only.
use super::native::Native;
use super::*;
use crate::dbus::Value;
use std::{os::fd::OwnedFd, sync::atomic::Ordering};
use tracker_protocol::byte_string;
pub fn pull(native: &Arc<Native>, handle: Handle, source: ObjectRef, sink: Option<OwnedFd>) {
    let mut bytes = 0;
    let mut total = None;
    let mut envelope = None;
    let result = (|| -> Result<(), Failure> {
        let sink = std::fs::File::from(sink.ok_or_else(|| {
            Failure::new(
                FailureKind::Permission,
                "The local import capability is missing.",
            )
        })?);
        let root = native.pull_root.as_ref().map_err(Clone::clone)?;
        let source = native.file(&source)?;
        let bound = endpoint::bound("gvfs.native_pull", 1800);
        let fence = native.endpoint.fence(Arc::clone(&bound))?;
        envelope = Some(Arc::clone(&fence));
        let info = native_info::query(native, source.clone(), endpoint::bound("gvfs.query", 60))?;
        if info.kind != ObjectKind::File {
            return Err(Failure::new(
                FailureKind::Unsupported,
                "Select a regular device file for import.",
            ));
        }
        let expected = info.size;
        native.emit(Event::Progress {
            handle: handle.clone(),
            bytes: 0,
            total: expected,
        });
        let outcome = local_pull::pull(
            root,
            &sink,
            expected,
            |path| {
                let result = (|| -> Result<Option<u64>, Failure> {
                    if native.cancelled.lock().unwrap().contains(&handle) {
                        return Err(Failure::new(
                            FailureKind::Cancelled,
                            "The operation was cancelled; partial local output was kept.",
                        ));
                    }
                    let response = native.endpoint.call(
                        source.clone(),
                        "Pull",
                        vec![
                            byte_string(&source.base),
                            byte_string(path.to_str().map_err(io_failure)?),
                            Value::Bool(true),
                            Value::Uint32(local_pull::COPY_FLAGS as u32),
                            Value::ObjectPath("/".into()),
                            Value::Bool(false),
                        ],
                        endpoint::Kind::Pull,
                        Some(handle.clone()),
                        Arc::clone(&bound),
                    )?;
                    match native.api.check_reply(&response.message) {
                        Err(failure)
                            if failure.kind == FailureKind::Unsupported
                                && failure.native.as_ref().is_some_and(|n| {
                                    n.domain == "g-io-error-quark" && n.code == 15
                                }) =>
                        {
                            // SMB has OpenForRead but no whole-object Pull.
                            // The fallback retains this exact endpoint and
                            // writes only an absent private staging leaf.
                            native_stream::pull(
                                native,
                                source.clone(),
                                &handle,
                                path,
                                expected,
                                Arc::clone(&bound),
                            )
                        }
                        Err(failure) => Err(failure),
                        Ok(()) => Ok(response.total),
                    }
                })();
                // Only the original authenticated terminal (or a positively
                // unstarted call) ends this native envelope. Local sink copy
                // keeps its existing terminal-length bound, without a timer.
                fence.store(true, Ordering::Release);
                match result {
                    Ok(total) => local_pull::NativeOutcome {
                        total,
                        failure: None,
                    },
                    Err(failure) => local_pull::NativeOutcome {
                        total: None,
                        failure: Some(failure),
                    },
                }
            },
            || native.cancelled.lock().unwrap().contains(&handle),
            |bytes, total| {
                native.emit(Event::Progress {
                    handle: handle.clone(),
                    bytes,
                    total,
                })
            },
        );
        bytes = outcome.bytes;
        total = outcome.total;
        if let Some(failure) = outcome.failure {
            return Err(failure);
        }
        Ok(())
    })();
    if let Some(fence) = envelope {
        // Also release on source-preflight/local setup failure before Pull.
        fence.store(true, Ordering::Release);
    }
    native.emit(Event::Pulled {
        handle,
        bytes,
        total,
        failure: result.err(),
    });
}

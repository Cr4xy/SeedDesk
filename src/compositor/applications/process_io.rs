use super::*;
use std::sync::Condvar;

/// The environment entry through which an unprivileged application finds the
/// broker's content-free per-process disk counters.
pub(super) const PROCESS_IO_ACCOUNTING_ENV: &str = "SEEDDESK_PROCESS_IO_ACCOUNTING";

const PROCESS_IO_ACCOUNTING_NAME: &str = crate::locations::PROCESS_IO_ACCOUNTING_NAME;
const PROCESS_IO_SCHEMA: u32 = 1;
const PROCESS_IO_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
/// More processes than any desktop runs; a machine with more is published up
/// to this many, the busiest being as likely as any to be among them.
const MAX_PROCESS_IO_ENTRIES: usize = 16_384;

/// Per-process disk I/O and delay census via the privileged host service, publishing only pid +
/// start_ticks (never names, cmdlines, or paths).
/// Sampled off-loop at <=1 Hz and written to runtime tmpfs to avoid event-loop stalls and
/// disk-write feedback.
pub(super) struct ProcessIoAccounting {
    publication: PathBuf,
    stop: Arc<(Mutex<SampleRequests>, Condvar)>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct SampleRequests {
    stopped: bool,
    requested: bool,
}

impl SampleRequests {
    fn wait(&self, now: Instant, next_sample: Instant) -> Option<Duration> {
        self.requested
            .then(|| next_sample.saturating_duration_since(now))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessIoDocument {
    schema: u32,
    sampled_monotonic_ns: u64,
    available: bool,
    /// False when kernel delay accounting is off (wait ticks read 0 instead of unknown).
    delay_accounting: bool,
    /// The unit of `blkio_delay_ticks` and `start_ticks`.
    clock_ticks_per_second: u64,
    processes: Vec<ProcessIoSample>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessIoSample {
    pid: i32,
    start_ticks: u64,
    read_bytes: u64,
    write_bytes: u64,
    cancelled_write_bytes: u64,
    /// Summed across all threads; main-thread stat omits worker thread I/O waits.
    blkio_delay_ticks: u64,
}

impl ProcessIoAccounting {
    pub(super) fn new(runtime_directory: &Path, session_uid: u32) -> Self {
        crate::privileged_service::refresh_background_ready(session_uid);
        let publication = runtime_directory.join(PROCESS_IO_ACCOUNTING_NAME);
        let stop = Arc::new((Mutex::new(SampleRequests::default()), Condvar::new()));
        publish_unavailable(&publication, session_uid);
        let worker = {
            let publication = publication.clone();
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("process-io".to_owned())
                .spawn(move || publish_until_stopped(&publication, session_uid, &stop))
        };
        let worker = match worker {
            Ok(worker) => Some(worker),
            Err(error) => {
                warn!(
                    event = "process_io_accounting_unavailable",
                    %error,
                    "Task Manager cannot say which process uses the disks"
                );
                publish_unavailable(&publication, session_uid);
                None
            }
        };
        Self {
            publication,
            stop,
            worker,
        }
    }

    #[cfg(test)]
    pub(super) fn unavailable(runtime_directory: &Path) -> Self {
        let publication = runtime_directory.join(PROCESS_IO_ACCOUNTING_NAME);
        publish_unavailable(&publication, unsafe { libc::geteuid() });
        Self {
            publication,
            stop: Arc::new((Mutex::new(SampleRequests::default()), Condvar::new())),
            worker: None,
        }
    }

    pub(super) fn publication(&self) -> &Path {
        &self.publication
    }

    pub(super) fn request(&self) {
        let (requests, wake) = &*self.stop;
        if let Ok(mut requests) = requests.lock() {
            requests.requested = true;
            wake.notify_one();
        }
    }
}

impl Drop for ProcessIoAccounting {
    fn drop(&mut self) {
        let (stopped, wake) = &*self.stop;
        if let Ok(mut stopped) = stopped.lock() {
            stopped.stopped = true;
        }
        wake.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn publish_until_stopped(
    publication: &Path,
    session_uid: u32,
    stop: &(Mutex<SampleRequests>, Condvar),
) {
    let (stopped, wake) = stop;
    let mut failed = false;
    let mut next_sample = crate::clock::behaviour();
    loop {
        let Ok(mut requests) = stopped.lock() else {
            return;
        };
        loop {
            if requests.stopped {
                return;
            }
            let wait = requests.wait(crate::clock::behaviour(), next_sample);
            if wait == Some(Duration::ZERO) {
                break;
            }
            requests = if let Some(remaining) = wait {
                seeddesk_wait::wait_condvar_until(
                    wake,
                    requests,
                    &seeddesk_wait::Once::after(remaining),
                    |requests| {
                        requests.stopped
                            || requests.wait(crate::clock::behaviour(), next_sample)
                                == Some(Duration::ZERO)
                    },
                )
                .0
            } else {
                let Ok(requests) = wake.wait(requests) else {
                    return;
                };
                requests
            };
        }
        requests.requested = false;
        drop(requests);
        crate::privileged_service::refresh_background_ready(session_uid);
        let written = crate::privileged_service::process_io()
            .context("obtain the fixed service's process I/O census")
            .and_then(|bytes| decode_census(&bytes))
            .and_then(|document| {
                serde_json::to_vec(&document).context("encode per-process disk counters")
            })
            .and_then(|contents| replace_account_publication(publication, &contents, session_uid));
        if written.is_err() {
            publish_unavailable(publication, session_uid);
        }
        match written {
            Ok(()) if failed => {
                failed = false;
                info!(
                    event = "process_io_accounting_publication_restored",
                    "Task Manager can say which process uses the disks again"
                );
            }
            Ok(()) => {}
            Err(error) if !failed => {
                failed = true;
                warn!(
                    event = "process_io_accounting_publication_failed",
                    error = %format_args!("{error:#}"),
                    "Task Manager cannot say which process uses the disks"
                );
            }
            Err(_) => {}
        }
        next_sample = crate::clock::behaviour() + PROCESS_IO_SAMPLE_INTERVAL;
    }
}

fn publish_unavailable(publication: &Path, session_uid: u32) {
    let document = ProcessIoDocument {
        schema: PROCESS_IO_SCHEMA,
        sampled_monotonic_ns: monotonic_nanos(),
        available: false,
        delay_accounting: false,
        clock_ticks_per_second: clock_ticks_per_second(),
        processes: Vec::new(),
    };
    if let Err(error) = serde_json::to_vec(&document)
        .context("encode per-process disk counters")
        .and_then(|contents| replace_account_publication(publication, &contents, session_uid))
    {
        warn!(
            event = "process_io_accounting_publication_failed",
            error = %format_args!("{error:#}"),
            "Task Manager cannot say which process uses the disks"
        );
    }
}

fn clock_ticks_per_second() -> u64 {
    // SAFETY: sysconf only reads a configuration value.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(ticks)
        .ok()
        .filter(|ticks| *ticks > 0)
        .unwrap_or(100)
}

fn decode_census(bytes: &[u8]) -> Result<ProcessIoDocument> {
    let document: ProcessIoDocument =
        serde_json::from_slice(bytes).context("decode fixed I/O census")?;
    ensure!(
        document.schema == PROCESS_IO_SCHEMA && document.clock_ticks_per_second > 0,
        "unsupported I/O census schema or clock"
    );
    ensure!(
        document.processes.len() <= MAX_PROCESS_IO_ENTRIES
            && document.processes.iter().all(|process| process.pid > 0)
            && (document.available || document.processes.is_empty()),
        "invalid I/O census entries"
    );
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_census_wait_has_no_deadline_without_an_observer_request() {
        let now = crate::clock::behaviour();
        let mut requests = SampleRequests::default();
        assert_eq!(requests.wait(now, now), None);
        requests.requested = true;
        assert_eq!(requests.wait(now, now), Some(Duration::ZERO));
        let next = now + PROCESS_IO_SAMPLE_INTERVAL;
        assert_eq!(requests.wait(now, next), Some(PROCESS_IO_SAMPLE_INTERVAL));
        assert_eq!(requests.wait(next, next), Some(Duration::ZERO));
        requests.requested = false;
        assert_eq!(requests.wait(next, next), None);
    }

    #[test]
    fn fixed_census_rejects_content_and_an_unavailable_census_with_entries() {
        let sample = r#"{"schema":1,"sampled_monotonic_ns":10,"available":true,"delay_accounting":true,"clock_ticks_per_second":100,"processes":[{"pid":7,"start_ticks":4,"read_bytes":8,"write_bytes":9,"cancelled_write_bytes":2,"blkio_delay_ticks":3}]}"#;
        assert_eq!(
            decode_census(sample.as_bytes()).unwrap().processes[0].read_bytes,
            8
        );
        assert!(decode_census(
            sample
                .replace("\"pid\":7", "\"name\":\"secret\",\"pid\":7")
                .as_bytes()
        )
        .is_err());
        assert!(decode_census(
            sample
                .replace("\"available\":true", "\"available\":false")
                .as_bytes()
        )
        .is_err());
    }

    #[test]
    fn a_session_without_accounting_publishes_that_it_has_none() {
        let runtime = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(
            runtime.path().join(PROCESS_IO_ACCOUNTING_NAME),
            "stale login census",
        )
        .unwrap();
        let accounting = ProcessIoAccounting::unavailable(runtime.path());
        let document: serde_json::Value =
            serde_json::from_slice(&fs::read(accounting.publication()).unwrap()).unwrap();
        assert_eq!(document["available"], false);
        assert_eq!(document["schema"], PROCESS_IO_SCHEMA);
        assert!(document["processes"].as_array().unwrap().is_empty());
        let metadata = fs::metadata(accounting.publication()).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
    }

    #[test]
    fn census_replaces_a_public_file_with_account_only_permissions() {
        let runtime = tempfile::tempdir().unwrap();
        let publication = runtime.path().join(PROCESS_IO_ACCOUNTING_NAME);
        seeddesk_atomic_file::write(&publication, b"old public census").unwrap();
        fs::set_permissions(&publication, fs::Permissions::from_mode(0o644)).unwrap();
        let uid = unsafe { libc::geteuid() };
        replace_account_publication(&publication, b"new census", uid).unwrap();
        let metadata = fs::metadata(&publication).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(metadata.uid(), uid);
        assert_eq!(fs::read(publication).unwrap(), b"new census");
    }
}

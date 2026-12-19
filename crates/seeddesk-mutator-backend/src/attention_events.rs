//! Publish the attention model independently of any particular consumer.
use seeddesk_core::{
    lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode},
    mutator_events::{Publisher, Snapshot},
};
use std::{
    fs::OpenOptions,
    os::fd::AsFd,
    path::Path,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

struct Wanted {
    snapshot: Option<Snapshot>,
    leaving: bool,
}
struct Shared {
    wanted: Mutex<Wanted>,
    wake: Option<seeddesk_wait::Wake>,
}
impl Shared {
    fn notify(&self) {
        if let Some(wake) = &self.wake {
            let _ = wake.wake();
        }
    }
}
pub struct AttentionEvents {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl AttentionEvents {
    pub fn inert() -> Self {
        Self {
            shared: Arc::new(Shared {
                wanted: Mutex::new(Wanted {
                    snapshot: None,
                    leaving: false,
                }),
                wake: None,
            }),
            worker: None,
        }
    }
    pub fn start(state: &Path) -> Self {
        let mut owner = Self::inert();
        let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) else {
            return owner;
        };
        let Ok(wake) = seeddesk_wait::Wake::new() else {
            return owner;
        };
        owner.shared = Arc::new(Shared {
            wanted: Mutex::new(Wanted {
                snapshot: None,
                leaving: false,
            }),
            wake: Some(wake),
        });
        let identity = seeddesk_core::digest::hex(seeddesk_core::digest::sha256(
            state.as_os_str().as_encoded_bytes(),
        ));
        let path = seeddesk_core::mutator_events::directory(Path::new(&home))
            .join(format!("{}.sock", &identity[..32]));
        let source_state = state.to_path_buf();
        let lock_path = state.join("attention-publisher.lock");
        let shared = owner.shared.clone();
        owner.worker = thread::Builder::new()
            .name("mutator-attention".into())
            .spawn(move || {
                let wake = shared
                    .wake
                    .as_ref()
                    .expect("started attention publisher owns a wake");
                let mut lease = None;
                let mut publisher = None;
                loop {
                    let _ = wake.clear();
                    let wanted = shared
                        .wanted
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    if wanted.leaving {
                        break;
                    }
                    let snapshot = wanted.snapshot;
                    drop(wanted);
                    if lease.is_none() {
                        lease = claim(&lock_path);
                    }
                    if lease.is_some() {
                        if publisher.is_none() {
                            publisher =
                                Publisher::bind_for_store(path.clone(), source_state.clone()).ok();
                        }
                        if let (Some(publisher), Some(snapshot)) = (&mut publisher, snapshot) {
                            if let Err(error) = publisher.reconcile(snapshot) {
                                eprintln!("mutator_attention_publication_failed: {error}");
                            }
                        }
                    }
                    let mut watched = vec![(wake.as_fd(), seeddesk_wait::Interest::Readable)];
                    if let Some(publisher) = &publisher {
                        watched.push((publisher.listener_fd(), seeddesk_wait::Interest::Readable));
                        watched.extend(
                            publisher
                                .reader_fds()
                                .map(|fd| (fd, seeddesk_wait::Interest::Readable)),
                        );
                    }
                    let wait = if lease.is_some() && publisher.is_some() {
                        seeddesk_wait::first_ready(&watched, &seeddesk_wait::Forever)
                    } else {
                        // Kernel flock release has no fd notification; retry once
                        // a second until this window acquires the lease or exits.
                        let retry = seeddesk_wait::Once::after(Duration::from_secs(1));
                        seeddesk_wait::first_ready(&watched, &retry)
                    };
                    if wait.is_err() {
                        break;
                    }
                }
                // Close subscribers before releasing the publishing lease.
                drop(publisher);
                drop(lease);
            })
            .ok();
        owner
    }
    /// The snapshot this window last asked to publish.
    #[cfg(any(test, feature = "test-support"))]
    pub fn published(&self) -> Option<Snapshot> {
        self.shared
            .wanted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .snapshot
    }
    pub fn publish(&self, snapshot: Snapshot) {
        let mut wanted = self
            .shared
            .wanted
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if wanted.snapshot != Some(snapshot) {
            wanted.snapshot = Some(snapshot);
            drop(wanted);
            self.shared.notify();
        }
    }
}
fn claim(path: &Path) -> Option<HeldFlock> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .ok()?;
    HeldFlock::acquire(
        file,
        LockMode::Exclusive,
        true,
        CrossProcessLockPurpose::MutatorAttentionPublisher,
    )
    .ok()?
    .ok()
}

impl Drop for AttentionEvents {
    fn drop(&mut self) {
        self.shared
            .wanted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .leaving = true;
        self.shared.notify();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_publisher_owns_each_store_and_exiting_hands_it_on() {
        seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("publisher.lock");
            let first = claim(&path).unwrap();
            assert!(claim(&path).is_none());
            let _fork = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
            drop(first);
            assert!(claim(&path).is_some());
        });
    }

    #[test]
    fn publisher_wakes_immediately_for_new_subscribers() {
        let home = tempfile::tempdir().unwrap();
        let socket_path =
            seeddesk_core::mutator_events::directory(home.path()).join("wake-test.sock");
        let mut publisher = Publisher::bind(socket_path).unwrap();
        let waiting = Snapshot {
            waiting: 1,
            eligible: 2,
            ..Snapshot::default()
        };
        publisher.reconcile(waiting).unwrap();
        assert!(
            !seeddesk_wait::ready(
                publisher.listener_fd(),
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Now
            )
            .unwrap(),
            "idle listener must not report readable before a subscriber connects"
        );
        let mut subscriber = seeddesk_core::mutator_events::Subscriber::below(home.path());
        assert_eq!(subscriber.poll().unwrap(), Snapshot::default());
        assert!(
            seeddesk_wait::ready(
                publisher.listener_fd(),
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Now
            )
            .unwrap(),
            "connecting subscriber must immediately wake the publisher listener fd"
        );
        publisher.reconcile(waiting).unwrap();
        assert_eq!(subscriber.poll().unwrap(), waiting);
    }
}

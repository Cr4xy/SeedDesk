use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

type Observation = Result<Vec<WorktreeStorageLocation>>;

struct ReadyGuard(Arc<AtomicBool>);

impl Drop for ReadyGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
        crate::events::notify();
    }
}

/// Git topology discovery and filesystem capacity reads can both wait. Keep
/// one observation off Wayland, including while a settings change supersedes it.
pub(super) struct WorkspaceSpaceProbe {
    next_check: Option<Instant>,
    revision: u64,
    pending: Option<(u64, seeddesk_wait::Receiver<Observation>, Arc<AtomicBool>)>,
}

impl WorkspaceSpaceProbe {
    pub(super) fn new() -> Self {
        Self {
            next_check: Some(seeddesk_core::clock::behaviour()),
            revision: 0,
            pending: None,
        }
    }

    pub(super) fn refresh_now(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.check_soon();
    }

    pub(super) fn check_soon(&mut self) {
        self.next_check = Some(seeddesk_core::clock::behaviour());
    }

    pub(super) fn stop(&mut self) {
        self.next_check = None;
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        if self.pending.is_none() {
            self.next_check
        } else {
            None
        }
    }

    pub(super) fn is_due(&self, now: Instant) -> bool {
        self.pending.is_none() && self.next_check.is_some_and(|next| now >= next)
    }

    pub(super) fn is_ready(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|(_, _, ready)| ready.load(Ordering::Acquire))
    }

    pub(super) fn is_ready_or_due(&self, now: Instant) -> bool {
        self.is_ready() || self.is_due(now)
    }

    pub(super) fn request(
        &mut self,
        inspect: impl FnOnce() -> Observation + Send + 'static,
    ) -> Result<()> {
        ensure!(
            self.pending.is_none(),
            "a storage observation is already running"
        );
        let (sender, receiver) =
            seeddesk_wait::sync_channel(1).context("prepare workspace capacity observation")?;
        let ready = Arc::new(AtomicBool::new(false));
        let worker_ready = Arc::clone(&ready);
        thread::Builder::new()
            .name("mutator-storage-space".to_owned())
            .spawn(move || {
                let _guard = ReadyGuard(worker_ready);
                let _ = sender.send(inspect());
            })
            .context("start workspace capacity observation")?;
        self.pending = Some((self.revision, receiver, ready));
        Ok(())
    }

    #[cfg(test)]
    fn await_answer(&self, bound: &impl seeddesk_wait::Bound) {
        if let Some((_, receiver, _)) = &self.pending {
            seeddesk_wait::ready(receiver, seeddesk_wait::Interest::Readable, bound)
                .expect("wait for the storage worker");
        }
    }

    pub(super) fn poll(&mut self, now: Instant) -> Option<Observation> {
        let (revision, receiver, _) = self.pending.as_ref()?;
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!(
                "workspace capacity observation stopped before answering"
            )),
        };
        let current = *revision == self.revision;
        self.pending = None;
        if !current {
            return None;
        }
        // Pace from completion: a slow check must not make the next one
        // immediately due and keep launching subprocesses without a break.
        self.next_check = result
            .is_ok()
            .then_some(now + WORKSPACE_SPACE_POLL_INTERVAL);
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::TEST_LOADED_PROCESS_DEADLINE;

    fn await_observation(probe: &mut WorkspaceSpaceProbe) -> Observation {
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
        loop {
            if let Some(result) = probe.poll(seeddesk_core::clock::behaviour()) {
                return result;
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "storage worker did not answer"
            );
            probe.await_answer(&|| seeddesk_test_seal::hang_guard::remaining(deadline));
        }
    }

    #[test]
    fn a_held_storage_check_never_blocks_polling_or_starts_another_worker() {
        let mut probe = WorkspaceSpaceProbe::new();
        let (release, held) = mpsc::channel();
        let (started, entered) = mpsc::channel();
        probe
            .request(move || {
                started.send(()).unwrap();
                held.recv_timeout(TEST_LOADED_PROCESS_DEADLINE).unwrap();
                Ok(Vec::new())
            })
            .unwrap();
        entered.recv_timeout(TEST_LOADED_PROCESS_DEADLINE).unwrap();
        for _ in 0..100 {
            probe.check_soon();
            assert!(probe.poll(seeddesk_core::clock::behaviour()).is_none());
            assert!(!probe.is_due(seeddesk_core::clock::behaviour() + Duration::from_secs(60)));
        }
        assert!(probe
            .request(|| panic!("duplicate storage worker"))
            .is_err());
        release.send(()).unwrap();
        assert!(await_observation(&mut probe).unwrap().is_empty());
        assert!(!probe.is_due(seeddesk_core::clock::behaviour()));
        assert!(probe.is_due(seeddesk_core::clock::behaviour() + WORKSPACE_SPACE_POLL_INTERVAL));
    }

    #[test]
    fn settings_changes_discard_an_old_failure_without_overlapping_workers() {
        let mut probe = WorkspaceSpaceProbe::new();
        let (release, held) = mpsc::channel();
        probe
            .request(move || {
                held.recv_timeout(TEST_LOADED_PROCESS_DEADLINE).unwrap();
                bail!("old storage is gone")
            })
            .unwrap();
        probe.refresh_now();
        assert!(!probe.is_due(seeddesk_core::clock::behaviour()));
        release.send(()).unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
        while !probe.is_due(seeddesk_core::clock::behaviour()) {
            assert!(probe.poll(seeddesk_core::clock::behaviour()).is_none());
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "superseded worker did not finish"
            );
            probe.await_answer(&|| seeddesk_test_seal::hang_guard::remaining(deadline));
        }
        probe.request(|| Ok(Vec::new())).unwrap();
        assert!(await_observation(&mut probe).is_ok());
    }

    #[test]
    fn a_failed_storage_check_is_reported_once_until_explicitly_refreshed() {
        let mut probe = WorkspaceSpaceProbe::new();
        probe.request(|| bail!("storage unavailable")).unwrap();
        assert!(await_observation(&mut probe).is_err());
        assert!(probe.poll(seeddesk_core::clock::behaviour()).is_none());
        assert!(!probe.is_due(seeddesk_core::clock::behaviour() + Duration::from_secs(60)));
        probe.refresh_now();
        assert!(probe.is_due(seeddesk_core::clock::behaviour()));
    }
}

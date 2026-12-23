//! Wakes the window's loop from a worker whose answer is ready, so the window takes it at once
//! instead of at its next beat.
use std::sync::{Arc, Mutex, PoisonError};

type Ring = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Bell {
    ring: Option<Ring>,
    /// It was rung before there was a loop to wake.
    missed: bool,
}

/// Cloned into every worker. Workers start before the window has a loop to wake, so a ring that
/// comes too early is kept for the moment the loop is there.
#[derive(Clone, Default)]
pub struct Wake(Arc<Mutex<Bell>>);

impl Wake {
    fn bell(&self) -> std::sync::MutexGuard<'_, Bell> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn install(&self, ring: impl Fn() + Send + Sync + 'static) {
        let ring: Ring = Arc::new(ring);
        let missed = {
            let mut bell = self.bell();
            bell.ring = Some(ring.clone());
            std::mem::take(&mut bell.missed)
        };
        if missed {
            ring();
        }
    }

    pub fn ring(&self) {
        let ring = {
            let mut bell = self.bell();
            bell.missed |= bell.ring.is_none();
            bell.ring.clone()
        };
        if let Some(ring) = ring {
            ring();
        }
    }

    /// [`Wake::ring`] as what a task runs once its answer is there.
    pub fn ringer(&self) -> impl FnOnce() + Send + 'static {
        let wake = self.clone();
        move || wake.ring()
    }
}

#[cfg(test)]
mod tests {
    use super::Wake;
    use std::sync::mpsc;

    #[test]
    fn a_worker_that_finishes_before_the_loop_exists_still_wakes_it() {
        let wake = Wake::default();
        let worker = wake.clone();
        std::thread::spawn(move || worker.ring()).join().unwrap();
        let (rung, heard) = mpsc::channel();
        wake.install(move || rung.send(()).unwrap());
        heard.try_recv().expect("the early ring was kept");
        assert!(heard.try_recv().is_err(), "and heard once");
        wake.ring();
        heard
            .try_recv()
            .expect("a later ring goes straight through");
    }
}

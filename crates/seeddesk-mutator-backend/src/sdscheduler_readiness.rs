//! Tracks SDScheduler --service readiness via systemd-style READY=1 on NOTIFY_SOCKET. Because the
//! service binds its socket before multi-second startup finishes, builds wait on this event instead
//! of polling or deadlines and fail at once if the service exits.

use std::sync::{Arc, Mutex, PoisonError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchedulerPhase {
    /// The supervisor has not looked yet: it decides at once whether another
    /// service already serves the socket or starts its own.
    Looking,
    /// Another SDScheduler already owns the socket or NOTIFY_SOCKET could not be created, so
    /// callers probe the service directly instead of waiting here.
    Unwatched,
    Starting {
        pid: u32,
    },
    Ready {
        pid: u32,
    },
    /// The process the guardian started ended, or could not be started; the
    /// supervisor starts another after a pause.
    Ended {
        why: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchedulerWait {
    /// It takes requests, or the guardian does not watch it.
    Ready,
    Down(String),
    Stopped,
}

#[derive(Debug)]
pub struct SchedulerReadiness {
    state: Mutex<State>,
    /// How many waits found the service not ready and began waiting, for
    /// whoever needs to know that a wait is in progress before changing the
    /// phase it waits on.
    begun: seeddesk_wait::Shared<u64>,
}

#[derive(Debug)]
struct State {
    phase: SchedulerPhase,
    /// One flag per wait in progress, each raised and dropped at the next
    /// change.
    waiting: Vec<Arc<seeddesk_wait::Flag>>,
}

impl Default for SchedulerReadiness {
    fn default() -> Self {
        Self::new()
    }
}

impl SchedulerReadiness {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                phase: SchedulerPhase::Looking,
                waiting: Vec::new(),
            }),
            begun: seeddesk_wait::Shared::new(0),
        }
    }

    pub fn phase(&self) -> SchedulerPhase {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .phase
            .clone()
    }

    /// Wait until `count` waits in all have found the service not ready and
    /// begun waiting for it.
    pub fn wait_until_begun(&self, count: u64) {
        self.begun
            .wait_until(&seeddesk_wait::Forever, |begun| *begun >= count);
    }

    pub fn set(&self, phase: SchedulerPhase) {
        let woken = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.phase == phase {
                return;
            }
            state.phase = phase;
            std::mem::take(&mut state.waiting)
        };
        for flag in woken {
            flag.raise();
        }
    }

    /// Waits until the service is ready/unwatched, down, or one of stops is raised. Calls waiting
    /// once with the initial phase only if not already ready on the first check.
    pub fn wait_until_ready(
        &self,
        stops: &[&seeddesk_wait::Flag],
        waiting: impl FnOnce(&SchedulerPhase),
    ) -> SchedulerWait {
        let mut waiting = Some(waiting);
        loop {
            if stops.iter().any(|stop| stop.is_raised()) {
                return SchedulerWait::Stopped;
            }
            let changed = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                match &state.phase {
                    SchedulerPhase::Ready { .. } | SchedulerPhase::Unwatched => {
                        return SchedulerWait::Ready
                    }
                    SchedulerPhase::Ended { why } => {
                        return SchedulerWait::Down(format!(
                        "SDScheduler is not running: {why}. The guardian starts it again shortly."
                    ))
                    }
                    SchedulerPhase::Looking | SchedulerPhase::Starting { .. } => {}
                }
                let flag = match seeddesk_wait::Flag::new() {
                    Ok(flag) => Arc::new(flag),
                    Err(error) => {
                        return SchedulerWait::Down(format!(
                            "SeedDesk could not wait for SDScheduler to start: {error}"
                        ))
                    }
                };
                state.waiting.push(Arc::clone(&flag));
                if let Some(waiting) = waiting.take() {
                    waiting(&state.phase);
                    self.begun.update(|begun| *begun += 1);
                }
                flag
            };
            let mut descriptors = vec![(
                std::os::fd::AsFd::as_fd(changed.as_ref()),
                seeddesk_wait::Interest::Readable,
            )];
            descriptors.extend(stops.iter().map(|stop| {
                (
                    std::os::fd::AsFd::as_fd(*stop),
                    seeddesk_wait::Interest::Readable,
                )
            }));
            if let Err(error) = seeddesk_wait::first_ready(&descriptors, &seeddesk_wait::Forever) {
                return SchedulerWait::Down(format!(
                    "SeedDesk could not wait for SDScheduler to start: {error}"
                ));
            }
        }
    }
}

pub fn says_ready(datagram: &[u8]) -> bool {
    datagram
        .split(|byte| *byte == b'\n')
        .any(|line| line == b"READY=1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    fn waiting_thread(
        readiness: &Arc<SchedulerReadiness>,
        stop: &Arc<seeddesk_wait::Flag>,
    ) -> (
        mpsc::Receiver<SchedulerPhase>,
        thread::JoinHandle<SchedulerWait>,
    ) {
        let (said, waits_for) = mpsc::channel();
        let readiness = Arc::clone(readiness);
        let stop = Arc::clone(stop);
        let handle = thread::spawn(move || {
            readiness.wait_until_ready(&[stop.as_ref()], |phase| {
                said.send(phase.clone()).unwrap();
            })
        });
        (waits_for, handle)
    }

    #[test]
    fn a_wait_lasts_through_a_long_startup_and_ends_when_the_service_says_it_is_ready() {
        let readiness = Arc::new(SchedulerReadiness::new());
        let stop = Arc::new(seeddesk_wait::Flag::new().unwrap());
        let (waits_for, handle) = waiting_thread(&readiness, &stop);
        // The wait registered before saying why, so every change below is
        // one it hears; none but the last lets it end with Ready.
        assert_eq!(waits_for.recv().unwrap(), SchedulerPhase::Looking);
        readiness.set(SchedulerPhase::Starting { pid: 7 });
        // The first process ended while starting and the next one starts:
        // a wait that began before either is not ended by the restart's
        // own start.
        readiness.set(SchedulerPhase::Starting { pid: 8 });
        readiness.set(SchedulerPhase::Ready { pid: 8 });
        assert_eq!(handle.join().unwrap(), SchedulerWait::Ready);
        assert!(
            waits_for.try_recv().is_err(),
            "a wait says once what it waits for"
        );
    }

    #[test]
    fn a_service_that_ends_while_starting_fails_the_wait_with_why() {
        let readiness = Arc::new(SchedulerReadiness::new());
        let stop = Arc::new(seeddesk_wait::Flag::new().unwrap());
        readiness.set(SchedulerPhase::Starting { pid: 9 });
        let (waits_for, handle) = waiting_thread(&readiness, &stop);
        waits_for.recv().unwrap();
        readiness.set(SchedulerPhase::Ended {
            why: "it ended with exit status 1 before it took requests".to_owned(),
        });
        assert_eq!(
            handle.join().unwrap(),
            SchedulerWait::Down(
                "SDScheduler is not running: it ended with exit status 1 before it took requests. \
                 The guardian starts it again shortly."
                    .to_owned()
            )
        );
    }

    #[test]
    fn a_service_that_is_down_fails_the_wait_at_once() {
        let readiness = SchedulerReadiness::new();
        let stop = seeddesk_wait::Flag::new().unwrap();
        readiness.set(SchedulerPhase::Ended {
            why: "it could not be started: No such file or directory".to_owned(),
        });
        let mut said = false;
        assert_eq!(
            readiness.wait_until_ready(&[&stop], |_| said = true),
            SchedulerWait::Down(
                "SDScheduler is not running: it could not be started: No such file or directory. \
                 The guardian starts it again shortly."
                    .to_owned()
            )
        );
        assert!(!said, "a service that is down is no reason to wait");
    }

    #[test]
    fn a_ready_service_or_an_unwatched_one_needs_no_wait() {
        let readiness = SchedulerReadiness::new();
        let stop = seeddesk_wait::Flag::new().unwrap();
        for phase in [SchedulerPhase::Ready { pid: 3 }, SchedulerPhase::Unwatched] {
            readiness.set(phase);
            let mut said = false;
            assert_eq!(
                readiness.wait_until_ready(&[&stop], |_| said = true),
                SchedulerWait::Ready
            );
            assert!(!said);
        }
    }

    #[test]
    fn raising_a_stop_ends_a_wait_for_a_service_still_starting() {
        let readiness = Arc::new(SchedulerReadiness::new());
        let stop = Arc::new(seeddesk_wait::Flag::new().unwrap());
        readiness.set(SchedulerPhase::Starting { pid: 5 });
        let (waits_for, handle) = waiting_thread(&readiness, &stop);
        waits_for.recv().unwrap();
        stop.raise();
        assert_eq!(handle.join().unwrap(), SchedulerWait::Stopped);
    }

    #[test]
    fn only_an_exact_ready_assignment_says_ready() {
        assert!(says_ready(b"READY=1"));
        assert!(says_ready(b"STATUS=starting\nREADY=1\n"));
        for datagram in [
            b"READY=10".as_slice(),
            b"NOT_READY=1",
            b" READY=1",
            b"READY=1\0",
            b"STATUS=READY=1",
            b"",
        ] {
            assert!(!says_ready(datagram), "{datagram:?}");
        }
    }
}

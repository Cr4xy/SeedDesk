//! Native observation custody shared by the standing portal helper and the
//! replaceable generation. No permissions or media producers live here.
use crate::camera_pipewire::{record_progress, Progress};
use seeddesk_core::camera_portal::CameraBackendStatus;
use std::{
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    sync::{Arc, Mutex},
};

pub struct Wake(seeddesk_wait::Wake);
impl Wake {
    pub fn new() -> io::Result<Arc<Self>> {
        Ok(Arc::new(Self(seeddesk_wait::Wake::new()?)))
    }
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
    pub fn signal(&self) {
        // EAGAIN means the coalesced counter is already readable. Notifications
        // never wait, allocate, or call back into a consumer.
        let _ = self.0.wake();
    }
    pub fn drain(&self) {
        let _ = self.0.clear();
    }
}
#[cfg(not(test))]
fn drain_runtime(fd: BorrowedFd<'_>) -> Result<bool, ()> {
    let mut bytes = [0_u8; 4096];
    let mut relevant = false;
    for _ in 0..8 {
        let read = unsafe { libc::read(fd.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
        if read < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if read <= 0 {
            break;
        }
        relevant |= runtime_events(&bytes[..read as usize])?;
    }
    Ok(relevant)
}

fn runtime_events(bytes: &[u8]) -> Result<bool, ()> {
    let mut cursor = 0_usize;
    let mut relevant = false;
    while cursor < bytes.len() {
        if bytes.len() - cursor < 16 {
            return Err(());
        }
        let mask = u32::from_ne_bytes(
            bytes[cursor + 4..cursor + 8]
                .try_into()
                .expect("inotify mask"),
        );
        let len = u32::from_ne_bytes(
            bytes[cursor + 12..cursor + 16]
                .try_into()
                .expect("inotify length"),
        ) as usize;
        let Some(next) = cursor
            .checked_add(16)
            .and_then(|start| start.checked_add(len))
            .filter(|next| *next <= bytes.len())
        else {
            return Err(());
        };
        if mask
            & (libc::IN_Q_OVERFLOW
                | libc::IN_DELETE_SELF
                | libc::IN_MOVE_SELF
                | libc::IN_IGNORED
                | libc::IN_UNMOUNT)
            != 0
        {
            return Err(());
        }
        let name = &bytes[cursor + 16..next];
        let name = &name[..name.iter().position(|b| *b == 0).unwrap_or(name.len())];
        relevant |= name == b"pipewire-0";
        cursor = next;
    }
    Ok(relevant)
}

#[cfg(not(test))]
pub struct Observer {
    pub native: Arc<Mutex<crate::camera_pipewire::CameraPipeWire>>,
    cache: Arc<Cache>,
    stop: Arc<Wake>,
    wake: Arc<Wake>,
    valid: Arc<std::sync::atomic::AtomicBool>,
}
#[cfg(not(test))]
impl Observer {
    pub fn new(wake: Arc<Wake>) -> io::Result<Self> {
        let native = Arc::new(Mutex::new(
            crate::camera_pipewire::CameraPipeWire::for_current_session(),
        ));
        let cache = Arc::new(Cache::default());
        let stop = Wake::new()?;
        let worker_native = native.clone();
        let worker_cache = cache.clone();
        let worker_stop = stop.clone();
        let worker_wake = wake.clone();
        let valid = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let worker_valid = valid.clone();
        std::thread::Builder::new()
            .name("camera-observation".into())
            .spawn(move || {
                let observation = worker_native
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .observe();
                let observation = match observation {
                    Ok(observation) => observation,
                    Err(_) => {
                        worker_valid.store(false, std::sync::atomic::Ordering::Release);
                        worker_cache
                            .publish(&worker_wake, Some((CameraBackendStatus::Unavailable, 0)));
                        return;
                    }
                };
                loop {
                    // Read pending restart under the snapshot lock and drop the lock before
                    // waiting: portal camera open acquires it too and must never block on this
                    // thread's wait.
                    let (observed, restart_due) = {
                        let mut native = worker_native.lock().unwrap_or_else(|p| p.into_inner());
                        let observed = match native.snapshot() {
                            Ok(snapshot) => Some((
                                if snapshot.cameras.is_empty() {
                                    CameraBackendStatus::NoCamera
                                } else {
                                    CameraBackendStatus::Ready
                                },
                                snapshot.epoch,
                            )),
                            Err(crate::camera_pipewire::CameraError::Connecting) => None,
                            Err(crate::camera_pipewire::CameraError::NewLogin) => {
                                Some((CameraBackendStatus::NewLoginNeeded, native.epoch()))
                            }
                            Err(_) => Some((CameraBackendStatus::Unavailable, native.epoch())),
                        };
                        (observed, native.restart_due())
                    };
                    worker_cache.publish(&worker_wake, observed);
                    // Healthy observers wait only on events; a timeout is added only while a
                    // monitor restart is pending, and an already-elapsed due time wakes immediately
                    // to retry.
                    let restart =
                        restart_due.map(|due| crate::camera_pipewire::MONITOR_RESTART.until(due));
                    loop {
                        let watched = [
                            (worker_stop.fd(), seeddesk_wait::Interest::Readable),
                            (
                                observation.changed.as_fd(),
                                seeddesk_wait::Interest::Readable,
                            ),
                            (
                                observation.runtime.as_fd(),
                                seeddesk_wait::Interest::Readable,
                            ),
                        ];
                        let ready = match &restart {
                            Some(restart) => seeddesk_wait::first_readiness(&watched, restart),
                            None => {
                                seeddesk_wait::first_readiness(&watched, &seeddesk_wait::Forever)
                            }
                        };
                        let index = match ready {
                            Ok(Some((index, _))) => index,
                            Ok(None) => break,
                            Err(_) => {
                                worker_valid.store(false, std::sync::atomic::Ordering::Release);
                                worker_cache.publish(
                                    &worker_wake,
                                    Some((CameraBackendStatus::Unavailable, 0)),
                                );
                                return;
                            }
                        };
                        if index == 0 {
                            return;
                        }
                        let graph_changed = index == 1;
                        if graph_changed {
                            let _ = observation.changed.clear();
                        }
                        let runtime_changed = if index == 2 {
                            match drain_runtime(observation.runtime.as_fd()) {
                                Ok(changed) => changed,
                                Err(()) => {
                                    worker_valid.store(false, std::sync::atomic::Ordering::Release);
                                    *worker_native.lock().unwrap_or_else(|p| p.into_inner()) =
                                        crate::camera_pipewire::CameraPipeWire::for_current_session(
                                        );
                                    worker_cache.publish(
                                        &worker_wake,
                                        Some((CameraBackendStatus::Unavailable, 0)),
                                    );
                                    return;
                                }
                            }
                        } else {
                            false
                        };
                        if graph_changed || runtime_changed {
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            native,
            cache,
            stop,
            wake,
            valid,
        })
    }
    pub fn snapshot(&self) -> Option<(CameraBackendStatus, u64)> {
        self.cache.snapshot()
    }
    pub fn opened(&self, epoch: u64) -> bool {
        let mut cache = self.cache.0.lock().unwrap_or_else(|p| p.into_inner());
        if !self.valid() {
            return false;
        }
        let observed = Some((CameraBackendStatus::Ready, epoch));
        if *cache != observed {
            *cache = observed;
            self.wake.signal();
            record_progress(Progress::observer(CameraBackendStatus::Ready));
        }
        true
    }
    pub fn valid(&self) -> bool {
        self.valid.load(std::sync::atomic::Ordering::Acquire)
    }
}
#[derive(Default)]
pub struct Cache(Mutex<Option<(CameraBackendStatus, u64)>>);
impl Cache {
    pub fn snapshot(&self) -> Option<(CameraBackendStatus, u64)> {
        self.0.try_lock().ok().and_then(|cache| *cache)
    }
    pub fn publish(&self, wake: &Wake, observed: Option<(CameraBackendStatus, u64)>) {
        if let Some(observed) = observed {
            let mut cache = self.0.lock().unwrap_or_else(|p| p.into_inner());
            if *cache != Some(observed) {
                *cache = Some(observed);
                wake.signal();
                record_progress(Progress::observer(observed.0));
            }
        }
    }
}
#[cfg(not(test))]
impl Drop for Observer {
    fn drop(&mut self) {
        self.stop.signal();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn camera_runtime_events_filter_unrelated_names_and_refuse_lost_observations() {
        fn event(mask: u32, name: &[u8]) -> Vec<u8> {
            let mut bytes = vec![0; 16];
            bytes[4..8].copy_from_slice(&mask.to_ne_bytes());
            bytes[12..16].copy_from_slice(&(name.len() as u32).to_ne_bytes());
            bytes.extend_from_slice(name);
            bytes
        }
        assert_eq!(
            runtime_events(&event(libc::IN_CREATE, b"unrelated\0")),
            Ok(false)
        );
        assert_eq!(
            runtime_events(&event(libc::IN_CREATE, b"pipewire-0\0")),
            Ok(true)
        );
        for mask in [
            libc::IN_Q_OVERFLOW,
            libc::IN_IGNORED,
            libc::IN_DELETE_SELF,
            libc::IN_MOVE_SELF,
            libc::IN_UNMOUNT,
        ] {
            assert_eq!(runtime_events(&event(mask, b"")), Err(()));
        }
        assert_eq!(runtime_events(&[0; 15]), Err(()));
        let mut malformed = event(libc::IN_CREATE, b"pipewire-0\0");
        malformed[12..16].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert_eq!(runtime_events(&malformed), Err(()));
    }
    #[test]
    fn camera_wake_coalesces_and_a_later_publication_remains_readable() {
        let wake = Wake::new().unwrap();
        wake.signal();
        wake.signal();
        let mut watched = libc::pollfd {
            fd: wake.fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut watched, 1, 0) }, 1);
        wake.drain();
        assert_eq!(unsafe { libc::poll(&mut watched, 1, 0) }, 0);
        wake.signal();
        assert_eq!(unsafe { libc::poll(&mut watched, 1, 0) }, 1);
        wake.drain();
        assert_eq!(unsafe { libc::poll(&mut watched, 1, 0) }, 0);
    }
}

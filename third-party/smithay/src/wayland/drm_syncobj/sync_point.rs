use calloop::generic::Generic;
use calloop::{EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory};
use drm::control::Device;
use std::sync::{Mutex, Weak};
use std::{
    any::Any,
    io,
    os::unix::io::{AsFd, BorrowedFd, OwnedFd},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use crate::backend::drm::{DrmDeviceFd, WeakDrmDeviceFd};
use crate::backend::renderer::sync::{Fence, Interrupted};
use crate::wayland::compositor::{Blocker, BlockerState};

#[derive(Debug)]
pub(super) struct DrmTimelineInner {
    timeline_fd: OwnedFd,
    dev_ctx: Mutex<DrmTimelineDeviceSpecific>,
    invalid: AtomicBool,
    /// What the handler answered to the client importing this timeline,
    /// dropped with its descriptor.
    _admission: Option<Box<dyn Any + Send + Sync>>,
    #[cfg(test)]
    signalled: Option<Arc<Mutex<Vec<u64>>>>,
}

impl DrmTimelineInner {
    pub(super) fn update_device(&self, device: &DrmDeviceFd) -> io::Result<()> {
        let mut ctx = self.dev_ctx.lock().unwrap();
        if self.invalid.load(Ordering::Acquire) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut new = DrmTimelineDeviceSpecific::import(self.timeline_fd.as_fd(), device)?;
        for (point, eventfd) in ctx
            .event_fds
            .iter()
            .flat_map(|(p, fd)| fd.upgrade().map(|fd| (p, fd)))
        {
            device.syncobj_eventfd(new.syncobj, *point, eventfd.as_fd(), false)?;
            new.event_fds.push((*point, Arc::downgrade(&eventfd)));
        }
        *ctx = new;
        Ok(())
    }

    pub(super) fn invalidate(&self) {
        let mut ctx = self.dev_ctx.lock().unwrap();
        self.invalid.store(true, Ordering::Release);
        ctx.invalidate()
    }
}

#[derive(Debug)]
struct DrmTimelineDeviceSpecific {
    device: WeakDrmDeviceFd,
    syncobj: drm::control::syncobj::Handle,
    event_fds: Vec<(u64, Weak<OwnedFd>)>,
}

impl Drop for DrmTimelineDeviceSpecific {
    fn drop(&mut self) {
        if let Some(device) = self.device.upgrade() {
            let _ = device.destroy_syncobj(self.syncobj);
            #[cfg(test)]
            robustness_tests::record_destroy(self.syncobj);
        }
    }
}

impl DrmTimelineDeviceSpecific {
    fn import(fd: BorrowedFd<'_>, device: &DrmDeviceFd) -> io::Result<Self> {
        let syncobj = device.fd_to_syncobj(fd, false)?;
        Ok(DrmTimelineDeviceSpecific {
            device: device.downgrade(),
            syncobj,
            event_fds: Vec::new(),
        })
    }

    fn invalidate(&mut self) {
        if let Some(device) = self.device.upgrade() {
            let _ = device.destroy_syncobj(self.syncobj);
            #[cfg(test)]
            robustness_tests::record_destroy(self.syncobj);
        }
        self.device = WeakDrmDeviceFd::new();
        // trigger event fds
        for eventfd in self.event_fds.drain(..).filter_map(|(_, x)| Weak::upgrade(&x)) {
            let _ = rustix::io::write(&eventfd, &1_u64.to_ne_bytes());
        }
    }
}

/// DRM timeline syncobj
#[derive(Clone, Debug)]
pub struct DrmTimeline(pub(super) Arc<DrmTimelineInner>);

impl PartialEq for DrmTimeline {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl DrmTimeline {
    /// Import DRM timeline from file descriptor
    pub fn new(device: &DrmDeviceFd, fd: OwnedFd) -> io::Result<Self> {
        Self::admitted(device, fd, None)
    }

    /// Import a timeline that keeps `admission` for as long as it lives
    pub(super) fn admitted(
        device: &DrmDeviceFd,
        fd: OwnedFd,
        admission: Option<Box<dyn Any + Send + Sync>>,
    ) -> io::Result<Self> {
        let dev_ctx = Mutex::new(DrmTimelineDeviceSpecific::import(fd.as_fd(), device)?);
        Ok(Self(Arc::new(DrmTimelineInner {
            timeline_fd: fd,
            dev_ctx,
            invalid: AtomicBool::new(false),
            _admission: admission,
            #[cfg(test)]
            signalled: None,
        })))
    }

    /// Query the last signalled timeline point
    pub fn query_signalled_point(&self) -> io::Result<u64> {
        let ctx = self.0.dev_ctx.lock().unwrap();
        let device = ctx
            .device
            .upgrade()
            .ok_or::<io::Error>(io::ErrorKind::InvalidInput.into())?;

        let mut points = [0];
        device.syncobj_timeline_query(&[ctx.syncobj], &mut points, false)?;
        Ok(points[0])
    }
}

/// Point on a DRM timeline syncobj
#[derive(Clone, Debug)]
pub struct DrmSyncPoint {
    pub(super) timeline: DrmTimeline,
    pub(super) point: u64,
}

impl DrmSyncPoint {
    /// A withdrawn timeline cannot ever produce a complete frame again.
    pub fn is_valid(&self) -> bool {
        !self.timeline.0.invalid.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn invalid_for_test() -> Self {
        Self {
            timeline: DrmTimeline(Arc::new(DrmTimelineInner {
                timeline_fd: std::fs::File::open("/dev/null").unwrap().into(),
                dev_ctx: Mutex::new(DrmTimelineDeviceSpecific {
                    device: WeakDrmDeviceFd::new(),
                    syncobj: std::num::NonZeroU32::new(1).unwrap().into(),
                    event_fds: Vec::new(),
                }),
                invalid: AtomicBool::new(true),
                _admission: None,
                signalled: None,
            })),
            point: 1,
        }
    }

    #[cfg(test)]
    pub(crate) fn observed_for_test(point: u64) -> (Self, Arc<Mutex<Vec<u64>>>) {
        let mut value = Self::invalid_for_test();
        let signalled = Arc::new(Mutex::new(Vec::new()));
        let timeline = Arc::get_mut(&mut value.timeline.0).unwrap();
        timeline.invalid.store(false, Ordering::Release);
        timeline.signalled = Some(signalled.clone());
        value.point = point;
        (value, signalled)
    }

    /// Create an eventfd that will be signaled by the syncpoint
    pub fn eventfd(&self) -> io::Result<Arc<OwnedFd>> {
        let fd = rustix::event::eventfd(
            0,
            rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
        )?;
        let mut ctx = self.timeline.0.dev_ctx.lock().unwrap();
        ctx.device
            .upgrade()
            .ok_or::<io::Error>(io::ErrorKind::InvalidInput.into())?
            .syncobj_eventfd(ctx.syncobj, self.point, fd.as_fd(), false)?;

        let fd = Arc::new(fd);
        ctx.event_fds.retain(|(_, fd)| fd.upgrade().is_some());
        ctx.event_fds.push((self.point, Arc::downgrade(&fd)));
        Ok(fd)
    }

    /// Signal the sync point.
    pub fn signal(&self) -> io::Result<()> {
        #[cfg(test)]
        if let Some(signalled) = &self.timeline.0.signalled {
            signalled.lock().unwrap().push(self.point);
            return Ok(());
        }
        let ctx = self.timeline.0.dev_ctx.lock().unwrap();
        ctx.device
            .upgrade()
            .ok_or::<io::Error>(io::ErrorKind::InvalidInput.into())?
            .syncobj_timeline_signal(&[ctx.syncobj], &[self.point])
    }

    /// Wait for sync point.
    pub fn wait(&self, timeout_nsec: i64) -> io::Result<()> {
        // Never hold the timeline mutex inside a blocking kernel wait: card
        // withdrawal must acquire it to invalidate and wake eventfd waiters.
        let (device, syncobj) = {
            let ctx = self.timeline.0.dev_ctx.lock().unwrap();
            let device = ctx
                .device
                .upgrade()
                .ok_or::<io::Error>(io::ErrorKind::InvalidInput.into())?;
            (device, ctx.syncobj)
        };
        device.syncobj_timeline_wait(&[syncobj], &[self.point], timeout_nsec, false, false, false)?;
        if !self.is_valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(())
    }

    /// Export DRM sync file for sync point.
    pub fn export_sync_file(&self) -> io::Result<OwnedFd> {
        let ctx = self.timeline.0.dev_ctx.lock().unwrap();
        let Some(device) = ctx.device.upgrade() else {
            return Err(io::ErrorKind::InvalidInput.into());
        };

        let syncobj = device.create_syncobj(false)?;
        if let Err(err) = device.syncobj_timeline_transfer(ctx.syncobj, syncobj, self.point, 0) {
            let _ = device.destroy_syncobj(syncobj);
            return Err(err);
        };
        let res = device.syncobj_to_fd(syncobj, true);
        if res.is_err() {
            let _ = device.destroy_syncobj(syncobj);
        }
        res
    }

    /// Create an [`calloop::EventSource`] and [`Blocker`] for this sync point.
    ///
    /// This will fail if `drmSyncobjEventfd` isn't supported by the device. See
    /// [`supports_syncobj_eventfd`](super::supports_syncobj_eventfd).
    pub fn generate_blocker(&self) -> io::Result<(DrmSyncPointBlocker, DrmSyncPointSource)> {
        let fd = self.eventfd()?;
        let signal = Arc::new(AtomicBool::new(false));
        let blocker = DrmSyncPointBlocker {
            signal: signal.clone(),
        };
        let source = DrmSyncPointSource {
            source: Generic::new(fd, Interest::READ, Mode::Level),
            signal,
        };
        Ok((blocker, source))
    }
}

impl Fence for DrmSyncPoint {
    fn is_signaled(&self) -> bool {
        self.timeline
            .query_signalled_point()
            .ok()
            .is_some_and(|point| point >= self.point)
    }

    fn wait(&self) -> Result<(), Interrupted> {
        self.wait(i64::MAX).map_err(|_| Interrupted)
    }

    fn is_exportable(&self) -> bool {
        true
    }

    fn export(&self) -> Option<OwnedFd> {
        self.export_sync_file().ok()
    }
}

/// Event source generating an event when a [`DrmSyncPoint`] is signalled..
#[derive(Debug)]
pub struct DrmSyncPointSource {
    source: Generic<Arc<OwnedFd>>,
    signal: Arc<AtomicBool>,
}

impl EventSource for DrmSyncPointSource {
    type Event = ();
    type Metadata = ();
    type Ret = Result<(), std::io::Error>;
    type Error = io::Error;

    fn process_events<C>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: C,
    ) -> Result<PostAction, Self::Error>
    where
        C: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        self.signal.store(true, Ordering::SeqCst);
        self.source
            .process_events(readiness, token, |_, _| Ok(PostAction::Remove))?;
        callback((), &mut ())?;
        Ok(PostAction::Remove)
    }

    fn register(&mut self, poll: &mut Poll, token_factory: &mut TokenFactory) -> calloop::Result<()> {
        self.source.register(poll, token_factory)?;
        Ok(())
    }

    fn reregister(&mut self, poll: &mut Poll, token_factory: &mut TokenFactory) -> calloop::Result<()> {
        self.source.reregister(poll, token_factory)?;
        Ok(())
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.source.unregister(poll)?;
        Ok(())
    }
}

/// [`Blocker`] implementation for an accompaning [`DrmSyncPointSource`]
#[derive(Debug)]
pub struct DrmSyncPointBlocker {
    signal: Arc<AtomicBool>,
}

impl Blocker for DrmSyncPointBlocker {
    fn state(&self) -> BlockerState {
        if self.signal.load(Ordering::SeqCst) {
            BlockerState::Released
        } else {
            BlockerState::Pending
        }
    }
}

#[cfg(test)]
mod robustness_tests {
    use super::*;
    use std::cell::RefCell;
    thread_local! { static DESTROYED: RefCell<Vec<drm::control::syncobj::Handle>> = const { RefCell::new(Vec::new()) }; }
    pub(super) fn record_destroy(handle: drm::control::syncobj::Handle) {
        DESTROYED.with(|v| v.borrow_mut().push(handle));
    }
    fn destroyed() -> Vec<u32> {
        DESTROYED.with(|v| v.borrow_mut().drain(..).map(Into::into).collect())
    }
    fn context(device: &DrmDeviceFd, handle: u32) -> DrmTimelineDeviceSpecific {
        DrmTimelineDeviceSpecific {
            device: device.downgrade(),
            syncobj: std::num::NonZeroU32::new(handle).unwrap().into(),
            event_fds: Vec::new(),
        }
    }
    #[test]
    fn withdrawal_permanently_invalidates_and_wakes_every_acquire_waiter() {
        let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let device = DrmDeviceFd::new(fd.into());
        let mut ctx = context(&device, 21);
        let waiters: Vec<_> = (0..3)
            .map(|_| {
                Arc::new(
                    rustix::event::eventfd(
                        0,
                        rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
                    )
                    .unwrap(),
                )
            })
            .collect();
        ctx.event_fds = waiters
            .iter()
            .enumerate()
            .map(|(n, fd)| (n as u64, Arc::downgrade(fd)))
            .collect();
        let timeline = DrmTimeline(Arc::new(DrmTimelineInner {
            timeline_fd: std::fs::File::open("/dev/null").unwrap().into(),
            dev_ctx: Mutex::new(ctx),
            invalid: AtomicBool::new(false),
            _admission: None,
            #[cfg(test)]
            signalled: None,
        }));
        let point = DrmSyncPoint {
            timeline: timeline.clone(),
            point: 1,
        };
        assert!(point.is_valid());
        timeline.0.invalidate();
        assert!(
            !point.is_valid(),
            "invalidity is visible before a waiter consumes its wake"
        );
        for fd in &waiters {
            let mut value = [0; 8];
            assert_eq!(rustix::io::read(fd, &mut value).unwrap(), 8);
            assert_eq!(u64::from_ne_bytes(value), 1);
        }
        timeline.0.invalidate();
        assert_eq!(
            timeline.0.update_device(&device).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        for fd in &waiters {
            assert_eq!(rustix::io::read(fd, &mut [0; 8]), Err(rustix::io::Errno::AGAIN));
        }
        assert_eq!(point.wait(0).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }
    #[test]
    fn protocol_owner_destruction_keeps_live_points_registered_for_withdrawal() {
        use super::super::{DrmSyncobjState, DrmSyncobjTimelineData, WpLinuxDrmSyncobjTimelineV1};
        use crate::wayland::test_support::{Fixture, State};
        use wayland_server::Resource;
        let mut f = Fixture::new();
        let device_fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let device = DrmDeviceFd::new(device_fd.into());
        let waiter = Arc::new(
            rustix::event::eventfd(
                0,
                rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
            )
            .unwrap(),
        );
        let mut ctx = context(&device, 31);
        ctx.event_fds.push((1, Arc::downgrade(&waiter)));
        let timeline = DrmTimeline(Arc::new(DrmTimelineInner {
            timeline_fd: std::fs::File::open("/dev/null").unwrap().into(),
            dev_ctx: Mutex::new(ctx),
            invalid: AtomicBool::new(false),
            _admission: None,
            signalled: None,
        }));
        let point = DrmSyncPoint {
            timeline: timeline.clone(),
            point: 1,
        };
        let mut state = DrmSyncobjState::new::<State>(&f.handle(), device);
        state.known_timelines.push(Arc::downgrade(&timeline.0));
        f.state.syncobj = Some(state);
        let owner = f
            .client
            .create_resource::<WpLinuxDrmSyncobjTimelineV1, _, State>(
                &f.handle(),
                1,
                DrmSyncobjTimelineData { timeline },
            )
            .unwrap();
        f.request(owner.id().protocol_id(), 0, &[]);
        drop(owner);
        assert!(point.is_valid());
        assert_eq!(
            rustix::io::read(&waiter, &mut [0; 8]),
            Err(rustix::io::Errno::AGAIN),
        );
        let mut state = f.state.syncobj.take().unwrap();
        state.prune_timelines();
        assert_eq!(state.known_timelines.len(), 1);
        state.into_global();
        assert!(!point.is_valid());
        let mut value = [0; 8];
        assert_eq!(rustix::io::read(&waiter, &mut value).unwrap(), 8);
        assert_eq!(u64::from_ne_bytes(value), 1);
        let signal = Arc::new(AtomicBool::new(false));
        let blocker = DrmSyncPointBlocker {
            signal: signal.clone(),
        };
        let source = DrmSyncPointSource {
            source: Generic::new(waiter.clone(), Interest::READ, Mode::OneShot),
            signal,
        };
        let mut loop_: calloop::EventLoop<'_, ()> = calloop::EventLoop::try_new().unwrap();
        loop_.handle()
            .insert_source(source, |_, _, _| Ok(()))
            .unwrap();
        // Put back a readable event after inspecting the complete eight-byte wake.
        rustix::io::write(&waiter, &1_u64.to_ne_bytes()).unwrap();
        loop_
            .dispatch(std::time::Duration::ZERO, &mut ())
            .unwrap();
        assert_eq!(blocker.state(), BlockerState::Released);
        assert_eq!(rustix::io::read(&waiter, &mut [0; 8]).unwrap(), 8);
        point.timeline.0.invalidate();
        assert_eq!(
            rustix::io::read(&waiter, &mut [0; 8]),
            Err(rustix::io::Errno::AGAIN),
        );
        let weak = Arc::downgrade(&point.timeline.0);
        drop(point);
        let device_fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let device = DrmDeviceFd::new(device_fd.into());
        let mut state = DrmSyncobjState::new::<State>(&f.handle(), device);
        state.known_timelines.push(weak);
        state.prune_timelines();
        assert!(state.known_timelines.is_empty());
    }
    #[test]
    fn importing_timelines_prunes_expired_entries_in_amortized_passes() {
        use super::super::DrmSyncobjState;
        use crate::wayland::test_support::{Fixture, State};
        let f = Fixture::new();
        let device_fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let device = DrmDeviceFd::new(device_fd.into());
        let mut state = DrmSyncobjState::new::<State>(&f.handle(), device.clone());
        let timeline = |handle: u32| {
            DrmTimeline(Arc::new(DrmTimelineInner {
                timeline_fd: std::fs::File::open("/dev/null").unwrap().into(),
                dev_ctx: Mutex::new(context(&device, handle)),
                invalid: AtomicBool::new(false),
                _admission: None,
                signalled: None,
            }))
        };
        // Live timelines: a pass only each time the registry doubles.
        let mut prunes = 0;
        let live = (1..=200)
            .map(|handle| {
                let before = state.next_prune;
                let timeline = timeline(handle);
                state.register_timeline(&timeline);
                prunes += usize::from(state.next_prune != before);
                timeline
            })
            .collect::<Vec<_>>();
        assert_eq!(state.known_timelines.len(), 200);
        assert_eq!(prunes, 4, "passes at 16, 32, 64 and 128 entries");
        // Expired entries are dropped by a later import, and the registry
        // stays bounded while short-lived timelines come and go.
        drop(live);
        for handle in 201..=600 {
            state.register_timeline(&timeline(handle));
            assert!(state.known_timelines.len() <= 256);
        }
        assert!(state.known_timelines.len() <= DrmSyncobjState::MIN_PRUNE);
        // Device replacement still prunes at once.
        let kept = timeline(601);
        state.register_timeline(&kept);
        state.update_device(device.clone());
        assert_eq!(state.known_timelines.len(), 1);
        destroyed();
    }
    #[test]
    fn imported_timeline_handle_is_destroyed_on_drop_replacement_and_error() {
        // A non-DRM descriptor makes the ioctl fail harmlessly. The observer
        // records the real destruction attempt, with no hardware required.
        let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let device = DrmDeviceFd::new(fd.into());
        destroyed();
        drop(context(&device, 11));
        assert_eq!(destroyed(), vec![11]);
        let mut contexts = vec![context(&device, 12)];
        contexts[0] = context(&device, 13);
        assert_eq!(destroyed(), vec![12]);
        drop(contexts);
        assert_eq!(destroyed(), vec![13]);
        let fail = || -> io::Result<()> {
            let _temporary = context(&device, 14);
            Err(io::ErrorKind::Other.into())
        };
        assert!(fail().is_err());
        assert_eq!(destroyed(), vec![14]);
        let mut invalidated = context(&device, 15);
        invalidated.invalidate();
        invalidated.invalidate();
        drop(invalidated);
        assert_eq!(destroyed(), vec![15]);
        let expired = context(&device, 16);
        drop(device);
        drop(expired);
        assert!(destroyed().is_empty());
    }
}

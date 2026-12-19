use super::*;
use crate::input_thread::SeatDevices;

/// Holds the seat's VT, DRM master, and input-device session: a pinned libseat logind session in
/// production, or a hardware-free HeadlessSeat available only in test builds.
pub(super) enum SeatSession {
    LibSeat(LibSeatSession),
    #[cfg(test)]
    Headless(HeadlessSeat),
}

/// A seat with no devices and no VT, for the headless session harness. It is
/// always the active one: there is no other session it could be switched away
/// to.
#[cfg(test)]
pub(super) struct HeadlessSeat;

impl SeatSession {
    pub(super) fn is_active(&self) -> bool {
        match self {
            Self::LibSeat(session) => session.is_active(),
            #[cfg(test)]
            Self::Headless(HeadlessSeat) => true,
        }
    }

    pub(super) fn change_vt(&mut self, vt: i32) -> Result<()> {
        match self {
            // With the pinned logind backend libseat calls Seat.SwitchTo,
            // including unused VTs; it performs no broker-side VT ioctl.
            Self::LibSeat(session) => session.change_vt(vt).map_err(|error| anyhow!("{error}")),
            #[cfg(test)]
            Self::Headless(HeadlessSeat) => {
                bail!("a headless seat has no virtual terminal to switch to")
            }
        }
    }

    pub(super) fn libseat(&mut self) -> Result<&mut LibSeatSession> {
        match self {
            Self::LibSeat(session) => Ok(session),
            #[cfg(test)]
            Self::Headless(HeadlessSeat) => bail!("a headless seat opens no DRM device"),
        }
    }
}

impl SeatDevices for SeatSession {
    fn open_device(&mut self, path: &Path, flags: i32) -> std::result::Result<OwnedFd, i32> {
        match self {
            Self::LibSeat(session) => session.open_device(path, flags),
            #[cfg(test)]
            Self::Headless(HeadlessSeat) => Err(libc::ENODEV),
        }
    }

    fn close_device(&mut self, fd: OwnedFd) -> Result<()> {
        match self {
            Self::LibSeat(session) => session.close_device(fd),
            #[cfg(test)]
            Self::Headless(HeadlessSeat) => {
                drop(fd);
                Ok(())
            }
        }
    }
}

/// Closing a duped fd does not release logind's TakeDevice lease; keep original fd and declare
/// guard after all rendering fields so cleanup finishes first.
pub(super) struct SeatDeviceLease<S: SeatDevices> {
    session: S,
    fd: Option<OwnedFd>,
}

impl<S: SeatDevices + Clone> SeatDeviceLease<S> {
    pub(super) fn open(session: &mut S, path: &Path, flags: i32) -> Result<Self> {
        let fd = session
            .open_device(path, flags)
            .map_err(io::Error::from_raw_os_error)?;
        Ok(Self {
            session: session.clone(),
            fd: Some(fd),
        })
    }

    pub(super) fn duplicate(&self) -> Result<OwnedFd> {
        self.fd
            .as_ref()
            .expect("a live seat lease owns its fd")
            .try_clone()
            .context("duplicate the seat device for rendering")
    }
}

impl<S: SeatDevices> Drop for SeatDeviceLease<S> {
    fn drop(&mut self) {
        if let Some(fd) = self.fd.take() {
            if let Err(error) = self.session.close_device(fd) {
                warn!(event = "seat_device_release_failed", %error,
                    "the seat could not release a retired device");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Registrations {
        device: Option<i32>,
        opens: usize,
        closes: usize,
    }

    #[derive(Clone, Default)]
    struct ExclusiveSeat(Rc<RefCell<Registrations>>);

    impl SeatDevices for ExclusiveSeat {
        fn open_device(&mut self, path: &Path, _flags: i32) -> std::result::Result<OwnedFd, i32> {
            let mut state = self.0.borrow_mut();
            if state.device.is_some() {
                return Err(libc::EBUSY);
            }
            let fd = OwnedFd::from(
                File::open(path).map_err(|error| error.raw_os_error().unwrap_or(libc::EIO))?,
            );
            state.device = Some(fd.as_raw_fd());
            state.opens += 1;
            Ok(fd)
        }

        fn close_device(&mut self, fd: OwnedFd) -> Result<()> {
            let mut state = self.0.borrow_mut();
            assert_eq!(state.device.take(), Some(fd.as_raw_fd()));
            state.closes += 1;
            drop(fd);
            Ok(())
        }
    }

    fn failed_renderer_setup(seat: &mut ExclusiveSeat, path: &Path) -> Result<()> {
        let lease = SeatDeviceLease::open(seat, path, 0)?;
        let _renderer_fd = lease.duplicate()?;
        bail!("the selected renderer cannot use this device")
    }

    #[test]
    fn failed_renderer_setup_releases_the_device_before_a_retry() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut seat = ExclusiveSeat::default();
        assert!(failed_renderer_setup(&mut seat, file.path()).is_err());
        assert!(seat.0.borrow().device.is_none());
        let lease = SeatDeviceLease::open(&mut seat, file.path(), 0).unwrap();
        assert_eq!(seat.0.borrow().opens, 2);
        drop(lease);
        assert_eq!(seat.0.borrow().closes, 2);
    }

    #[test]
    fn the_device_registration_lives_until_the_lease_is_retired() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut seat = ExclusiveSeat::default();
        let lease = SeatDeviceLease::open(&mut seat, file.path(), 0).unwrap();
        let renderer_fd = lease.duplicate().unwrap();
        drop(renderer_fd);
        assert!(SeatDeviceLease::open(&mut seat, file.path(), 0).is_err());
        assert_eq!(seat.0.borrow().closes, 0);
        drop(lease);
        assert_eq!(seat.0.borrow().closes, 1);
        let replacement = SeatDeviceLease::open(&mut seat, file.path(), 0).unwrap();
        drop(replacement);
        assert_eq!(seat.0.borrow().closes, 2);
    }
}

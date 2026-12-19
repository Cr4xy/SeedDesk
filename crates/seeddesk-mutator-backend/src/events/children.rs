//! SIGCHLD readiness for a process which owns and reaps descendants.
use seeddesk_wait::Wake;
use std::{
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    sync::{
        atomic::{AtomicI32, Ordering},
        OnceLock,
    },
};

static DESCRIPTOR: AtomicI32 = AtomicI32::new(-1);
static OWNER: OnceLock<Result<Wake, i32>> = OnceLock::new();

extern "C" fn changed(_: libc::c_int) {
    wake_from_signal();
}

pub fn wake_from_signal() {
    // Only a nonblocking eventfd write and lock-free atomics in a handler.
    // Preserve errno for the syscall the signal interrupted.
    unsafe {
        let errno = *libc::__errno_location();
        let fd = DESCRIPTOR.load(Ordering::Relaxed);
        if fd >= 0 {
            let one = 1_u64;
            libc::write(fd, (&one as *const u64).cast(), 8);
        }
        *libc::__errno_location() = errno;
    }
}

pub struct Children {
    wake: &'static Wake,
}
impl Children {
    /// Install before inspecting child state; process-lifetime fd ensures the SIGCHLD handler never
    /// sees a reused fd.
    pub fn new() -> io::Result<Self> {
        let wake = OWNER
            .get_or_init(|| {
                let wake =
                    Wake::new().map_err(|error| error.raw_os_error().unwrap_or(libc::EIO))?;
                let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
                action.sa_sigaction = changed as *const () as usize;
                action.sa_flags = libc::SA_RESTART | libc::SA_NOCLDSTOP;
                unsafe {
                    libc::sigemptyset(&mut action.sa_mask);
                }
                if unsafe { libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()) } != 0 {
                    DESCRIPTOR.store(-1, Ordering::Release);
                    return Err(io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EIO));
                }
                DESCRIPTOR.store(wake.as_fd().as_raw_fd(), Ordering::Release);
                Ok(wake)
            })
            .as_ref()
            .map_err(|errno| io::Error::from_raw_os_error(*errno))?;
        Ok(Self { wake })
    }
    pub fn clear(&self) -> io::Result<()> {
        self.wake.clear()
    }
}
impl AsFd for Children {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }
}

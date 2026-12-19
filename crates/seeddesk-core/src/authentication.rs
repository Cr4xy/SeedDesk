//! Session-bound PAM unlocking in a helper with the desktop user's credentials.

mod credentials;
mod helper;
pub mod identity;
#[cfg(test)]
mod native;
pub mod no_dump;
mod policy;
mod supervisor;
pub use helper::{
    check_main, default_service_description, helper_main, install_default_service_at, service_name,
    verify_installed_service_at, verify_launch_service, verify_launch_service_at, verify_service,
    CHECK_ARGUMENT, HELPER_ARGUMENT, PAM_SERVICE_PATH, PRIVATE_PAM_SERVICE_PATH,
};
pub use no_dump::{excluded_from_core_dumps, NoDumpBytes};
pub use supervisor::{start, Control, Update};

/// Best-effort zeroing of a secret's current buffer before deallocation; earlier reallocations and
/// swapped pages are unreachable, but the longest-lived copy most likely to sit in a core dump is
/// cleared.
pub fn wipe(secret: &mut String) {
    seeddesk_private_text::wipe_text(secret);
}

/// Overwrites every byte with zero, volatily, so that an optimizer cannot drop
/// the stores as writes to memory nobody reads again.
pub fn zero_bytes(bytes: &mut [u8]) {
    seeddesk_private_text::zero_bytes(bytes);
}

/// Wipes serialized transient input even when decoding or transport fails.
pub struct PrivateBytes(pub Vec<u8>);
impl std::ops::Deref for PrivateBytes {
    type Target = Vec<u8>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for PrivateBytes {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
/// Serialization writes grow through a new allocation and wipe the previous
/// initialized bytes before releasing it, including on a later encode error.
impl std::io::Write for PrivateBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        seeddesk_private_text::try_extend_bytes(&mut self.0, bytes)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::OutOfMemory, error))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for PrivateBytes {
    fn drop(&mut self) {
        zero_bytes(&mut self.0);
    }
}

/// Stops this process producing a core file, for the rest of its life.
///
/// A core of a process that has held an unlock response is the copy of it most
/// likely to reach a disk and outlive the attempt, so a process about to
/// handle one gives up dumping before it does. The process keeps its allocator
/// history until it exits, and that is what this is about: the wipes above
/// reach the copy they own, and this covers the ones they cannot.
///
/// The core limit is what does it here rather than [`PR_SET_DUMPABLE`], which
/// the desktop generation cannot afford — see
/// [`protect_process_credentials`]. The kernel ignores the core limit when
/// `core_pattern` pipes cores to a collector, except for the value 1, and
/// Ubuntu's systemd-coredump pattern passes the collector a fixed limit of its
/// own, so a machine collecting cores that way may still store this process's.
/// Typed credential fields are therefore kept in `MADV_DONTDUMP` pages
/// (`seeddesk_session_policy::secret_text`), which no core contains. A
/// submitted answer, and every answer the generation sends to the broker,
/// travel in such pages too ([`NoDumpBytes`]).
///
/// The limit is inherited across `exec`, so a process which launches
/// applications on somebody's behalf must not use it: the applications would
/// silently inherit a machine policy nobody set for them.
///
/// [`PR_SET_DUMPABLE`]: https://man7.org/linux/man-pages/man2/PR_SET_DUMPABLE.2const.html
pub fn forbid_core_dumps() -> std::io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the limit is a live, fully initialized `rlimit` this call reads.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The same protection, and also refuses this process's memory to everything
/// without `CAP_SYS_PTRACE`.
///
/// Strictly stronger and strictly narrower. `PR_SET_DUMPABLE` stops the kernel
/// dumping this process whatever the core limit says, and stops another
/// process of the same user attaching to it or reading its memory — but it
/// also takes `/proc/<pid>/` away from that user, `exe` included, and it is
/// reset by `exec` rather than inherited.
///
/// That makes it right for the broker and its short-lived PAM helper.
/// The helper reinstates it after dropping credentials and after exec; the
/// broker's launched applications must keep their own core policy. It makes it
/// wrong for the desktop generation, which publishes its D-Bus services — the
/// appearance portal, notifications, the keyring, the session-bus holder — as
/// `/proc/<pid>/exe` for each program's own bus to start, and would hand every
/// one of those buses a permission failure for the rest of the session from
/// the first unlock onwards. A generation calls [`forbid_core_dumps`] instead.
pub fn protect_process_credentials() -> std::io::Result<()> {
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Whether this process's own `/proc` entry is still reachable by the user
/// running it, which is what starting a generation-published D-Bus service
/// depends on.
pub fn process_is_dumpable() -> bool {
    // SAFETY: PR_GET_DUMPABLE takes no arguments and returns the flag.
    unsafe { libc::prctl(libc::PR_GET_DUMPABLE) != 0 }
}

pub fn core_dump_limit() -> (u64, u64) {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit fills the supplied, fully initialized structure.
    if unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut limit) } != 0 {
        return (u64::MAX, u64::MAX);
    }
    (limit.rlim_cur, limit.rlim_max)
}

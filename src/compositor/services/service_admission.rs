use super::*;

/// Standing streams hold no retained body, worker, or userspace queue—only a socket whose kernel
/// send buffer allocates on send—so 256 is a fixed resource budget independent of app count.
const DEFAULT_DESKTOP_SERVICE_SUBSCRIPTIONS: usize = 256;
const SUBSCRIPTION_CAPACITY_FILE: &str = ".config/seeddesk/desktop-service-subscriptions";
/// Extra KiB covers a max relay packet header; Linux doubles SO_SNDBUF internally.
const SUBSCRIPTION_SEND_BUFFER_BYTES: libc::c_int =
    (MAX_DESKTOP_SERVICE_MESSAGE_BYTES + 1024) as libc::c_int;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DesktopServiceLifetime {
    Pending,
    Subscription,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DesktopServiceLimits {
    pub(super) subscriptions: usize,
}

impl DesktopServiceLimits {
    pub(super) fn load(home: &Path) -> Result<Self> {
        let path = home.join(SUBSCRIPTION_CAPACITY_FILE);
        let configured = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => {
                ensure!(
                    file.metadata()?.is_file(),
                    "subscription capacity must be a regular file"
                );
                let mut value = String::new();
                file.take(65)
                    .read_to_string(&mut value)
                    .with_context(|| format!("read {}", path.display()))?;
                ensure!(
                    value.len() <= 64,
                    "subscription capacity file exceeds 64 bytes"
                );
                if value.ends_with('\n') {
                    value.pop();
                }
                Some(value)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        let mut descriptors = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit initializes this writable structure.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut descriptors) } != 0 {
            return Err(io::Error::last_os_error())
                .context("read desktop service descriptor budget");
        }
        let open = fs::read_dir("/proc/self/fd")
            .context("count the broker's open descriptors")?
            .try_fold(0usize, |count, entry| entry.map(|_| count + 1))?;
        Self::from_capacity(
            configured.as_deref().map(std::ffi::OsStr::new),
            descriptors.rlim_cur,
            open,
        )
    }

    pub(super) fn from_capacity(
        configured: Option<&std::ffi::OsStr>,
        descriptor_limit: libc::rlim_t,
        open: usize,
    ) -> Result<Self> {
        let subscriptions = match configured {
            None => DEFAULT_DESKTOP_SERVICE_SUBSCRIPTIONS,
            Some(value) => {
                let value = value
                    .to_str()
                    .context("subscription capacity is not text")?;
                ensure!(
                    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()),
                    "{SUBSCRIPTION_CAPACITY_FILE} must be a positive whole number"
                );
                value.parse::<usize>().with_context(|| {
                    format!("{SUBSCRIPTION_CAPACITY_FILE} does not fit a subscription count")
                })?
            }
        };
        // Reserve half of remaining descriptors for displays, apps, and other broker work;
        // transient slots account for MAX_DESKTOP_SERVICE_REQUESTS active and queued calls plus the
        // reader's current call, each holding a socket and offered fd.
        let transient = (MAX_DESKTOP_SERVICE_REQUESTS * 2 + 1) * 2;
        let available = usize::try_from(descriptor_limit)
            .unwrap_or(usize::MAX)
            .saturating_sub(open);
        let maximum = (available / 2).saturating_sub(transient);
        ensure!(
            subscriptions != 0 && subscriptions <= maximum,
            "{SUBSCRIPTION_CAPACITY_FILE} requests {subscriptions} subscriptions; \
             the broker's current descriptor budget permits 1 to {maximum} \
             while reserving capacity for finite calls and other desktop work"
        );
        Ok(Self { subscriptions })
    }
}

/// Bound queued stream output independently of the host's socket defaults.
/// There is still no userspace queue: a full socket retires the subscription.
pub(super) fn bound_desktop_service_subscription(connection: &OwnedFd) -> Result<()> {
    let bytes = SUBSCRIPTION_SEND_BUFFER_BYTES;
    // SAFETY: the socket is live and the option points to exactly one c_int.
    if unsafe {
        libc::setsockopt(
            connection.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&raw const bytes).cast(),
            std::mem::size_of_val(&bytes) as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error()).context("bound subscription output");
    }
    let mut actual: libc::c_int = 0;
    let mut length = std::mem::size_of_val(&actual) as libc::socklen_t;
    // SAFETY: the socket is live and the result has exactly the declared size.
    if unsafe {
        libc::getsockopt(
            connection.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&raw mut actual).cast(),
            &raw mut length,
        )
    } != 0
    {
        return Err(io::Error::last_os_error()).context("verify subscription output budget");
    }
    ensure!(
        actual >= bytes && actual <= bytes * 2,
        "subscription socket cannot hold one bounded message within its output budget"
    );
    Ok(())
}

/// Handoff is capped at 16 calls so a stalled generation cannot accumulate sockets, fds, and 64 KiB
/// packets; a full channel rejects the call instead of blocking the reader.
pub(super) fn queue_desktop_service_call(
    sender: &channel::SyncSender<IncomingServiceCall>,
    call: IncomingServiceCall,
) -> bool {
    match sender.try_send(call) {
        Ok(()) => true,
        Err(mpsc::TrySendError::Full(call)) => {
            desktop_service::shutdown_call(&call.connection);
            warn!(
                event = "desktop_service_request_refused",
                reason = "relay_queue_full"
            );
            true
        }
        Err(mpsc::TrySendError::Disconnected(call)) => {
            desktop_service::shutdown_call(&call.connection);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_subscription_capacity_is_bounded_regular_configuration() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(SUBSCRIPTION_CAPACITY_FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, "3\n").unwrap();
        assert_eq!(
            DesktopServiceLimits::load(home.path())
                .unwrap()
                .subscriptions,
            3
        );
        for invalid in ["0".to_owned(), "3\n\n".to_owned(), "1".repeat(65)] {
            seeddesk_atomic_file::write(&path, &invalid).unwrap();
            assert!(DesktopServiceLimits::load(home.path()).is_err());
        }
        fs::remove_file(&path).unwrap();
        let fifo = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid path in this sealed temporary directory.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(
            DesktopServiceLimits::load(home.path()).is_err(),
            "a named pipe is refused without waiting for a writer"
        );
    }

    #[test]
    fn subscription_capacity_is_positive_and_preserves_actual_descriptor_headroom() {
        let configured = |value: &str, limit, open| {
            DesktopServiceLimits::from_capacity(Some(std::ffi::OsStr::new(value)), limit, open)
        };
        assert_eq!(
            DesktopServiceLimits::from_capacity(None, 1024, 64)
                .unwrap()
                .subscriptions,
            256
        );
        for invalid in ["", "0", "-1", "+1", "1.5", "1\n", "184467440737095516160"] {
            assert!(configured(invalid, 1024, 64).is_err(), "{invalid:?}");
        }
        assert!(configured("414", 1024, 64).is_ok());
        assert!(configured("415", 1024, 64).is_err());
        assert!(configured("414", 1024, 66).is_err());
        assert!(configured("1", 64, 64).is_err());
        assert!(configured("1", 64, 65).is_err());
        assert!(DesktopServiceLimits::from_capacity(None, 512, 64).is_err());
    }

    #[test]
    fn a_full_relay_handoff_ends_only_the_excess_socket_even_with_an_inherited_copy() {
        seeddesk_test_seal::seal_test!();
        let (sender, _source) = channel::sync_channel(MAX_DESKTOP_SERVICE_REQUESTS);
        let call = || {
            let (caller, broker) = UnixStream::pair().unwrap();
            broker.set_nonblocking(true).unwrap();
            (
                OwnedFd::from(caller),
                IncomingServiceCall {
                    connection: broker.into(),
                    peer_pid: std::process::id(),
                    delegated_pid: None,
                    delegated_process: None,
                    register_principal_relay: false,
                    register_launch_bus: false,
                    thread_authority: false,
                    active_desktop: false,
                    body: vec![0; MAX_DESKTOP_SERVICE_MESSAGE_BYTES],
                    descriptor: Some(File::open("/dev/null").unwrap().into()),
                },
            )
        };
        let mut callers = Vec::new();
        for _ in 0..MAX_DESKTOP_SERVICE_REQUESTS {
            let (caller, pending) = call();
            assert!(queue_desktop_service_call(&sender, pending));
            callers.push(caller);
        }
        let (excess, pending) = call();
        let inherited = pending.connection.try_clone().unwrap();
        assert!(queue_desktop_service_call(&sender, pending));
        assert!(desktop_service::connection_closed(&excess));
        assert!(callers
            .iter()
            .all(|caller| !desktop_service::connection_closed(caller)));
        drop(inherited);
    }
}

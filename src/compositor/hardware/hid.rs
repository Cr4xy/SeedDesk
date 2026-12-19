//! Account HID access reconciliation, kept off the compositor event loop.
use super::*;
use crate::clock::{self, Watchdog};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

const LAUNCH_ACCESS: Watchdog = Watchdog::named("hid.launch_access");

/// Combines declared session HID devices with confined-app (vendor, product) requests,
/// deduplicating while preserving order.
pub(in crate::compositor) fn merge_session_hid_devices(
    session: &[SessionHidDevice],
    extras: impl IntoIterator<Item = SessionHidDevice>,
) -> Vec<SessionHidDevice> {
    let mut merged = Vec::with_capacity(session.len());
    for device in session.iter().copied().chain(extras) {
        if !merged.contains(&device) {
            merged.push(device);
        }
    }
    merged
}

/// One raw HID node as the kernel names it: the device and inode of its
/// `/dev` entry, and the device number it opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::compositor) struct HidNodeIdentity {
    device: u64,
    inode: u64,
    rdev: u64,
}

impl HidNodeIdentity {
    pub(in crate::compositor) fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            rdev: metadata.rdev(),
        }
    }
}

/// Raw HID nodes granted by the root service (which refuses keyboards, pointers, digitizers,
/// security keys, and any device with such an interface); these are the only nodes an app sandbox
/// may receive, and the set stays empty without that service.
#[derive(Clone, Default)]
pub(in crate::compositor) struct GrantedHidNodes(Arc<Mutex<BTreeSet<HidNodeIdentity>>>);

impl GrantedHidNodes {
    pub(in crate::compositor) fn snapshot(&self) -> BTreeSet<HidNodeIdentity> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn replace(&self, granted: BTreeSet<HidNodeIdentity>) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = granted;
    }
}

/// The nodes of `grants` the root service granted, and not merely tried.
fn applied_nodes(grants: &BTreeMap<PathBuf, Node>) -> BTreeSet<HidNodeIdentity> {
    grants
        .values()
        .filter(|node| node.applied)
        .map(|node| HidNodeIdentity {
            device: node.identity.0,
            inode: node.identity.1,
            rdev: node.identity.2,
        })
        .collect()
}

struct LaunchFence {
    deadline: Instant,
    answer: mpsc::Sender<()>,
}

impl LaunchFence {
    fn pending_at(&self, now: Instant) -> bool {
        now < self.deadline
    }
}

#[derive(Default)]
struct Policy {
    allowed: Vec<SessionHidDevice>,
    stopped: bool,
    launch_waiter: Option<LaunchFence>,
}

pub(super) struct FixedHidAccess {
    policy: Arc<Mutex<Policy>>,
    wake: mpsc::SyncSender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FixedHidAccess {
    pub(super) fn start(granted: GrantedHidNodes) -> std::io::Result<Self> {
        let policy = Arc::new(Mutex::new(Policy::default()));
        let worker_policy = policy.clone();
        let (wake, receive) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("hid-access".into())
            .spawn(move || reconcile(worker_policy, receive, granted))?;
        Ok(Self {
            policy,
            wake,
            thread: Some(thread),
        })
    }

    /// Preserve the old pre-launch attempt-before-spawn fence. All privileged
    /// work still runs on the worker. One whole-reconcile budget bounds the
    /// wait, including a busy earlier cycle, regardless of the node count.
    pub(super) fn before_launch(&self, allowed: &[SessionHidDevice]) {
        let deadline = LAUNCH_ACCESS.deadline(Duration::from_secs(1));
        let (send, receive) = mpsc::channel();
        {
            let mut policy = self.policy.lock().expect("HID policy lock");
            policy.allowed = allowed.to_vec();
            policy.launch_waiter = Some(LaunchFence {
                deadline,
                answer: send,
            });
        }
        let _ = self.wake.try_send(());
        loop {
            match receive.recv_timeout(LAUNCH_ACCESS.remaining(deadline)) {
                Ok(()) => break,
                Err(mpsc::RecvTimeoutError::Timeout) if !LAUNCH_ACCESS.expired(deadline) => {
                    continue
                }
                Err(_) => {
                    warn!(
                        event = "hid_device_launch_access_delayed",
                        "HID access refresh did not finish before launch; the worker will continue"
                    );
                    break;
                }
            }
        }
    }

    pub(super) fn refresh(&self, allowed: &[SessionHidDevice]) {
        let mut policy = self.policy.lock().expect("HID policy lock");
        if policy.allowed != allowed {
            policy.allowed = allowed.to_vec();
        }
        drop(policy);
        let _ = self.wake.try_send(());
    }
}

impl Drop for FixedHidAccess {
    fn drop(&mut self) {
        self.policy.lock().expect("HID policy lock").stopped = true;
        let _ = self.wake.try_send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn reconcile(
    worker_policy: Arc<Mutex<Policy>>,
    receive: mpsc::Receiver<()>,
    granted: GrantedHidNodes,
) {
    let mut grants = BTreeMap::<PathBuf, Node>::new();
    let mut retired = Vec::<Node>::new();
    let mut previous_allowed = Vec::new();
    let mut startup = true;
    loop {
        let _ = receive.recv_timeout(Duration::from_secs(1));
        let mut policy = worker_policy.lock().expect("HID policy lock");
        let (allowed, stopped) = (policy.allowed.clone(), policy.stopped);
        let launch_waiter = policy.launch_waiter.take();
        drop(policy);
        let declaration_changed = allowed != previous_allowed;
        previous_allowed = allowed.clone();
        if stopped {
            granted.replace(BTreeSet::new());
            retired.extend(grants.into_values());
            for node in retired {
                if let Err(error) = crate::privileged_hid::revoke(&node.file, node.product) {
                    warn!(event = "hid_device_access_restore_failed", %error,
                        "The root service could not restore HID access; its restoration record was retained");
                }
            }
            break;
        }
        if startup {
            // Fresh O_PATH handles let the service withdraw journals retained
            // by a previous broker for products this generation no longer uses.
            for (path, device, product) in visible_hid_nodes(None) {
                if allowed.contains(&product) {
                    continue;
                }
                if let Ok(file) = crate::privileged_hid::pin(&path) {
                    if let Ok(metadata) = file.metadata() {
                        if metadata.rdev() == device {
                            retired.push(Node::new(
                                file,
                                product,
                                Stamp::of(&metadata),
                                clock::behaviour(),
                            ));
                        }
                    }
                }
            }
            startup = false;
        }
        let nodes = declared_hid_nodes(&allowed);
        let mut next = BTreeMap::new();
        let mut service_succeeded = false;
        for (path, device, product) in nodes {
            let file = match crate::privileged_hid::pin(&path) {
                Ok(file) => file,
                Err(error) => {
                    warn!(event = "hid_device_access_failed", %error, path = %path.display());
                    continue;
                }
            };
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            if metadata.rdev() != device {
                continue;
            }
            let stamp = Stamp::of(&metadata);
            // A withdrawn policy may return while its revoke was
            // unavailable. Reclaim that lease instead of letting an
            // old retry withdraw a newly requested grant.
            let existing = grants
                .remove(&path)
                .and_then(|node| {
                    if node.product == product && node.identity == stamp.identity {
                        Some(node)
                    } else {
                        retired.push(node.retire(clock::behaviour()));
                        None
                    }
                })
                .or_else(|| {
                    retired
                        .iter()
                        .position(|node| node.product == product && node.identity == stamp.identity)
                        .map(|index| retired.swap_remove(index))
                });
            let mut node = match existing {
                Some(node) => node,
                None => Node::new(file, product, stamp, clock::behaviour()),
            };
            if declaration_changed && !node.applied {
                node.retry = Retry::pending(clock::behaviour());
            }
            // ACL/mode edits change ctime. A stable successfully granted
            // inode makes no root-service request at all.
            let force_pending = launch_waiter
                .as_ref()
                .is_some_and(|fence| fence.pending_at(LAUNCH_ACCESS.now()));
            if node.needs_grant(stamp, clock::behaviour(), force_pending) {
                match crate::privileged_hid::grant(&node.file, product) {
                    Ok(()) => {
                        if node.failed {
                            info!(event = "hid_device_access_recovered", path = %path.display());
                        }
                        node.applied = true;
                        node.failed = false;
                        node.retry = Retry::default();
                        service_succeeded = true;
                        if let Ok(metadata) = node.file.metadata() {
                            node.stamp = Stamp::of(&metadata);
                        }
                    }
                    Err(error) => {
                        if !node.failed {
                            warn!(event = "hid_device_access_failed", %error, path = %path.display(),
                                "The root service refused HID access; applications can use it only if the host already permits them");
                        }
                        node.failed = true;
                        node.applied = false;
                        node.stamp = stamp;
                        node.retry.fail(
                            clock::behaviour(),
                            matches!(
                                error.kind(),
                                std::io::ErrorKind::PermissionDenied
                                    | std::io::ErrorKind::InvalidInput
                            ),
                        );
                    }
                }
            }
            next.insert(path, node);
            if worker_policy.lock().expect("HID policy lock").stopped {
                break;
            }
        }
        retired.extend(
            grants
                .into_values()
                .map(|node| node.retire(clock::behaviour())),
        );
        retired.retain_mut(|node| {
            let now = clock::behaviour();
            if !node.retry.due(now, launch_waiter.as_ref().is_some_and(|fence| fence.pending_at(LAUNCH_ACCESS.now()))) {
                return true;
            }
            if let Err(error) = crate::privileged_hid::revoke(&node.file, node.product) {
                if !node.failed {
                    warn!(event = "hid_device_access_restore_failed", %error,
                        "The root service could not restore HID access; restoration will be retried");
                }
                node.failed = true;
                node.retry.fail(clock::behaviour(), false);
                true
            } else {
                service_succeeded = true;
                false
            }
        });
        if service_succeeded {
            for node in next.values_mut().chain(retired.iter_mut()) {
                node.retry.recovered(clock::behaviour());
            }
        }
        grants = next;
        // Published before a waiting launch is answered, so the launch binds
        // exactly what this pass left granted.
        granted.replace(applied_nodes(&grants));
        if let Some(waiter) = launch_waiter {
            let _ = waiter.answer.send(());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    identity: (u64, u64, u64),
    mode: u32,
    changed: (i64, i64),
}

impl Stamp {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            identity: (metadata.dev(), metadata.ino(), metadata.rdev()),
            mode: metadata.mode(),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

struct Node {
    file: fs::File,
    product: SessionHidDevice,
    identity: (u64, u64, u64),
    stamp: Stamp,
    applied: bool,
    failed: bool,
    retry: Retry,
}

impl Node {
    fn new(file: fs::File, product: SessionHidDevice, stamp: Stamp, now: Instant) -> Self {
        Self {
            file,
            product,
            identity: stamp.identity,
            stamp,
            applied: false,
            failed: false,
            retry: Retry::pending(now),
        }
    }

    fn needs_grant(&self, stamp: Stamp, now: Instant, force_pending: bool) -> bool {
        self.stamp != stamp || (!self.applied && self.retry.due(now, force_pending))
    }

    fn retire(mut self, now: Instant) -> Self {
        self.retry = Retry::pending(now);
        self.failed = false;
        self
    }
}

#[derive(Default)]
struct Retry {
    next: Option<Instant>,
    failures: u32,
}

impl Retry {
    fn pending(now: Instant) -> Self {
        Self {
            next: Some(now),
            failures: 0,
        }
    }

    fn due(&self, now: Instant, force_pending: bool) -> bool {
        self.next.is_some_and(|next| now >= next || force_pending)
    }

    fn fail(&mut self, now: Instant, permanent: bool) {
        self.failures = (self.failures + 1).min(5);
        self.next =
            (!permanent).then(|| now + Duration::from_secs((1_u64 << self.failures).min(30)));
    }

    fn recovered(&mut self, now: Instant) {
        if self.next.is_some() {
            *self = Self::pending(now);
        }
    }
}

#[cfg(test)]
#[path = "hid/tests.rs"]
mod tests;

//! What each launch makes the broker keep open.
//!
//! The broker's descriptor table is shared by every program of the session:
//! their connections, the buffers they hand over, the timelines they import.
//! Each launch has an account of the descriptors its programs make the broker
//! keep, held to a share of the table, and all launches together are held to
//! half of it, so a program that asks without end is refused, or ended, while
//! the broker still has descriptors for its own work.
//!
//! The descriptors libwayland holds inside a connection's own buffers are not
//! counted, so the table can still fill. Every listener of the broker
//! therefore survives a full table: one on a thread of its own takes its
//! connections through `AcceptRefusals` and pauses, one on the event loop
//! through `Runtime::accept_listener_connections` and the shared spare. A
//! thread that waits on a stop descriptor beside its listener lists the stop
//! first.
//!
//! Charges are counted where they are made, on the main thread, and given back
//! wherever their last owner is dropped, which for a buffer may be another
//! thread: the counters are atomics, and only the main thread decides by them.

use super::*;
use std::any::Any;

/// The charge an object keeps for as long as it lives, whatever it is.
pub(super) type KeptObjectCharge = Box<dyn Any + Send + Sync>;

/// How many connections one launch may have open. A launch is one started
/// program and everything it starts, so this is also how many graphical
/// programs one terminal may have running.
const MAX_LAUNCH_CONNECTIONS: usize = 256;

/// How many descriptors one launch may make the broker keep. A browser with
/// dozens of windows holds hundreds.
const MAX_LAUNCH_DESCRIPTORS: usize = 4096;

/// Socket, pidfd, and libwayland's dup of the socket.
const CONNECTION_DESCRIPTORS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DescriptorLimits {
    pub(super) connections: usize,
    pub(super) descriptors: usize,
    /// What all launches together may make the broker keep.
    pub(super) session: usize,
}

impl DescriptorLimits {
    pub(super) fn for_table(soft: u64) -> Self {
        let session = usize::try_from(soft / 2).unwrap_or(usize::MAX);
        Self {
            connections: MAX_LAUNCH_CONNECTIONS,
            descriptors: MAX_LAUNCH_DESCRIPTORS.min(session / 2),
            session,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeptDescriptor {
    Connection,
    ShmPool,
    DmabufPlane,
    SyncTimeline,
    HeldUpdate,
}

impl KeptDescriptor {
    fn name(self) -> &'static str {
        match self {
            Self::Connection => "connection",
            Self::ShmPool => "shm_pool",
            Self::DmabufPlane => "dmabuf_plane",
            Self::SyncTimeline => "sync_timeline",
            Self::HeldUpdate => "held_update",
        }
    }

    fn descriptors(self) -> usize {
        match self {
            Self::Connection => CONNECTION_DESCRIPTORS,
            Self::ShmPool | Self::DmabufPlane | Self::SyncTimeline | Self::HeldUpdate => 1,
        }
    }

    fn connections(self) -> usize {
        usize::from(self == Self::Connection)
    }
}

#[derive(Debug)]
pub(super) struct LaunchDescriptorAccount {
    /// Nothing for the account shared by connections no launch is found for.
    application_id: Option<String>,
    connections: AtomicUsize,
    descriptors: AtomicUsize,
    /// What all accounts together hold.
    session: Arc<AtomicUsize>,
    /// The launch was told once that it reached its limit, and has not come
    /// well below it since.
    refusing: AtomicBool,
    /// The same for the launch's limit of windows and menus
    /// (`MAX_LAUNCH_SHELL_SURFACES`).
    refusing_shell_surfaces: AtomicBool,
}

impl LaunchDescriptorAccount {
    fn new(application_id: Option<String>, session: &Arc<AtomicUsize>) -> Arc<Self> {
        Arc::new(Self {
            application_id,
            connections: AtomicUsize::new(0),
            descriptors: AtomicUsize::new(0),
            session: Arc::clone(session),
            refusing: AtomicBool::new(false),
            refusing_shell_surfaces: AtomicBool::new(false),
        })
    }

    pub(super) fn application_id(&self) -> Option<&str> {
        self.application_id.as_deref()
    }

    /// Notes that the launch was refused a window or menu: whether this is
    /// the first refusal since it last came well below its limit, which is
    /// the one worth a warning.
    pub(super) fn first_shell_surface_refusal(&self) -> bool {
        !self.refusing_shell_surfaces.swap(true, Ordering::AcqRel)
    }

    /// Notes that the launch holds at most half its windows and menus, so
    /// that reaching the limit again is named again.
    pub(super) fn shell_surfaces_well_below_limit(&self) {
        self.refusing_shell_surfaces.store(false, Ordering::Release);
    }

    fn held(&self) -> usize {
        self.descriptors.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn usage(&self) -> (usize, usize) {
        (self.connections.load(Ordering::Acquire), self.held())
    }

    fn charge(self: &Arc<Self>, kind: KeptDescriptor) -> DescriptorCharge {
        self.connections
            .fetch_add(kind.connections(), Ordering::AcqRel);
        self.descriptors
            .fetch_add(kind.descriptors(), Ordering::AcqRel);
        self.session.fetch_add(kind.descriptors(), Ordering::AcqRel);
        DescriptorCharge {
            account: Arc::clone(self),
            kind,
        }
    }
}

/// One charge on an account, given back when it is dropped.
#[derive(Debug)]
pub(super) struct DescriptorCharge {
    account: Arc<LaunchDescriptorAccount>,
    kind: KeptDescriptor,
}

impl DescriptorCharge {
    pub(super) fn account(&self) -> &Arc<LaunchDescriptorAccount> {
        &self.account
    }
}

impl Drop for DescriptorCharge {
    fn drop(&mut self) {
        let Self { account, kind } = self;
        account
            .connections
            .fetch_sub(kind.connections(), Ordering::AcqRel);
        account
            .descriptors
            .fetch_sub(kind.descriptors(), Ordering::AcqRel);
        account
            .session
            .fetch_sub(kind.descriptors(), Ordering::AcqRel);
    }
}

enum Refusal {
    Launch,
    /// The session's total is reached and this launch holds the most.
    Session,
}

pub(super) struct DescriptorAccounts {
    limits: DescriptorLimits,
    session: Arc<AtomicUsize>,
    launches: BTreeMap<DesktopApplicationInstance, Weak<LaunchDescriptorAccount>>,
    /// Shared by every connection no launch is found for.
    unattributed: Arc<LaunchDescriptorAccount>,
    /// Ending launches whose held descriptors are excluded from the session total so one flood
    /// kills only one launch.
    ending: Vec<Weak<LaunchDescriptorAccount>>,
}

impl DescriptorAccounts {
    pub(super) fn new(limits: DescriptorLimits) -> Self {
        let session = Arc::new(AtomicUsize::new(0));
        Self {
            limits,
            unattributed: LaunchDescriptorAccount::new(None, &session),
            session,
            launches: BTreeMap::new(),
            ending: Vec::new(),
        }
    }

    pub(super) fn set_limits(&mut self, limits: DescriptorLimits) {
        self.limits = limits;
    }

    pub(super) fn of_launch(
        &mut self,
        application_id: &str,
        instance: DesktopApplicationInstance,
    ) -> Arc<LaunchDescriptorAccount> {
        if let Some(account) = self.launches.get(&instance).and_then(Weak::upgrade) {
            return account;
        }
        self.launches
            .retain(|_, account| account.strong_count() > 0);
        let account = LaunchDescriptorAccount::new(Some(application_id.to_owned()), &self.session);
        self.launches.insert(instance, Arc::downgrade(&account));
        account
    }

    pub(super) fn of_application(
        &mut self,
        application: Option<&ApplicationConnectionIdentity>,
    ) -> Arc<LaunchDescriptorAccount> {
        match application {
            Some(identity) => self.of_launch(&identity.application_id, identity.instance),
            None => Arc::clone(&self.unattributed),
        }
    }

    /// The account every descriptor `client` makes the broker keep is charged
    /// to. An X server is a client the broker starts rather than accepts, and
    /// carries its launch's account in its own client data.
    pub(super) fn of_client(&self, client: &Client) -> Arc<LaunchDescriptorAccount> {
        self.of_client_data(
            client.get_data::<ClientState>(),
            client.get_data::<XWaylandClientData>(),
        )
    }

    fn of_client_data(
        &self,
        accepted: Option<&ClientState>,
        x_server: Option<&XWaylandClientData>,
    ) -> Arc<LaunchDescriptorAccount> {
        accepted
            .and_then(|state| state.descriptor_account.clone())
            .or_else(|| {
                x_server?
                    .user_data()
                    .get::<Arc<LaunchDescriptorAccount>>()
                    .cloned()
            })
            .unwrap_or_else(|| Arc::clone(&self.unattributed))
    }

    /// What every account but those of launches being ended holds.
    fn counted(&mut self) -> usize {
        self.ending.retain(|account| account.strong_count() > 0);
        let ending: usize = self
            .ending
            .iter()
            .filter_map(Weak::upgrade)
            .map(|account| account.held())
            .sum();
        self.session.load(Ordering::Acquire).saturating_sub(ending)
    }

    fn is_ending(&self, account: &Arc<LaunchDescriptorAccount>) -> bool {
        self.ending
            .iter()
            .any(|ending| std::ptr::eq(ending.as_ptr(), Arc::as_ptr(account)))
    }

    fn heaviest(&self) -> Option<Arc<LaunchDescriptorAccount>> {
        self.launches
            .values()
            .filter_map(Weak::upgrade)
            .chain(std::iter::once(Arc::clone(&self.unattributed)))
            .max_by_key(|account| account.held())
            .filter(|account| account.held() > 0)
    }

    /// Takes `account` out of use: its clients are being ended, and a program
    /// of the same launch that connects afterwards starts a new one.
    fn retire(&mut self, account: &Arc<LaunchDescriptorAccount>) {
        self.launches
            .retain(|_, launch| !std::ptr::eq(launch.as_ptr(), Arc::as_ptr(account)));
        if Arc::ptr_eq(&self.unattributed, account) {
            self.unattributed = LaunchDescriptorAccount::new(None, &self.session);
        }
        self.ending.push(Arc::downgrade(account));
    }

    fn within_launch_limit(&self, account: &LaunchDescriptorAccount, kind: KeptDescriptor) -> bool {
        let connections = account.connections.load(Ordering::Acquire);
        let descriptors = account.held();
        let within = connections + kind.connections() <= self.limits.connections
            && descriptors + kind.descriptors() <= self.limits.descriptors;
        if within {
            // A launch that came well below its limit and reaches it again is
            // named again.
            if connections <= self.limits.connections / 2
                && descriptors <= self.limits.descriptors / 2
            {
                account.refusing.store(false, Ordering::Release);
            }
        } else if !account.refusing.swap(true, Ordering::AcqRel) {
            warn!(
                event = "wayland_launch_descriptor_limit_reached",
                application_id = ?account.application_id,
                kind = kind.name(),
                connections,
                held = descriptors,
                "this launch's programs make the display server keep too much open"
            );
        }
        within
    }
}

impl WaylandState {
    /// Charges `account` for one more `kind`, or refuses it. At the session's
    /// total the launch holding the most is ended first.
    fn charge_descriptors(
        &mut self,
        account: &Arc<LaunchDescriptorAccount>,
        kind: KeptDescriptor,
    ) -> std::result::Result<DescriptorCharge, Refusal> {
        let accounts = &mut self.descriptor_accounts;
        if accounts.is_ending(account) {
            return Err(Refusal::Session);
        }
        if !accounts.within_launch_limit(account, kind) {
            return Err(Refusal::Launch);
        }
        let limit = accounts.limits.session;
        let reached = |held: usize| held + kind.descriptors() > limit;
        if reached(accounts.session.load(Ordering::Acquire)) && reached(accounts.counted()) {
            if let Some(heaviest) = accounts.heaviest() {
                self.end_descriptor_flood(&heaviest);
                if Arc::ptr_eq(&heaviest, account) {
                    return Err(Refusal::Session);
                }
            }
        }
        Ok(account.charge(kind))
    }

    fn end_descriptor_flood(&mut self, account: &Arc<LaunchDescriptorAccount>) {
        let display = self.display_handle.clone();
        let mut clients = Vec::new();
        let backend = display.backend_handle();
        backend.with_all_clients(|id| clients.push(id));
        clients.retain(|id| {
            backend.get_client_data(id.clone()).is_ok_and(|data| {
                let charged = self
                    .descriptor_accounts
                    .of_client_data(data.downcast_ref(), data.downcast_ref());
                Arc::ptr_eq(&charged, account)
            })
        });
        warn!(
            event = "wayland_launch_descriptor_flood_disconnected",
            application_id = ?account.application_id,
            held = account.held(),
            clients = clients.len(),
            "the launch that made the display server keep the most open was disconnected"
        );
        self.descriptor_accounts.retire(account);
        for id in clients {
            wayland_client::post_display_no_memory(
                &display,
                &id,
                "this application made the display server keep too much open",
            );
        }
    }

    pub(super) fn admit_connection(
        &mut self,
        application: Option<&ApplicationConnectionIdentity>,
    ) -> Option<DescriptorCharge> {
        let account = self.descriptor_accounts.of_application(application);
        self.charge_descriptors(&account, KeptDescriptor::Connection)
            .ok()
    }

    /// Admits one more `kind` for `client`, or ends that client with
    /// `wl_display.no_memory`, which frees what it held.
    pub(super) fn admit_descriptor(
        &mut self,
        client: &Client,
        kind: KeptDescriptor,
    ) -> Option<DescriptorCharge> {
        let account = self.descriptor_accounts.of_client(client);
        match self.charge_descriptors(&account, kind) {
            Ok(charge) => Some(charge),
            Err(refusal) => {
                let display = self.display_handle.clone();
                wayland_client::post_display_no_memory(
                    &display,
                    &client.id(),
                    match refusal {
                        Refusal::Launch => {
                            "this application reached its limit of what the display server keeps open for it"
                        }
                        Refusal::Session => {
                            "this application made the display server keep too much open"
                        }
                    },
                );
                None
            }
        }
    }

    pub(super) fn admit_kept_object(
        &mut self,
        client: &Client,
        kind: KeptDescriptor,
    ) -> Option<KeptObjectCharge> {
        let charge = self.admit_descriptor(client, kind)?;
        Some(Box::new(charge))
    }

    pub(super) fn charge_x_server_to(
        &mut self,
        client: &Client,
        application_id: &str,
        instance: DesktopApplicationInstance,
    ) {
        let account = self.descriptor_accounts.of_launch(application_id, instance);
        if let Some(data) = client.get_data::<XWaylandClientData>() {
            data.user_data().insert_if_missing_threadsafe(|| account);
        }
    }

    #[cfg(test)]
    pub(super) fn launch_descriptors(
        &self,
        instance: DesktopApplicationInstance,
    ) -> (usize, usize) {
        self.descriptor_accounts
            .launches
            .get(&instance)
            .and_then(Weak::upgrade)
            .map_or((0, 0), |account| account.usage())
    }

    #[cfg(test)]
    pub(super) fn session_descriptors(&self) -> usize {
        self.descriptor_accounts.session.load(Ordering::Acquire)
    }
}

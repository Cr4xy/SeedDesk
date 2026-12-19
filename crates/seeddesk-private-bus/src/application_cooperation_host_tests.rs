use super::*;
use crate::application_cooperation::{
    discovery::Bus,
    test_support::{pair, peer_bus},
};
use seeddesk_core::cooperation_host;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct Domains {
    states: BTreeMap<LeaseId, std::result::Result<bool, &'static str>>,
    job: Option<Job>,
}
impl Domain for Domains {
    fn source_event(&mut self, _: &SourceEvent, _: &mut Registry, _: &mut Transport) -> Result<()> {
        Ok(())
    }
}
impl HostDomains for Domains {
    fn register(
        &mut self,
        lease: LeaseId,
        bus: PeerIdentity,
        _: CooperationRegistry,
        _: String,
        registry: &mut Registry,
    ) -> Result<()> {
        registry.register(lease, bus, BTreeSet::new())?;
        self.states.insert(lease, Ok(false));
        Ok(())
    }
    fn ready(&self, lease: LeaseId, _: &Transport) -> Result<bool> {
        self.states
            .get(&lease)
            .copied()
            .unwrap_or(Err("unknown controller"))
            .map_err(anyhow::Error::msg)
    }
    fn deregister(
        &mut self,
        lease: LeaseId,
        registry: &mut Registry,
        _: &mut Transport,
    ) -> Result<()> {
        self.states.remove(&lease);
        registry.release(lease);
        Ok(())
    }
    fn turn(&mut self, _: &mut Registry, _: &mut Transport) -> Result<()> {
        Ok(())
    }
    fn poll_entries(&self) -> Vec<libc::pollfd> {
        Vec::new()
    }
    fn has_buffered_messages(&self) -> bool {
        false
    }
    fn take_setup(&mut self, _: u64, _: &Transport) -> Result<Option<Job>> {
        Ok(self.job.take())
    }
    fn complete_setup(
        &mut self,
        _: Box<dyn Any + Send>,
        _: &mut Registry,
        _: &mut Transport,
    ) -> Vec<LeaseId> {
        Vec::new()
    }
}

fn host() -> (Host<Domains>, UnixStream) {
    let (control, peer) = UnixStream::pair().unwrap();
    (
        Host::new(control, Domains::default(), unsafe { libc::getuid() }).unwrap(),
        peer,
    )
}

fn attach(host: &mut Host<Domains>, id: u64, bus: PeerIdentity) -> (UnixStream, Bus) {
    let (mut connection, remote) = pair();
    connection.unique_name = format!(":host.{id}");
    host.transport
        .insert_test_source(bus.clone(), connection, BTreeMap::new());
    host.domains
        .register(
            LeaseId(id),
            bus.clone(),
            CooperationRegistry::default(),
            String::new(),
            &mut host.registry,
        )
        .unwrap();
    let (stream, peer) = UnixStream::pair().unwrap();
    stream.set_nonblocking(true).unwrap();
    host.buses.insert(
        id,
        BusLease {
            bus,
            stream: EndOnDrop::new(stream),
        },
    );
    host.awaiting.insert(id);
    (peer, remote)
}
fn reply(host: &mut Host<Domains>, peer: &UnixStream) -> HostReply {
    host.replies.flush(&host.control).unwrap();
    assert!(readable(peer.as_raw_fd()).unwrap());
    cooperation_host::receive_reply(peer).unwrap()
}

#[test]
fn startup_acknowledgements_wait_for_source_and_domain_readiness() {
    let directory = tempfile::tempdir().unwrap();
    let (identity, _listener) = peer_bus(directory.path(), "bus", "a");
    let (mut host, peer) = host();
    let (_lease, _remote) = attach(&mut host, 1, identity);
    host.acknowledge_ready().unwrap();
    host.replies.flush(&host.control).unwrap();
    assert!(!readable(peer.as_raw_fd()).unwrap());
    host.domains.states.insert(LeaseId(1), Ok(true));
    host.acknowledge_ready().unwrap();
    assert_eq!(reply(&mut host, &peer), HostReply::Ready { lease: 1 });
    assert!(host.awaiting.is_empty());
}

#[test]
fn failed_controller_setup_preserves_healthy_controller_leases() {
    let directory = tempfile::tempdir().unwrap();
    let (a, _a) = peer_bus(directory.path(), "a", "a");
    let (b, _b) = peer_bus(directory.path(), "b", "a");
    let (mut host, peer) = host();
    let (mut failed, _remote_a) = attach(&mut host, 1, a);
    let (_healthy, _remote_b) = attach(&mut host, 2, b);
    host.domains
        .states
        .insert(LeaseId(1), Err("only this controller failed"));
    host.domains.states.insert(LeaseId(2), Ok(true));
    host.acknowledge_ready().unwrap();
    assert_eq!(reply(&mut host, &peer), HostReply::Refused { lease: 1 });
    assert_eq!(reply(&mut host, &peer), HostReply::Ready { lease: 2 });
    assert!(!host.buses.contains_key(&1));
    assert!(host.buses.contains_key(&2));
    use std::io::Read;
    let mut byte = [0];
    assert_eq!(failed.read(&mut byte).unwrap(), 0);
}

#[test]
fn stalled_setup_keeps_launch_and_control_dispatch_available() {
    let directory = tempfile::tempdir().unwrap();
    let (identity, _listener) = peer_bus(directory.path(), "b", "a");
    let connected = UnixStream::connect(&identity.socket.path).unwrap();
    let pid = std::process::id();
    let process = seeddesk_core::process_facts::reference(
        &std::path::PathBuf::from(format!("/proc/{pid}")),
        pid,
    )
    .unwrap()
    .unwrap();
    let (mut host, peer) = host();
    let (started, entered) = std::sync::mpsc::sync_channel(0);
    let (release, held) = std::sync::mpsc::sync_channel(1);
    let release = Arc::new(std::sync::Mutex::new(Some(release)));
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled_job = Arc::clone(&cancelled);
    let release_on_cancel = Arc::clone(&release);
    host.domains.job = Some(Job::new(
        1,
        move || {
            started.send(()).unwrap();
            held.recv().unwrap();
        },
        Arc::new(move || {
            cancelled_job.store(true, Ordering::Release);
            if let Some(release) = release_on_cancel.lock().unwrap().take() {
                let _ = release.send(());
            }
        }),
    ));
    host.schedule_jobs().unwrap();
    entered.recv().unwrap();
    let (stream, _lease_peer) = UnixStream::pair().unwrap();
    use std::os::fd::AsFd;
    cooperation_host::send_control(
        &peer,
        &HostControl::RegisterLaunch {
            lease: 3,
            bus: HostBusIdentity {
                socket_path: identity.socket.path.clone(),
                socket_device: identity.socket.device,
                socket_inode: identity.socket.inode,
                guid: identity.guid.clone(),
                peer_pid: process.pid,
                peer_start_ticks: process.start_ticks,
            },
            registry: CooperationRegistry::default(),
            registry_path: directory.path().join("registry.json"),
            separate: false,
            application: String::new(),
        },
        &[connected.as_fd(), stream.as_fd()],
    )
    .unwrap();
    assert!(host.control_turn().unwrap());
    assert!(host.buses.contains_key(&3));
    assert!(host.awaiting.contains(&3));
    // Terminal host Drop cancels and joins the still-blocked setup.
    drop(host);
    assert!(cancelled.load(Ordering::Acquire));
}

#[test]
fn empty_host_waits_for_the_brokers_explicit_retirement_fence() {
    let (mut host, peer) = host();
    assert!(host.control_turn().unwrap());
    host.turn().unwrap();
    assert!(host.buses.is_empty());
    cooperation_host::send_control(&peer, &HostControl::Stop {}, &[]).unwrap();
    assert!(!host.control_turn().unwrap());
}

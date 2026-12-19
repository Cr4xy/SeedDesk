//! Session-lifetime network policy using SSHFS and the one common GVfs owner.
use crate::login_agent::login_agent;
#[cfg(test)]
use crate::login_agent::login_agent_from_bus;
use anyhow::{bail, Context, Result};
use seeddesk_core::{
    network_locations_protocol as wire, session_filesystems as mounts,
    spawner::{ChildCommand, ChildValue, Program, Slot},
};
#[cfg(test)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::BTreeMap,
    fs::{self},
    io::{Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{net::UnixListener, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};
use wire::{Connection, Location, Question, Reply, Request, State};

/// A connected client has not completed one request or consumed its reply.
const SERVICE_REQUEST: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.network_location_request");
const FIRST_CONNECTION: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.network_location_first_connection");
const CONNECTION_STOP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.network_location_connection_stop");
/// Waits for a killed probe process group to exit.
const GROUP_STOP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.network_location_group_stop");
const MOUNT_PROBE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.network_location_probe");
/// Waits for a connection thread to let go of a location being disconnected.
const DISCONNECT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.network_location_disconnect");

#[path = "network_locations_native.rs"]
mod native;
#[path = "network_servers.rs"]
mod servers;
#[path = "ssh_hosts.rs"]
mod ssh_hosts;

/// An asynchronous completion belongs to one service and one connection attempt.
/// This is diagnostic identity, never the secret authorizing an askpass helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Attempt {
    service: uuid::Uuid,
    sequence: u64,
}

/// The boundaries that require a process, another service, or the kernel.
/// Production always uses `System`; tests supply owned peers while retaining
/// the dispatcher, persistence, authentication and reconciliation below.
trait Host: Send + Sync {
    fn native_call(
        &self,
        request: &seeddesk_core::gvfs_protocol::Request,
    ) -> std::result::Result<
        seeddesk_core::gvfs_protocol::Reply,
        seeddesk_core::gvfs_protocol::Failure,
    > {
        seeddesk_core::gvfs_protocol::call(request, &seeddesk_core::gvfs_protocol::FRAME_CLOCK)
            .map_err(|_| native::unreachable())
    }
    fn native_custody_path(&self) -> Option<PathBuf> {
        None
    }
    fn broker_socket(&self) -> PathBuf {
        seeddesk_core::desktop_service::socket_path(unsafe { libc::getuid() })
    }
    fn helper_command<'a>(&self) -> Result<(ChildCommand<'a>, PathBuf)> {
        let helper = fs::read_link("/proc/self/exe")?;
        let mut command = ChildCommand::new(Program::path(&helper));
        command
            .envs(std::env::vars_os())
            .arg(crate::sshfs_helper::ARGUMENT);
        if let Ok(directory) = std::env::current_dir() {
            command.current_dir(directory);
        }
        Ok((command, helper))
    }
    fn login_agent(&self) -> Result<Option<PathBuf>> {
        login_agent(unsafe { libc::getuid() })
    }
    fn probe(&self, _attempt: Attempt, path: &Path, pending: &mut Option<Child>) -> bool {
        probe(path, pending)
    }
    fn behaviour(&self) -> Instant {
        seeddesk_core::clock::behaviour()
    }
    fn wait(&self, _attempt: Attempt) {
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt a connection's mount, helper and questions are supervised on
        // this cadence: the mount table and the helper announce nothing it waits on
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(100)));
    }
    fn question_published(&self, _attempt: Attempt, _serial: u64) {}
    fn question_waiting(&self, _attempt: Attempt, _serial: u64) {}
    fn spawn(&self, work: Box<dyn FnOnce() + Send>) {
        thread::spawn(work);
    }
}
struct System;
impl Host for System {
    fn native_custody_path(&self) -> Option<PathBuf> {
        Some(
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }))
                })
                .join("seeddesk-network-leases.json"),
        )
    }
}

struct Running {
    native: Option<native::Lease>,
    native_reconnect: bool,
    view: Connection,
    token: String,
    attempt: Option<Attempt>,
    cancel: bool,
    disconnect_error: Option<String>,
    answer: Option<mpsc::SyncSender<Option<String>>>,
    /// Admission and waiting share the deadline, so scheduler order never
    /// makes an answer after expiry valid or a timely queued answer invalid.
    answer_deadline: Option<Instant>,
}
struct Service {
    host: Arc<dyn Host>,
    incarnation: uuid::Uuid,
    next_attempt: u64,
    changed: Arc<Condvar>,
    locations: BTreeMap<String, Running>,
    next_question: u64,
    native_worker: bool,
    native_refresh: bool,
    native_owner: Option<String>,
    native_revision: u64,
    native_retired: Vec<String>,
    native_custody: Option<Vec<u8>>,
    home: PathBuf,
}
type Shared = Arc<Mutex<Service>>;
static PENDING_REAPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn saved_path(home: &Path) -> PathBuf {
    home.join(".config/seeddesk/network-locations.json")
}

fn persist(service: &Service) -> Result<()> {
    let bytes = serde_json::to_vec(
        &service
            .locations
            .values()
            .map(|r| &r.view.location)
            .collect::<Vec<_>>(),
    )?;
    crate::write_private_file(&saved_path(&service.home), &bytes)
}

fn entry(location: Location, uid: u32) -> Running {
    Running {
        native: None,
        native_reconnect: false,
        view: Connection {
            local_path: if location.transport() == wire::Transport::Sshfs {
                mounts::root(uid).join(&location.id)
            } else {
                PathBuf::new()
            },
            location,
            state: State::Disconnected,
            mount_identity: None,
            native: None,
            detail: String::new(),
            question: None,
        },
        token: String::new(),
        attempt: None,
        cancel: false,
        disconnect_error: None,
        answer: None,
        answer_deadline: None,
    }
}

pub fn run() -> Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is missing")?);
    let uid = unsafe { libc::getuid() };
    let listener =
        wire::listen().context("another network location service already owns this session")?;
    let shared = start(home, Arc::new(System))?;
    serve(listener, shared, uid)
}

fn start(home: PathBuf, host: Arc<dyn Host>) -> Result<Shared> {
    let uid = unsafe { libc::getuid() };
    let mut service = Service {
        host,
        incarnation: uuid::Uuid::new_v4(),
        next_attempt: 0,
        changed: Arc::new(Condvar::new()),
        locations: BTreeMap::new(),
        // Randomize start to avoid stale matches across restarts; >> 1 avoids overflow.
        next_question: uuid::Uuid::new_v4().as_u64_pair().1 >> 1,
        home,
        native_worker: false,
        native_refresh: false,
        native_owner: None,
        native_revision: 0,
        native_retired: Vec::new(),
        native_custody: None,
    };
    match fs::File::open(saved_path(&service.home)) {
        Ok(file) => {
            let locations: Vec<Location> =
                serde_json::from_reader(file.take(wire::MAX_PACKET as u64))?;
            if locations.len() > wire::MAX_LOCATIONS {
                bail!("too many saved network locations");
            }
            for location in locations {
                location.validate().map_err(anyhow::Error::msg)?;
                if service
                    .locations
                    .insert(location.id.clone(), entry(location, uid))
                    .is_some()
                {
                    bail!("duplicate saved location identity");
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // A replaced helper cannot claim a mount as a newly established connection.
    // The broker keeps its exact identity; the UI can safely request disconnect.
    {
        let answer = broker(service.host.as_ref(), mounts::Operation::List, None)
            .context("Could not inspect this session's existing mounts")?;
        for mount in answer.mounts {
            if let Some(r) = service.locations.get_mut(&mount.name) {
                if r.view.location.transport() != wire::Transport::Sshfs {
                    continue;
                }
                r.view.mount_identity = Some(mount.identity);
                r.view.state = State::Unavailable;
                r.view.detail = "The connection helper restarted. Disconnect this folder, then reconnect. Open files may need reopening.".into();
            }
        }
    }
    native::restore(&mut service)?;
    let automatic = service
        .locations
        .values()
        .filter(|r| {
            r.view.location.on_session_start
                && r.view.mount_identity.is_none()
                && r.native.is_none()
        })
        .map(|r| r.view.location.id.clone())
        .collect::<Vec<_>>();
    let shared = Arc::new(Mutex::new(service));
    native::kick(&shared, true);
    for id in automatic {
        let _ = connect(&shared, &id, false);
    }
    Ok(shared)
}

fn serve(listener: UnixListener, shared: Shared, uid: u32) -> Result<()> {
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for stream in listener.incoming() {
        let mut stream = stream?;
        if seeddesk_filesystem::socket_peer::peer_uid(&stream).ok() != Some(uid) {
            continue;
        }
        // + 16 reserves connection slots for List, Answer, and Disconnect when all locations block
        // in askpass.
        if active.fetch_add(1, std::sync::atomic::Ordering::AcqRel) >= wire::MAX_LOCATIONS + 16 {
            active.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            continue;
        }
        let shared = Arc::clone(&shared);
        let active = Arc::clone(&active);
        thread::spawn(move || {
            serve_request(&shared, &mut stream);
            active.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        });
    }
    Ok(())
}

fn serve_request(shared: &Shared, stream: &mut std::os::unix::net::UnixStream) {
    let timeout = Some(Duration::from_secs(2));
    let Ok(mut watched) =
        seeddesk_core::unix_socket::Watched::new(stream, SERVICE_REQUEST, timeout, timeout)
    else {
        return;
    };
    if let Ok(request) = wire::read_packet::<Request>(&mut watched) {
        let reply = handle(shared, request);
        let _ = wire::write_packet(&mut watched, &reply);
    }
}

fn snapshot(shared: &Shared) -> Reply {
    Reply {
        connections: shared
            .lock()
            .unwrap()
            .locations
            .values()
            .map(|r| r.view.clone())
            .collect(),
        ..Reply::default()
    }
}

fn handle(shared: &Shared, request: Request) -> Reply {
    match request {
        Request::Current { request } if !matches!(*request, Request::Current { .. }) => {
            handle_current(shared, *request)
        }
        Request::Current { .. } => Reply {
            error: Some("That network location request is not supported.".into()),
            ..Reply::default()
        },
        request => handle_current(shared, request),
    }
}

fn handle_current(shared: &Shared, request: Request) -> Reply {
    let result = match request {
        Request::Current { .. } => unreachable!("unwrapped by handle"),
        Request::List => {
            native::kick(shared, true);
            Ok(())
        }
        Request::Servers => {
            let found = servers::search();
            return match found {
                Ok(found) => Reply {
                    found: Some(found),
                    ..snapshot(shared)
                },
                Err(error) => Reply {
                    found: Some(Vec::new()),
                    error: Some(error),
                    ..snapshot(shared)
                },
            };
        }
        Request::Shares { server } => {
            return Reply {
                shares: Some(servers::shares(&server)),
                ..snapshot(shared)
            };
        }
        Request::Hosts => {
            let home = shared.lock().unwrap().home.clone();
            let inventory = ssh_hosts::discover(&home, Path::new("/etc/ssh/ssh_config"));
            return Reply {
                hosts: inventory.hosts,
                hosts_refreshed: true,
                discovery_notes: inventory.notes,
                ..snapshot(shared)
            };
        }
        Request::Save {
            location,
            connect: now,
        } => {
            let id = location.id.clone();
            save(shared, location).and_then(|()| {
                if now {
                    connect(shared, &id, true)
                } else {
                    Ok(())
                }
            })
        }
        Request::Connect { id } => connect(shared, &id, true),
        Request::Disconnect { id } => disconnect(shared, &id),
        Request::Forget { id } => {
            let mut service = shared.lock().unwrap();
            if service.locations.get(&id).is_some_and(|r| {
                native::held(r)
                    || !r.token.is_empty()
                    || r.view.mount_identity.is_some()
                    || matches!(r.view.state, State::Connecting | State::Disconnecting)
            }) {
                Err(anyhow::anyhow!("Disconnect this folder before forgetting it. Files open in other applications keep the connection busy; no remote files will be deleted."))
            } else {
                let old = service.locations.remove(&id);
                match persist(&service) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        if let Some(old) = old {
                            service.locations.insert(id, old);
                        }
                        Err(e)
                    }
                }
            }
        }
        Request::Answer { id, serial, answer } => {
            if answer.as_ref().is_some_and(|value| value.len() > 4096) {
                return Reply {
                    error: Some("That authentication answer is too long. Enter it again.".into()),
                    ..snapshot(shared)
                };
            }
            let cancelled = answer.is_none();
            let mut service = shared.lock().unwrap();
            service.changed.notify_all();
            let now = service.host.behaviour();
            if let Some(r) = service
                .locations
                .get_mut(&id)
                .filter(|r| r.view.question.as_ref().is_some_and(|q| q.serial == serial))
            {
                if r.answer_deadline.is_none_or(|deadline| now >= deadline) {
                    if let Some(sender) = r.answer.take() {
                        let _ = sender.try_send(None);
                    }
                    r.view.question = None;
                    r.answer_deadline = None;
                    drop(service);
                    return Reply {
                        error: Some(
                            "That authentication question has ended. Connect again.".into(),
                        ),
                        ..snapshot(shared)
                    };
                }
                if let Some(sender) = r.answer.take() {
                    let _ = sender.try_send(answer);
                }
                r.view.question = None;
                r.answer_deadline = None;
                if cancelled {
                    // Cancelling one prompt cancels the connection through
                    // ordinary unmount, instead of letting OpenSSH ask again.
                    drop(service);
                    disconnect(shared, &id)
                } else {
                    r.view.state = State::Connecting;
                    Ok(())
                }
            } else {
                Err(anyhow::anyhow!(
                    "That authentication question has ended. Connect again."
                ))
            }
        }
        Request::NativeAnswer {
            id,
            attempt,
            mount,
            serial,
            answer,
        } => native::answer(shared, &id, attempt, mount, serial, answer),
        Request::Askpass {
            id,
            token,
            text,
            confirmation,
        } => return question(shared, id, token, text, confirmation),
    };
    let mut reply = snapshot(shared);
    reply.error = result.err().map(|e| format!("{e:#}"));
    reply
}

fn save(shared: &Shared, location: Location) -> Result<()> {
    location.validate().map_err(anyhow::Error::msg)?;
    let mut service = shared.lock().unwrap();
    if service.locations.get(&location.id).is_some_and(|r| {
        native::held(r)
            || !r.token.is_empty()
            || r.view.mount_identity.is_some()
            || matches!(r.view.state, State::Connecting | State::Disconnecting)
    }) {
        bail!("Disconnect this folder before editing its connection settings.");
    }
    if service.locations.len() >= wire::MAX_LOCATIONS
        && !service.locations.contains_key(&location.id)
    {
        bail!("Too many saved locations. Forget one first.");
    }
    let id = location.id.clone();
    let old = service
        .locations
        .insert(id.clone(), entry(location, unsafe { libc::getuid() }));
    if let Err(e) = persist(&service) {
        service.locations.remove(&id);
        if let Some(old) = old {
            service.locations.insert(id, old);
        }
        return Err(e);
    }
    Ok(())
}

fn broker(
    host: &dyn Host,
    operation: mounts::Operation,
    descriptor: Option<&std::os::fd::OwnedFd>,
) -> Result<mounts::Answer> {
    let body = serde_json::to_vec(
        &serde_json::json!({"service": "session_filesystem", "operation": operation}),
    )?;
    let reply = seeddesk_core::desktop_service::call(
        &host.broker_socket(),
        &body,
        descriptor,
        None,
        Duration::from_secs(8),
    )?;
    let answer: mounts::Answer = serde_json::from_slice(&reply)?;
    if let Some(error) = &answer.error {
        bail!("{error}");
    }
    Ok(answer)
}

fn broker_descriptor(
    host: &dyn Host,
    operation: mounts::Operation,
) -> Result<(mounts::Answer, std::os::fd::OwnedFd)> {
    let body = serde_json::to_vec(
        &serde_json::json!({"service": "session_filesystem", "operation": operation}),
    )?;
    let reply = seeddesk_core::desktop_service::call_with_descriptor(
        &host.broker_socket(),
        &body,
        Duration::from_secs(8),
    )?;
    let answer: mounts::Answer = serde_json::from_slice(&reply.body)?;
    if let Some(error) = &answer.error {
        bail!("{error}");
    }
    let descriptor = reply
        .descriptor
        .context("the session filesystem answer handed over nothing")?;
    Ok((answer, descriptor))
}

fn connect(shared: &Shared, id: &str, interactive: bool) -> Result<()> {
    let location = shared
        .lock()
        .unwrap()
        .locations
        .get(id)
        .context("This saved location no longer exists.")?
        .view
        .location
        .clone();
    location.validate().map_err(anyhow::Error::msg)?;
    if location.transport() != wire::Transport::Sshfs {
        return native::connect(shared, id, interactive);
    }

    if PENDING_REAPS.load(std::sync::atomic::Ordering::Relaxed) >= 64 {
        bail!("Some SSH helpers are still ending. Wait for them to finish before opening another connection.");
    }
    let (location, attempt, host) = {
        let mut service = shared.lock().unwrap();
        let attempt = Attempt {
            service: service.incarnation,
            sequence: service.next_attempt,
        };
        service.next_attempt = service
            .next_attempt
            .checked_add(1)
            .context("This connection service has exhausted its attempt identities.")?;
        let host = Arc::clone(&service.host);
        let r = service
            .locations
            .get_mut(id)
            .context("This saved location no longer exists.")?;
        if r.view.state == State::Disconnecting {
            bail!("Wait for this folder to finish disconnecting, then connect again.");
        }
        if !r.token.is_empty() {
            return Ok(());
        }
        r.cancel = false;
        r.disconnect_error = None;
        r.token = uuid::Uuid::new_v4().simple().to_string();
        r.attempt = Some(attempt);
        r.view.state = State::Connecting;
        r.view.detail.clear();
        (r.view.location.clone(), attempt, host)
    };
    let shared = Arc::clone(shared);
    host.spawn(Box::new(move || {
        if let Err(error) = connection(&shared, &location, attempt, interactive) {
            let mut service = shared.lock().unwrap();
            if let Some(r) = current(&mut service, &location.id, attempt) {
                r.view.state = State::Unavailable;
                r.view.detail = format!("{error:#}");
                r.view.question = None;
                r.answer_deadline = None;
                r.answer = None;
                r.token.clear();
            }
            service.changed.notify_all();
        }
    }));
    Ok(())
}

fn current<'a>(service: &'a mut Service, id: &str, attempt: Attempt) -> Option<&'a mut Running> {
    service
        .locations
        .get_mut(id)
        .filter(|running| running.attempt == Some(attempt))
}

fn unmount(host: &dyn Host, name: &str, identity: u64) -> Result<()> {
    match broker(
        host,
        mounts::Operation::Unmount {
            name: name.to_owned(),
            identity,
        },
        None,
    ) {
        Ok(_) => Ok(()),
        Err(error) => {
            // The broker may have completed an ordinary unmount even if its
            // reply was lost during service/generation replacement. Reconcile
            // ownership before retaining a mount that has already ended.
            if broker(host, mounts::Operation::List, None)
                .is_ok_and(|answer| !answer.mounts.iter().any(|mount| mount.name == name))
            {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

fn connection(
    shared: &Shared,
    location: &Location,
    attempt: Attempt,
    interactive: bool,
) -> Result<()> {
    // Allocate the cancellation event before acquiring a FUSE mount.
    let draining =
        Arc::new(seeddesk_wait::Flag::new().context("Could not prepare the SSHFS error reader")?);
    let (old, host) = {
        let mut service = shared.lock().unwrap();
        let host = Arc::clone(&service.host);
        let Some(r) = current(&mut service, &location.id, attempt) else {
            return Ok(());
        };
        (r.view.mount_identity, host)
    };
    if let Some(identity) = old {
        unmount(host.as_ref(), &location.id, identity)?;
        let mut service = shared.lock().unwrap();
        let Some(r) = current(&mut service, &location.id, attempt) else {
            return Ok(());
        };
        if r.view.mount_identity == Some(identity) {
            r.view.mount_identity = None;
        }
    }
    let (mounted, fuse) = match broker_descriptor(
        host.as_ref(),
        mounts::Operation::Mount {
            name: location.id.clone(),
            subtype: "sshfs".into(),
            read_only: location.read_only,
        },
    ) {
        Ok(answer) => answer,
        Err(error) => {
            // Do not lose a successfully created mount when only its reply
            // failed. Dropping this FUSE descriptor aborts the unstarted
            // helper; retain the exact owned identity for explicit recovery.
            if let Ok(answer) = broker(host.as_ref(), mounts::Operation::List, None) {
                if let Some(mount) = answer.mounts.iter().find(|mount| mount.name == location.id) {
                    if let Some(r) = current(&mut shared.lock().unwrap(), &location.id, attempt) {
                        r.view.mount_identity = Some(mount.identity);
                        r.view.local_path = mount.path.clone();
                    }
                }
            }
            return Err(error).context(
                "SSHFS could not connect its folder. Install SSHFS (with fuse3) and reconnect.",
            );
        }
    };
    let mounted = mounted
        .mounts
        .into_iter()
        .find(|m| m.name == location.id)
        .context("the mount was not recorded")?;
    let active = {
        let mut service = shared.lock().unwrap();
        current(&mut service, &location.id, attempt).map(|r| {
            r.view.mount_identity = Some(mounted.identity);
            r.view.local_path = mounted.path.clone();
            (r.token.clone(), r.cancel)
        })
    };
    let Some((token, cancelled)) = active else {
        unmount(host.as_ref(), &location.id, mounted.identity)?;
        return Ok(());
    };
    if cancelled {
        unmount(host.as_ref(), &location.id, mounted.identity)?;
        let mut service = shared.lock().unwrap();
        if let Some(r) = current(&mut service, &location.id, attempt) {
            r.view.mount_identity = None;
            r.view.state = State::Disconnected;
            r.token.clear();
        }
        service.changed.notify_all();
        return Ok(());
    }
    let (mut command, helper) = host.helper_command()?;
    command
        .env(
            "SEEDDESK_SSH_FUSE_FD",
            ChildValue::number(Slot::FUSE_DEVICE),
        )
        .env("SEEDDESK_SSH_PARENT_PID", std::process::id().to_string())
        .inherit(fuse.as_fd(), Slot::FUSE_DEVICE);
    command.args(["-f", "-o", "reconnect,sshfs_sync,direct_io,dir_cache=no,attr_timeout=0,idmap=user,ServerAliveInterval=10,ServerAliveCountMax=2,ConnectTimeout=10"])
        .arg(location.remote_address()).arg(crate::sshfs_helper::fuse_mount_point())
        .env("SSH_ASKPASS", helper).env("SSH_ASKPASS_REQUIRE", if interactive { "force" } else { "never" })
        .env("SEEDDESK_SSH_ASKPASS_MODE", "1").env("SEEDDESK_SSH_LOCATION", &location.id).env("SEEDDESK_SSH_TOKEN", &token)
        .env("DISPLAY", "seeddesk");
    if !interactive {
        command.args(["-o", "BatchMode=yes"]);
    }
    command.env_remove("SSH_AUTH_SOCK");
    // The broker opens the login's agent socket where this session cannot
    // name it and hands over its handle. This process keeps the handle while
    // SSHFS runs, and SSH reaches the socket through it.
    let mut agent = None;
    let agent_recovery = match host.login_agent() {
        Ok(Some(source)) => match broker_descriptor(host.as_ref(), mounts::Operation::ShareUserSocket { source }) {
            Ok((_, socket)) => {
                command.env(
                    "SSH_AUTH_SOCK",
                    format!("/proc/{}/fd/{}", std::process::id(), socket.as_raw_fd()),
                );
                agent = Some(socket);
                ""
            }
            _ => " The login SSH agent was advertised, but its socket could not be made available to SSHFS. Restart or unlock your login agent and reconnect, or configure IdentityAgent in your SSH configuration.",
        },
        Ok(None) => " No login SSH agent was advertised. Connect to answer password/key questions, or configure IdentityAgent in your SSH configuration.",
        Err(_) => " SeedDesk could not discover the login SSH agent through the user session service. Connect to answer password/key questions, or configure IdentityAgent in your SSH configuration.",
    };
    // Kept for the whole connection: SSHFS reconnects run SSH again.
    let _agent = agent;
    let started = command.prepare().and_then(|mut prepared| {
        prepared
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .process_group(0);
        prepared.spawn()
    });
    drop(command);
    let mut child = match started {
        Ok(child) => child,
        Err(error) => {
            if broker(
                host.as_ref(),
                mounts::Operation::Unmount {
                    name: location.id.clone(),
                    identity: mounted.identity,
                },
                None,
            )
            .is_ok()
            {
                if let Some(r) = current(&mut shared.lock().unwrap(), &location.id, attempt) {
                    r.view.mount_identity = None;
                }
            }
            return Err(error).context(
                "Could not start /usr/bin/sshfs. Install the SSHFS runtime and reconnect.",
            );
        }
    };
    drop(fuse);
    let stderr = child.stderr.take().unwrap();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let collected = Arc::clone(&errors);
    let drain = Arc::clone(&draining);
    let flags = unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        let error = std::io::Error::last_os_error();
        stop_connection(&mut child);
        if broker(
            host.as_ref(),
            mounts::Operation::Unmount {
                name: location.id.clone(),
                identity: mounted.identity,
            },
            None,
        )
        .is_ok()
        {
            if let Some(r) = current(&mut shared.lock().unwrap(), &location.id, attempt) {
                r.view.mount_identity = None;
            }
        }
        return Err(error).context("Could not prepare the SSHFS error reader");
    }
    let reader = thread::spawn(move || {
        drain_connection_errors(stderr, &drain, &collected, &seeddesk_wait::Forever);
    });
    let mut last_probe = host.behaviour() - Duration::from_secs(5);
    let started = FIRST_CONNECTION.now();
    let mut ever_connected = false;
    let mut timed_out = false;
    let mut pending_probe = None;
    loop {
        let (cancel, asking, disconnecting) = {
            let mut service = shared.lock().unwrap();
            let Some(r) = current(&mut service, &location.id, attempt) else {
                break;
            };
            (
                r.cancel,
                r.view.question.is_some(),
                r.view.state == State::Disconnecting,
            )
        };
        if cancel {
            break;
        }
        let status = match child.try_wait() {
            Ok(status) => status,
            Err(_) => break,
        };
        if let Some(status) = status {
            stop_connection(&mut child);
            if let Some(mut probe) = pending_probe.take() {
                stop_group(&mut probe);
            }
            finish_stderr_reader(&draining, reader);
            let message = String::from_utf8_lossy(&errors.lock().unwrap()).into_owned();
            let mut service = shared.lock().unwrap();
            service.changed.notify_all();
            let Some(r) = current(&mut service, &location.id, attempt) else {
                return Ok(());
            };
            r.token.clear();
            r.view.question = None;
            r.answer_deadline = None;
            r.answer = None;
            if r.view.mount_identity.is_none() {
                r.view.state = State::Disconnected;
                r.view.detail = "Disconnected. Remote files were left in place.".into();
                return Ok(());
            }
            if r.view.state == State::Disconnecting {
                return Ok(());
            }
            r.view.state = if !interactive
                && (message.contains("Permission denied")
                    || message.contains("Host key verification failed"))
            {
                State::NeedsAuthentication
            } else {
                State::Unavailable
            };
            r.view.detail = format!("SSHFS ended ({status}). {} Open files may need reopening. Interrupted writes are not retried.{agent_recovery}", message.trim());
            return Ok(());
        }
        if !asking
            && !disconnecting
            && host.behaviour().duration_since(last_probe) >= Duration::from_secs(5)
        {
            let ready = host.probe(attempt, &mounted.path, &mut pending_probe);
            last_probe = host.behaviour();
            let mut service = shared.lock().unwrap();
            let Some(r) = current(&mut service, &location.id, attempt) else {
                break;
            };
            if r.view.mount_identity != Some(mounted.identity)
                || r.view.state == State::Disconnecting
                || r.cancel
                || r.view.question.is_some()
            {
                continue;
            }
            if ready {
                ever_connected = true;
                r.view.state = State::Connected;
                r.view.detail = r.disconnect_error.clone().unwrap_or_else(|| {
                    if location.read_only {
                        "Read-only connection.".into()
                    } else {
                        "Connected. Reconnection can invalidate open files; interrupted writes are not retried.".into()
                    }
                });
            } else if ever_connected {
                r.view.state = State::Unavailable;
                let unavailable = "The server is not responding. SSHFS is trying to reconnect. Reopen affected files; check interrupted writes before retrying them.";
                r.view.detail = r.disconnect_error.as_ref().map_or_else(
                    || unavailable.into(),
                    |error| format!("{error} {unavailable}"),
                );
            }
            service.changed.notify_all();
        }
        if !ever_connected && !asking && FIRST_CONNECTION.since(started) > Duration::from_secs(150)
        {
            if broker(
                host.as_ref(),
                mounts::Operation::Unmount {
                    name: location.id.clone(),
                    identity: mounted.identity,
                },
                None,
            )
            .is_ok()
            {
                if let Some(r) = current(&mut shared.lock().unwrap(), &location.id, attempt) {
                    r.view.mount_identity = None;
                }
                timed_out = true;
                break;
            }
            // A busy mount may already carry another application's I/O. Keep
            // its helper alive and let the person release it explicitly.
            ever_connected = true;
        }
        host.wait(attempt);
    }
    stop_connection(&mut child);
    if let Some(mut probe) = pending_probe {
        stop_group(&mut probe);
    }
    finish_cancelled_connection(shared, &location.id, attempt, timed_out, &draining, reader);
    Ok(())
}

fn drain_connection_errors(
    mut stderr: impl Read + AsFd,
    drain: &seeddesk_wait::Flag,
    collected: &Mutex<Vec<u8>>,
    bound: &impl seeddesk_wait::Bound,
) {
    let mut chunk = [0; 1024];
    loop {
        let stopping = drain.is_raised();
        let remain = 8192usize.saturating_sub(collected.lock().unwrap().len());
        if stopping && remain == 0 {
            break;
        }
        // Once cancelled, retain only the diagnostic bytes that still fit;
        // a live writer can never keep cleanup draining discarded output.
        let limit = if stopping {
            remain.min(chunk.len())
        } else {
            chunk.len()
        };
        let n = match stderr.read(&mut chunk[..limit]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && !stopping => {
                if seeddesk_wait::first_ready(
                    &[
                        (drain.as_fd(), seeddesk_wait::Interest::Readable),
                        (stderr.as_fd(), seeddesk_wait::Interest::Readable),
                    ],
                    bound,
                )
                .is_err()
                {
                    break;
                }
                continue;
            }
            Err(_) => break,
        };
        let mut out = collected.lock().unwrap();
        let remain = 8192usize.saturating_sub(out.len());
        out.extend_from_slice(&chunk[..n.min(remain)]);
    }
}

fn finish_stderr_reader(draining: &seeddesk_wait::Flag, reader: thread::JoinHandle<()>) {
    draining.raise();
    let _ = reader.join();
}

fn finish_cancelled_connection(
    shared: &Shared,
    location_id: &str,
    attempt: Attempt,
    timed_out: bool,
    draining: &seeddesk_wait::Flag,
    reader: thread::JoinHandle<()>,
) {
    finish_stderr_reader(draining, reader);
    let mut service = shared.lock().unwrap();
    service.changed.notify_all();
    if let Some(r) = current(&mut service, location_id, attempt) {
        r.token.clear();
        r.answer = None;
        r.view.question = None;
        r.answer_deadline = None;
        r.disconnect_error = None;
        if r.view.mount_identity.is_none() && timed_out && !r.cancel {
            r.view.state = State::Unavailable;
            r.view.detail = "The remote folder did not become available in time. Check the server and folder, then connect again. No file operations were retried.".into();
        } else if r.view.mount_identity.is_none() {
            r.view.state = State::Disconnected;
            r.view.detail = "Disconnected. Remote files were left in place.".into();
        } else {
            r.view.state = State::Unavailable;
            r.view.detail =
                "Connection cancelled. Disconnect to release the mount, then connect again.".into();
        }
    }
}

/// Ask the dedicated subreaper to retire every connection descendant. Its
/// lifetime remains owned even if a killed child is still in a kernel wait.
fn stop_connection(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let deadline = CONNECTION_STOP.deadline(Duration::from_secs(2));
    if let Ok(None) = seeddesk_wait::child_exit(child, &CONNECTION_STOP.until(deadline)) {
        retain_child(child);
    }
}

fn retain_child(child: &Child) {
    PENDING_REAPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if reaper().send(child.id() as i32).is_err() {
        PENDING_REAPS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn stop_group(child: &mut Child) {
    // Keep the unreaped leader's PID reserved while signaling its group.
    // A previously reaped PID might already belong to an unrelated process;
    // connection descendants belong to their dedicated supervisor.
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let deadline = GROUP_STOP.deadline(Duration::from_secs(2));
    if let Ok(None) = seeddesk_wait::child_exit(child, &GROUP_STOP.until(deadline)) {
        // A killed process can still be in a kernel wait. The bounded
        // session reaper retains its exact PID until waitpid succeeds.
        retain_child(child);
    }
}

fn reaper() -> &'static seeddesk_wait::Sender<i32> {
    use std::os::fd::AsFd;
    static REAPER: std::sync::OnceLock<seeddesk_wait::Sender<i32>> = std::sync::OnceLock::new();
    REAPER.get_or_init(|| {
        let (sender, receiver) =
            seeddesk_wait::sync_channel::<i32>(256).expect("create network location reaper");
        thread::spawn(move || {
            let mut waiting: Vec<(i32, Option<seeddesk_wait::Process>)> = Vec::new();
            let try_reap = |pid: i32| -> bool {
                let mut status = 0;
                let pending = unsafe { libc::waitpid(pid, &raw mut status, libc::WNOHANG) == 0 };
                if !pending {
                    PENDING_REAPS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                }
                pending
            };
            let mut disconnected = false;
            loop {
                while !disconnected {
                    match receiver.try_recv() {
                        Ok(pid) => {
                            if try_reap(pid) {
                                let pinned = u32::try_from(pid).ok().and_then(|pid| {
                                    seeddesk_wait::Process::pin(pid).ok().flatten()
                                });
                                if try_reap(pid) {
                                    waiting.push((pid, pinned));
                                }
                            }
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                waiting.retain(|(pid, _)| try_reap(*pid));
                if disconnected && waiting.is_empty() {
                    break;
                }
                let mut watched = Vec::with_capacity(waiting.len() + 1);
                if !disconnected {
                    watched.push((receiver.as_fd(), seeddesk_wait::Interest::Readable));
                }
                let mut all_pinned = true;
                for (_, process) in &waiting {
                    if let Some(process) = process {
                        watched.push((process.as_fd(), seeddesk_wait::Interest::Readable));
                    } else {
                        all_pinned = false;
                    }
                }
                if all_pinned {
                    if seeddesk_wait::first_ready(&watched, &seeddesk_wait::Forever).is_err() {
                        break;
                    }
                } else {
                    let bound = seeddesk_wait::Once::after(Duration::from_millis(100));
                    if seeddesk_wait::first_ready(&watched, &bound).is_err() {
                        break;
                    }
                }
            }
        });
        sender
    })
}

fn probe(path: &Path, pending: &mut Option<Child>) -> bool {
    if let Some(child) = pending {
        if !matches!(child.try_wait(), Ok(Some(_))) {
            return false;
        }
        *pending = None;
    }
    let Ok(helper) = fs::read_link("/proc/self/exe") else {
        return false;
    };
    let Ok(mut child) = Command::new(helper)
        .arg(crate::sshfs_helper::PROBE_ARGUMENT)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
    else {
        return false;
    };
    let deadline = MOUNT_PROBE.deadline(Duration::from_secs(2));
    match seeddesk_wait::child_exit(&mut child, &MOUNT_PROBE.until(deadline)) {
        Ok(Some(status)) => status.success(),
        _ => {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            *pending = Some(child);
            false
        }
    }
}

fn disconnect(shared: &Shared, id: &str) -> Result<()> {
    if shared
        .lock()
        .unwrap()
        .locations
        .get(id)
        .is_some_and(|r| r.view.location.transport() != wire::Transport::Sshfs)
    {
        return native::disconnect(shared, id);
    }

    let (identity, attempt, host) = {
        let mut service = shared.lock().unwrap();
        let host = Arc::clone(&service.host);
        service.changed.notify_all();
        let r = service
            .locations
            .get_mut(id)
            .context("This location no longer exists.")?;
        if r.view.state == State::Disconnecting {
            return Ok(());
        }
        if let Some(answer) = r.answer.take() {
            let _ = answer.try_send(None);
        }
        r.view.question = None;
        r.answer_deadline = None;
        r.disconnect_error = None;
        if r.view.mount_identity.is_none() {
            r.cancel = true;
            r.view.state = State::Disconnected;
            return Ok(());
        }
        r.view.state = State::Disconnecting;
        (r.view.mount_identity.unwrap(), r.attempt, host)
    };
    let shared = Arc::clone(shared);
    let id = id.to_owned();
    let worker_host = Arc::clone(&host);
    host.spawn(Box::new(move || {
        let deadline = DISCONNECT.deadline(Duration::from_secs(4));
        let service = shared.lock().unwrap();
        let changed = Arc::clone(&service.changed);
        let (service, _) = seeddesk_wait::wait_condvar_until(
            &changed,
            service,
            &|| {
                let remaining = DISCONNECT.remaining(deadline);
                (!DISCONNECT.expired(deadline) && !remaining.is_zero()).then_some(remaining)
            },
            |service| {
                service
                    .locations
                    .get(&id)
                    .filter(|r| r.attempt == attempt)
                    .is_none_or(|r| !r.cancel || r.token.is_empty())
            },
        );
        if service
            .locations
            .get(&id)
            .filter(|r| r.attempt == attempt)
            .is_none()
        {
            return;
        }
        drop(service);
        let result = unmount(worker_host.as_ref(), &id, identity);
        let mut service = shared.lock().unwrap();
        let Some(r) = service
            .locations
            .get_mut(&id)
            .filter(|r| r.attempt == attempt && r.view.mount_identity == Some(identity))
        else {
            return;
        };
        match result {
            Ok(_) => {
                r.cancel = true;
                r.view.mount_identity = None;
                r.view.state = if r.token.is_empty() {
                    State::Disconnected
                } else {
                    State::Disconnecting
                };
                r.view.detail = "Disconnected. Remote files were left in place.".into();
                r.view.question = None;
                r.answer_deadline = None;
                r.answer = None;
            }
            Err(e) => {
                r.view.state = State::Unavailable;
                r.view.detail = format!("{e:#}");
                // A successful health probe confirms connectivity, but does
                // not answer the person's failed disconnect request. Keep
                // that recovery guidance until another explicit attempt.
                r.disconnect_error = Some(r.view.detail.clone());
            }
        }
        service.changed.notify_all();
    }));
    Ok(())
}

fn question(shared: &Shared, id: String, token: String, text: String, confirmation: bool) -> Reply {
    let (sender, receiver) = mpsc::sync_channel(1);
    let (serial, asked, attempt, host) = {
        let mut service = shared.lock().unwrap();
        let host = Arc::clone(&service.host);
        let asked = host.behaviour();
        let serial = service.next_question;
        service.next_question += 1;
        let Some(r) = service.locations.get_mut(&id).filter(|r| {
            !token.is_empty()
                && r.token == token
                && !r.cancel
                && r.view.state != State::Disconnecting
                && r.answer.is_none()
        }) else {
            return Reply::default();
        };
        if text.len() > 8192 {
            return Reply::default();
        }
        r.view.question = Some(Question {
            serial,
            text,
            confirmation,
        });
        r.answer = Some(sender);
        r.answer_deadline = Some(asked + Duration::from_secs(120));
        r.view.state = State::NeedsAuthentication;
        let attempt = r
            .attempt
            .expect("an authenticated connection has an attempt identity");
        service.changed.notify_all();
        (serial, asked, attempt, host)
    };
    host.question_published(attempt, serial);
    // The condition is held under the model lock, so an answer or a manual
    // clock wake cannot arrive between inspecting it and beginning the wait.
    let mut service = shared.lock().unwrap();
    let host = Arc::clone(&service.host);
    let changed = Arc::clone(&service.changed);
    let answer = loop {
        match receiver.try_recv() {
            Ok(answer) => break answer,
            Err(mpsc::TryRecvError::Disconnected) => break None,
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let left = Duration::from_secs(120).saturating_sub(host.behaviour().duration_since(asked));
        if left.is_zero() {
            break None;
        }
        host.question_waiting(attempt, serial);
        service = seeddesk_wait::wait_condvar_until(
            &changed,
            service,
            &seeddesk_wait::Once::after(left),
            |_| false,
        )
        .0;
    };
    if let Some(r) = service
        .locations
        .get_mut(&id)
        .filter(|r| r.view.question.as_ref().is_some_and(|q| q.serial == serial))
    {
        r.view.question = None;
        r.answer_deadline = None;
        r.answer = None;
    }
    Reply {
        answer,
        ..Reply::default()
    }
}

fn confirmation_prompt(text: &str, hint: Option<&str>) -> bool {
    // OpenSSH 9.6 host-key confirm() uses RP_ECHO without RP_ASK_PERMISSION, omitting the "confirm"
    // hint.
    hint == Some("confirm")
        || text.trim_end().ends_with("(yes/no/[fingerprint])?")
        || text.trim_end().ends_with("(yes/no)?")
}

pub fn askpass() -> Result<()> {
    let mut stream = wire::connect()?;
    stream.set_read_timeout(Some(Duration::from_secs(125)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let text = std::env::args().nth(1).unwrap_or_default();
    let confirmation =
        confirmation_prompt(&text, std::env::var("SSH_ASKPASS_PROMPT").ok().as_deref());
    let request = Request::Askpass {
        id: std::env::var("SEEDDESK_SSH_LOCATION")?,
        token: std::env::var("SEEDDESK_SSH_TOKEN")?,
        text,
        confirmation,
    };
    wire::write_packet(&mut stream, &request).map_err(anyhow::Error::msg)?;
    let reply: Reply = wire::read_packet(&mut stream).map_err(anyhow::Error::msg)?;
    let answer = reply.answer.context("authentication was cancelled")?;
    std::io::stdout().write_all(answer.as_bytes())?;
    std::io::stdout().write_all(b"\n")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::confirmation_prompt;

    #[test]
    fn save_only_persistence_failure_returns_the_old_settings_and_never_connects() {
        use super::*;
        let home = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(home.path().join(".config"), b"not a directory").unwrap();
        let original = Location {
            id: "a".repeat(32),
            name: "Original".into(),
            server: "original.test".into(),
            folder: "/original".into(),
            read_only: false,
            on_session_start: false,
        };
        let service = Service {
            host: Arc::new(System),
            incarnation: uuid::Uuid::nil(),
            next_attempt: 0,
            changed: Arc::new(Condvar::new()),
            locations: BTreeMap::from([(
                original.id.clone(),
                entry(original.clone(), unsafe { libc::getuid() }),
            )]),
            next_question: 0,
            native_worker: false,
            native_refresh: false,
            native_owner: None,
            native_revision: 0,
            native_retired: Vec::new(),
            native_custody: None,
            home: home.path().to_path_buf(),
        };
        let shared = Arc::new(Mutex::new(service));
        let mut changed = original.clone();
        changed.name = "Typed replacement".into();
        changed.read_only = true;
        let reply = handle(
            &shared,
            Request::Save {
                location: changed,
                connect: false,
            },
        );
        assert!(reply.error.is_some());
        assert_eq!(reply.connections.len(), 1);
        assert_eq!(reply.connections[0].location, original);
        assert_eq!(reply.connections[0].state, State::Disconnected);
        let mut added = original.clone();
        added.id = "b".repeat(32);
        let reply = handle(
            &shared,
            Request::Save {
                location: added,
                connect: false,
            },
        );
        assert!(reply.error.is_some());
        assert_eq!(reply.connections.len(), 1);
        assert_eq!(reply.connections[0].location, original);
        assert_eq!(
            shared.lock().unwrap().next_attempt,
            0,
            "failed persistence starts no connection attempt"
        );
        assert_eq!(
            fs::read(home.path().join(".config")).unwrap(),
            b"not a directory"
        );
    }

    #[test]
    fn login_agent_reads_the_environment_property_over_a_disposable_bus() {
        use seeddesk_core::dbus::{Connection, Message, Value};
        use std::{
            path::PathBuf,
            process::{Command, Stdio},
            thread,
            time::Duration,
        };
        struct Daemon(std::process::Child);
        impl Drop for Daemon {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("bus");
        let _daemon = Daemon(
            Command::new("/usr/bin/dbus-daemon")
                .args(["--session", "--nofork", "--nopidfile"])
                .arg(format!("--address=unix:path={}", socket.display()))
                .env("XDG_RUNTIME_DIR", directory.path())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        assert!(Connection::wait_until_listening(&socket));
        let uid = unsafe { libc::getuid() };
        let mut service = Connection::open(&socket, uid).unwrap();
        let serial = service
            .send(
                Message::call(
                    "org.freedesktop.DBus",
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "RequestName",
                )
                .with_body(vec![
                    Value::Str("org.freedesktop.systemd1".into()),
                    Value::Uint32(0),
                ]),
            )
            .unwrap();
        assert_eq!(
            service
                .await_reply(serial)
                .unwrap()
                .body
                .first()
                .and_then(Value::as_i64),
            Some(1)
        );
        let server = thread::spawn(move || {
            for environment in [
                vec!["UNRELATED=fixture"],
                vec!["SSH_AUTH_SOCK=relative"],
                vec!["SSH_AUTH_SOCK=/tmp/fixture-agent"],
            ] {
                let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10));
                let call = loop {
                    let messages = service.receive().unwrap();
                    if let Some(call) = messages
                        .into_iter()
                        .find(|m| m.destination.as_deref() == Some("org.freedesktop.systemd1"))
                    {
                        break call;
                    }
                    assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
                    service.wait(Some(Duration::from_millis(10)));
                };
                assert!(call.is("org.freedesktop.DBus.Properties", "Get"));
                assert_eq!(call.path.as_deref(), Some("/org/freedesktop/systemd1"));
                assert_eq!(
                    call.body.iter().map(Value::as_str).collect::<Vec<_>>(),
                    vec![
                        Some("org.freedesktop.systemd1.Manager"),
                        Some("Environment")
                    ]
                );
                service
                    .send(Message::reply_to(
                        &call,
                        vec![Value::Variant(Box::new(Value::Array {
                            element: "s".into(),
                            items: environment
                                .into_iter()
                                .map(|s| Value::Str(s.into()))
                                .collect(),
                        }))],
                    ))
                    .unwrap();
                service.flush().unwrap();
            }
        });
        let mut client = Connection::open(&socket, uid).unwrap();
        assert_eq!(super::login_agent_from_bus(&mut client).unwrap(), None);
        assert_eq!(super::login_agent_from_bus(&mut client).unwrap(), None);
        assert_eq!(
            super::login_agent_from_bus(&mut client).unwrap(),
            Some(PathBuf::from("/tmp/fixture-agent"))
        );
        server.join().unwrap();
    }

    #[test]
    fn openssh_host_confirmation_without_a_hint_uses_explicit_acceptance() {
        assert!(confirmation_prompt(
            "Fingerprint SHA256:fixture\nConnect (yes/no/[fingerprint])? ",
            None
        ));
        assert!(confirmation_prompt("Connect (yes/no)? ", None));
        assert!(confirmation_prompt(
            "Allow this operation?",
            Some("confirm")
        ));
        assert!(!confirmation_prompt(
            "Enter passphrase for fixture key: ",
            None
        ));
        assert!(!confirmation_prompt("fixture account's password: ", None));
        assert!(!confirmation_prompt(
            "A different authentication question",
            None
        ));
    }
}

#[cfg(test)]
#[path = "network_locations_harness.rs"]
mod harness;

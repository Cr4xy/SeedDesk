//! Native bookmark policy. The common service alone owns buses, native mounts,
//! enumeration, pull operations, native changes and the aggregate kernel bridge.
use super::*;
use seeddesk_core::gvfs_protocol as gv;
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    attempt: gv::Handle,
    interactive: bool,
    transport: gv::Transport,
    uri: String,
    title: String,
}
impl Intent {
    fn request(&self) -> gv::Request {
        gv::Request::MountUri {
            service: self.attempt.service.clone(),
            attempt: self.attempt.clone(),
            interactive: self.interactive,
            transport: self.transport,
            uri: self.uri.clone(),
            title: self.title.clone(),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Custody {
    location: Location,
    intent: Intent,
    mount: Option<gv::MountHandle>,
    release: bool,
    revision: u64,
}
// Do not derive Debug: Action may contain transient credentials.
enum Action {
    Prepare {
        interactive: bool,
    },
    Mount,
    Answer {
        mount: gv::MountHandle,
        serial: u64,
        answer: gv::AuthAnswer,
    },
    Release,
}
pub struct Lease {
    intent: Option<Intent>,
    pending: Option<Action>,
    busy: bool,
    release: bool,
    /// A request may have reached the owner without returning its handle.
    uncertain: bool,
    revision: u64,
}
pub fn held(r: &Running) -> bool {
    r.native.is_some()
}
pub fn unreachable() -> gv::Failure {
    gv::Failure::new(
        gv::FailureKind::Disconnected,
        "The shared connection service could not be reached. Check its status and try again.",
    )
}
fn failure(kind: gv::FailureKind) -> gv::Failure {
    use gv::FailureKind::*;
    gv::Failure::new(kind, match kind {
        TlsCertificate => "The server certificate was refused. Fix its certificate before reconnecting.",
        MissingPackage => "The connection software is missing. Install the SMB, WebDAV or NFS runtime and reconnect.",
        Permission => "Authentication or access was refused. Connect again to enter your credentials.",
        Busy => "The connection is still busy. Close files or wait for it to finish, then try disconnecting again.",
        Stale => "The connection service changed. Disconnect this location, then reconnect.",
        Cancelled => "The connection was cancelled. Remote files were left in place.",
        Unsupported => "This address or operation is not supported.",
        Limit => "The connection service has reached its limit. Disconnect another source and try again.",
        LockedOrNotOffering => "The source is not offering access. Check the server and reconnect.",
        PublishedUnconfirmed => "The connection could not confirm its folder. Disconnect it before reconnecting.",
        Disconnected => "The connection is unavailable. Check the server and reconnect.",
        Io => "The connection could not finish. Check the server and try again.",
    })
}
fn public_failure(f: &gv::Failure) -> gv::Failure {
    let mut public = failure(f.kind);
    public.native = f.native.clone();
    public
}
fn public_mount(mut mount: gv::Mount, interactive: bool) -> gv::Mount {
    if let gv::Readiness::Failed { failure } = &mut mount.readiness {
        *failure = public_failure(failure);
    }
    if !interactive {
        mount.challenge = None;
    }
    if let Some(c) = &mut mount.challenge {
        c.message = "Enter credentials for this network location.".into();
        c.default_username.clear();
        c.default_domain.clear();
    }
    mount
}
fn set_failure(r: &mut Running, f: gv::Failure) {
    let f = public_failure(&f);
    r.view.detail = f.message.clone();
    r.view.state = State::Unavailable;
    if let Some(v) = &mut r.view.native {
        // A transient cleanup/transport error must not erase the terminal
        // native evidence (in particular a certificate refusal).
        if v.failure.as_ref().is_none_or(|old| {
            matches!(
                old.kind,
                gv::FailureKind::Busy
                    | gv::FailureKind::Io
                    | gv::FailureKind::Disconnected
                    | gv::FailureKind::Stale
            )
        }) {
            v.failure = Some(f);
        }
    }
}
fn current<'a>(
    service: &'a mut Service,
    id: &str,
    attempt: &gv::Handle,
) -> Option<&'a mut Running> {
    service.locations.get_mut(id).filter(|r| {
        r.view
            .native
            .as_ref()
            .is_some_and(|v| &v.attempt == attempt)
    })
}

// Write intent BEFORE dispatch. This file is beneath the account's session
// runtime directory, never the persistent bookmark file. An immutable request
// can recover a lost reply without selecting a mount by title or pathname.
fn persist_custody(service: &mut Service) -> Result<()> {
    let records = service
        .locations
        .values()
        .filter_map(|r| {
            let lease = r.native.as_ref()?;
            Some(Custody {
                location: r.view.location.clone(),
                intent: lease.intent.clone()?,
                mount: r
                    .view
                    .native
                    .as_ref()?
                    .mount
                    .as_ref()
                    .map(|m| m.handle.clone()),
                release: lease.release,
                revision: lease.revision,
            })
        })
        .collect::<Vec<_>>();
    let bytes = serde_json::to_vec(&records)?;
    if service.native_custody.as_ref() == Some(&bytes) {
        return Ok(());
    }
    let Some(path) = service.host.native_custody_path() else {
        if records.is_empty() {
            return Ok(());
        }
        bail!("Session connection recovery storage is unavailable. Reconnect after restarting SeedDesk.");
    };
    crate::write_private_file(&path, &bytes)?;
    service.native_custody = Some(bytes);
    Ok(())
}
pub fn restore(service: &mut Service) -> Result<()> {
    let Some(path) = service.host.native_custody_path() else {
        return Ok(());
    };
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => bail!(
            "Session connection recovery could not be read. Restart SeedDesk before reconnecting."
        ),
    };
    let records: Vec<Custody> = serde_json::from_reader(file.take(wire::MAX_PACKET as u64))
        .context("Session connection recovery could not be read")?;
    if records.len() > wire::MAX_LOCATIONS {
        bail!("Too many session recovery records");
    }
    for record in records {
        record.location.validate().map_err(anyhow::Error::msg)?;
        record
            .intent
            .request()
            .validate()
            .map_err(anyhow::Error::msg)?;
        let uri = record
            .location
            .native_uri()
            .map_err(anyhow::Error::msg)?
            .context("A session recovery address is not native")?;
        let (transport, uri) = backend_uri(&record.location, uri);
        if record.intent.transport != transport
            || record.intent.uri != uri
            || record.intent.title != record.location.name
        {
            bail!("Session connection recovery does not match its saved address");
        }
        if record
            .mount
            .as_ref()
            .is_some_and(|h| h.validate().is_err() || h.service != record.intent.attempt.service)
        {
            bail!("Session connection recovery has an invalid mount identity");
        }
        // Preserve custody even if a bookmark was removed/edited outside this
        // service. It remains visible and must be explicitly disconnected.
        let r = service
            .locations
            .entry(record.location.id.clone())
            .or_insert_with(|| entry(record.location.clone(), unsafe { libc::getuid() }));
        if r.native.is_some() {
            bail!("Duplicate session connection recovery");
        }
        r.view.location = record.location;
        r.view.native = Some(wire::NativeConnection {
            attempt: record.intent.attempt.clone(),
            mount: record.mount.map(|handle| gv::Mount {
                handle,
                device: None,
                title: record.intent.title.clone(),
                transport,
                readiness: gv::Readiness::Starting,
                actual_root: None,
                challenge: None,
                capabilities: gv::Capabilities::default(),
            }),
            bridge: None,
            failure: None,
        });
        r.view.local_path = PathBuf::new();
        r.view.state = State::Unavailable;
        r.view.detail = "The connection helper restarted. Disconnect to reconcile this session connection, then reconnect.".into();
        let replay_silently =
            !record.intent.interactive && r.view.native.as_ref().unwrap().mount.is_none();
        r.native = Some(Lease {
            intent: Some(record.intent),
            pending: replay_silently.then_some(Action::Mount),
            busy: false,
            release: record.release,
            revision: record.revision,
            uncertain: r.view.native.as_ref().unwrap().mount.is_none(),
        });
    }
    Ok(())
}
fn backend_uri(location: &Location, uri: String) -> (gv::Transport, String) {
    match location.transport() {
        wire::Transport::Smb => (gv::Transport::Smb, uri),
        wire::Transport::WebDav => (
            gv::Transport::Davs,
            format!("davs://{}", uri.strip_prefix("https://").unwrap()),
        ),
        wire::Transport::Nfs => (gv::Transport::Nfs, uri),
        wire::Transport::Sshfs => unreachable!("validated native location"),
    }
}
pub fn connect(shared: &Shared, id: &str, interactive: bool) -> Result<()> {
    {
        let mut service = shared.lock().unwrap();
        let incarnation = service.incarnation.simple().to_string();
        let r = service
            .locations
            .get_mut(id)
            .context("This saved location no longer exists.")?;
        r.view
            .location
            .native_uri()
            .map_err(anyhow::Error::msg)?
            .context("This is not a native location")?;
        if let Some(lease) = &mut r.native {
            let has_challenge = r
                .view
                .native
                .as_ref()
                .and_then(|v| v.mount.as_ref())
                .is_some_and(|m| m.challenge.is_some());
            if interactive
                && !lease.busy
                && lease.pending.is_none()
                && (r.view.state == State::Unavailable
                    || (r.view.state == State::NeedsAuthentication && !has_challenge))
            {
                // Reconnect releases the exact previous lease first. Recovery
                // may need to retrieve its handle with the immutable request.
                r.native_reconnect = true;
                lease.release = true;
                lease.pending = Some(if lease.uncertain {
                    Action::Mount
                } else {
                    Action::Release
                });
                r.view.state = State::Disconnecting;
            } else {
                return Ok(());
            }
        } else {
            r.view.native = Some(wire::NativeConnection {
                attempt: gv::Handle {
                    service: incarnation,
                    id: uuid::Uuid::new_v4().simple().to_string(),
                    epoch: 1,
                },
                mount: None,
                bridge: None,
                failure: None,
            });
            r.view.local_path = PathBuf::new();
            r.view.mount_identity = None;
            r.view.question = None;
            r.view.state = State::Connecting;
            r.view.detail.clear();
            r.native = Some(Lease {
                intent: None,
                pending: Some(Action::Prepare { interactive }),
                busy: false,
                release: false,
                uncertain: false,
                revision: 0,
            });
        }
    }
    kick(shared, false);
    Ok(())
}
pub fn disconnect(shared: &Shared, id: &str) -> Result<()> {
    {
        let mut service = shared.lock().unwrap();
        let r = service
            .locations
            .get_mut(id)
            .context("This saved location no longer exists.")?;
        r.native_reconnect = false;
        let Some(lease) = &mut r.native else {
            r.view.state = State::Disconnected;
            return Ok(());
        };
        if lease.intent.is_none() && !lease.busy {
            r.native = None;
            r.view.state = State::Disconnected;
            r.view.native.as_mut().unwrap().failure = Some(failure(gv::FailureKind::Cancelled));
            return Ok(());
        }
        lease.release = true;
        r.view.state = State::Disconnecting;
        if !lease.busy {
            lease.pending = Some(if lease.uncertain {
                Action::Mount
            } else {
                Action::Release
            });
        }
        persist_custody(&mut service)?;
    }
    kick(shared, false);
    Ok(())
}
pub fn answer(
    shared: &Shared,
    id: &str,
    attempt: gv::Handle,
    mount: gv::MountHandle,
    serial: u64,
    answer: gv::AuthAnswer,
) -> Result<()> {
    gv::Request::Answer {
        mount: mount.clone(),
        serial,
        answer: answer.clone(),
    }
    .validate()
    .map_err(anyhow::Error::msg)?;
    {
        let mut service = shared.lock().unwrap();
        let r = current(&mut service, id, &attempt)
            .context("That authentication question has ended. Connect again.")?;
        let lease = r.native.as_mut().context("That connection has ended.")?;
        if lease.busy
            || lease.pending.is_some()
            || lease.release
            || mount.service != attempt.service
            || r.view
                .native
                .as_ref()
                .and_then(|v| v.mount.as_ref())
                .is_none_or(|m| {
                    m.handle != mount || m.challenge.as_ref().is_none_or(|c| c.serial != serial)
                })
        {
            bail!("That authentication question has ended. Connect again.");
        }
        if matches!(answer, gv::AuthAnswer::Cancel) {
            lease.release = true;
            r.view.state = State::Disconnecting;
        } else {
            r.view.state = State::Connecting;
        }
        lease.pending = Some(Action::Answer {
            mount,
            serial,
            answer,
        });
        if let Some(m) = r.view.native.as_mut().and_then(|v| v.mount.as_mut()) {
            m.challenge = None;
        }
        persist_custody(&mut service)?;
    }
    kick(shared, false);
    Ok(())
}

// At most one native worker runs for the entire service. Each location has one
// bounded pending action; List coalesces to one shared Snapshot refresh. Socket
// calls, native work and human input never run under the locations lock.
pub fn kick(shared: &Shared, refresh: bool) {
    let host = {
        let mut s = shared.lock().unwrap();
        if !s
            .locations
            .values()
            .any(|r| r.native.is_some() || r.native_reconnect)
        {
            return;
        }
        s.native_refresh |= refresh;
        if s.native_worker {
            return;
        }
        s.native_worker = true;
        Arc::clone(&s.host)
    };
    let shared = Arc::clone(shared);
    host.spawn(Box::new(move || worker(&shared)));
}
// Remember retired incarnations: a delayed reply from a former owner must
// never retire a connection already established by a newer observed owner.
fn accept_snapshot(service: &mut Service, snapshot: &gv::Snapshot) -> bool {
    if !gv::valid_epoch(&snapshot.service) || service.native_retired.contains(&snapshot.service) {
        return false;
    }
    if service.native_owner.as_ref() == Some(&snapshot.service)
        && snapshot.revision < service.native_revision
    {
        return false;
    }
    if service
        .native_owner
        .as_ref()
        .is_some_and(|owner| owner != &snapshot.service)
    {
        if !matches!(snapshot.readiness, gv::Readiness::Ready)
            || service.native_retired.len() >= 256
        {
            return false;
        }
        service
            .native_retired
            .push(service.native_owner.take().unwrap());
    }
    service.native_owner = Some(snapshot.service.clone());
    service.native_revision = snapshot.revision;
    true
}
fn worker(shared: &Shared) {
    loop {
        let retry = {
            let mut s = shared.lock().unwrap();
            s.locations.iter_mut().find_map(|(id, r)| {
                if r.native.is_none() && std::mem::take(&mut r.native_reconnect) {
                    Some(id.clone())
                } else {
                    None
                }
            })
        };
        if let Some(id) = retry {
            let _ = connect(shared, &id, true);
        }

        let (host, work, refresh) = {
            let mut s = shared.lock().unwrap();
            let work = s.locations.iter_mut().find_map(|(id, r)| {
                let lease = r.native.as_mut()?;
                let action = lease.pending.take()?;
                lease.busy = true;
                Some((
                    id.clone(),
                    r.view.native.as_ref().unwrap().attempt.clone(),
                    action,
                ))
            });
            let refresh = work.is_none() && std::mem::take(&mut s.native_refresh);
            if work.is_none() && !refresh {
                s.native_worker = false;
                return;
            }
            (Arc::clone(&s.host), work, refresh)
        };
        if refresh {
            let outcome = host.native_call(&gv::Request::Snapshot);
            let mut s = shared.lock().unwrap();
            let outcome = match outcome {
                Ok(reply) if accept_snapshot(&mut s, &reply.snapshot) => Ok(reply),
                Ok(_) => Err(failure(gv::FailureKind::Stale)),
                Err(f) => Err(f),
            };
            for r in s.locations.values_mut().filter(|r| r.native.is_some()) {
                match &outcome {
                    Ok(reply) => reconcile(r, &reply.snapshot),
                    Err(f) => set_failure(r, f.clone()),
                }
                if let Some(lease) = &mut r.native {
                    if lease.release && !lease.busy && !lease.uncertain {
                        lease.pending = Some(Action::Release);
                    }
                }
            }
            if persist_custody(&mut s).is_err() {
                custody_failure(&mut s);
            }
            s.changed.notify_all();
        }
        if let Some((id, attempt, action)) = work {
            perform(shared, host.as_ref(), &id, attempt, action);
        }
    }
}
fn custody_failure(service: &mut Service) {
    for r in service.locations.values_mut().filter(|r| held(r)) {
        set_failure(
            r,
            gv::Failure::new(
                gv::FailureKind::Io,
                "Session recovery could not be saved. Disconnect before restarting SeedDesk.",
            ),
        );
        r.view.detail =
            "Session recovery could not be saved. Disconnect before restarting SeedDesk.".into();
    }
}
fn reconcile(r: &mut Running, snapshot: &gv::Snapshot) {
    let Some(lease) = r.native.as_ref() else {
        return;
    };
    let Some(intent) = &lease.intent else {
        return;
    };
    if snapshot.service == intent.attempt.service && snapshot.revision < lease.revision {
        return;
    }
    let observed_revision = lease.revision;
    let releasing = lease.release;
    let interactive = intent.interactive;
    let view = r.view.native.as_mut().unwrap();
    if snapshot.service != intent.attempt.service {
        // A new ready owner has positively replaced the old incarnation; an
        // unready owner cannot certify that the previous resources are gone.
        if matches!(snapshot.readiness, gv::Readiness::Ready) {
            view.mount = None;
            view.bridge = None;
            if view.failure.is_none() {
                view.failure = Some(failure(gv::FailureKind::Stale));
            }
            r.native = None;
        }
        r.view.state = State::Unavailable;
        r.view.local_path = PathBuf::new();
        r.view.detail = failure(gv::FailureKind::Stale).message;
        return;
    }
    let known = view.mount.as_ref().map(|m| m.handle.clone());
    let found = known
        .as_ref()
        .and_then(|h| snapshot.mounts.iter().find(|m| &m.handle == h));
    if let Some(mount) = found {
        if mount.transport != intent.transport {
            set_failure(r, failure(gv::FailureKind::Stale));
            return;
        }
        let mut mount = public_mount(mount.clone(), interactive);
        if !matches!(snapshot.readiness, gv::Readiness::Ready) {
            mount.challenge = None;
        }
        r.native.as_mut().unwrap().revision = snapshot.revision;
        view.mount = Some(mount.clone());
        view.bridge = snapshot.bridge.clone();
        if let gv::Readiness::Failed { failure: f } = &mount.readiness {
            view.failure = Some(public_failure(f));
        }
        if let gv::Readiness::Failed { failure: f } = &snapshot.readiness {
            if view.failure.is_none() {
                view.failure = Some(public_failure(f));
            }
        }
        let mapped = snapshot.bridge.as_ref().and_then(|b| {
            mount.actual_root.as_ref().filter(|p| {
                p.is_absolute()
                    && *p != &b.actual_root
                    && p.starts_with(&b.actual_root)
                    && !p
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
            })
        });
        let ready = matches!(snapshot.readiness, gv::Readiness::Ready)
            && matches!(mount.readiness, gv::Readiness::Ready)
            && mapped.is_some()
            && mount.capabilities.native_list
            && mount.capabilities.native_pull
            && mount.capabilities.read_only_projection;
        r.view.local_path = if ready {
            mapped.cloned().unwrap_or_default()
        } else {
            PathBuf::new()
        };
        if ready && !releasing {
            view.failure = None;
        }
        if !ready
            && matches!(mount.readiness, gv::Readiness::Ready)
            && matches!(snapshot.readiness, gv::Readiness::Ready)
        {
            view.failure = Some(failure(gv::FailureKind::PublishedUnconfirmed));
        }
        r.view.state = if releasing {
            State::Disconnecting
        } else if mount.challenge.is_some() {
            State::NeedsAuthentication
        } else if ready {
            State::Connected
        } else if matches!(
            mount.readiness,
            gv::Readiness::Failed { .. } | gv::Readiness::Ready
        ) || matches!(snapshot.readiness, gv::Readiness::Failed { .. })
        {
            if !interactive
                && view
                    .failure
                    .as_ref()
                    .is_some_and(|f| f.kind == gv::FailureKind::Permission)
            {
                State::NeedsAuthentication
            } else {
                State::Unavailable
            }
        } else {
            State::Connecting
        };
        r.view.detail = if ready && !releasing {
            "Connected. Open it to browse, change and save files.".into()
        } else if let Some(f) = &view.failure {
            f.message.clone()
        } else if releasing {
            "Disconnecting. Remote files will be left in place.".into()
        } else {
            "Waiting for the network location.".into()
        };
    } else if known.is_some()
        && snapshot.revision > observed_revision
        && matches!(snapshot.readiness, gv::Readiness::Ready)
    {
        view.mount = None;
        view.bridge = None;
        if view
            .failure
            .as_ref()
            .is_none_or(|f| f.kind == gv::FailureKind::Busy)
        {
            view.failure = Some(failure(if releasing {
                gv::FailureKind::Cancelled
            } else {
                gv::FailureKind::Disconnected
            }));
        }
        r.native = None;
        r.view.local_path = PathBuf::new();
        r.view.state = if releasing {
            State::Disconnected
        } else {
            State::Unavailable
        };
        r.view.detail = view.failure.as_ref().unwrap().message.clone();
    } else if known.is_none() {
        r.view.state = State::Unavailable;
        r.view.detail = "A connection request may still be owned by the session. Choose Disconnect to reconcile it before reconnecting.".into();
    } else {
        r.view.state = State::Unavailable;
        r.view.detail = "The shared connection service is not ready. Ownership is retained until it can be checked.".into();
    }
}
fn perform(shared: &Shared, host: &dyn Host, id: &str, mut attempt: gv::Handle, action: Action) {
    let request = match action {
        Action::Prepare { interactive } => {
            let outcome = host.native_call(&gv::Request::Snapshot);
            let mut s = shared.lock().unwrap();
            let outcome = match outcome {
                Ok(reply) if accept_snapshot(&mut s, &reply.snapshot) => Ok(reply),
                Ok(_) => Err(failure(gv::FailureKind::Stale)),
                Err(f) => Err(f),
            };
            let Some(r) = current(&mut s, id, &attempt) else {
                return;
            };
            if r.native.as_ref().is_some_and(|l| l.release) {
                r.native = None;
                r.view.state = State::Disconnected;
                r.view.native.as_mut().unwrap().failure = Some(failure(gv::FailureKind::Cancelled));
                return;
            }
            let snapshot = match outcome {
                Ok(reply)
                    if matches!(reply.snapshot.readiness, gv::Readiness::Ready)
                        && gv::valid_epoch(&reply.snapshot.service) =>
                {
                    reply.snapshot
                }
                Ok(reply) => {
                    let f = match reply.snapshot.readiness {
                        gv::Readiness::Failed { failure } => failure,
                        _ => failure(gv::FailureKind::Busy),
                    };
                    set_failure(r, f);
                    r.native = None;
                    return;
                }
                Err(f) => {
                    set_failure(r, f);
                    r.native = None;
                    return;
                }
            };
            attempt.service = snapshot.service;
            let uri = match r.view.location.native_uri() {
                Ok(Some(uri)) => uri,
                _ => {
                    set_failure(r, failure(gv::FailureKind::Unsupported));
                    r.native = None;
                    return;
                }
            };
            let (transport, uri) = backend_uri(&r.view.location, uri);
            let intent = Intent {
                attempt: attempt.clone(),
                interactive,
                transport,
                uri,
                title: r.view.location.name.clone(),
            };
            r.view.native.as_mut().unwrap().attempt = attempt.clone();
            r.native.as_mut().unwrap().intent = Some(intent.clone());
            if persist_custody(&mut s).is_err() {
                let r = current(&mut s, id, &attempt).unwrap();
                set_failure(r, failure(gv::FailureKind::Io));
                r.native = None;
                return;
            }
            intent.request()
        }
        Action::Mount => {
            let s = shared.lock().unwrap();
            let Some(intent) = s
                .locations
                .get(id)
                .and_then(|r| r.native.as_ref())
                .and_then(|l| l.intent.as_ref())
            else {
                return;
            };
            intent.request()
        }
        Action::Answer {
            mount,
            serial,
            answer,
        } => gv::Request::Answer {
            mount,
            serial,
            answer,
        },
        Action::Release => {
            release(shared, host, id, &attempt);
            return;
        }
    };
    let mounting = matches!(request, gv::Request::MountUri { .. });
    let outcome = host.native_call(&request);
    // Only a transport failure can hide admission. Retry exactly once with the
    // immutable intent, never a new attempt, before retaining uncertainty.
    let outcome = if mounting && outcome.is_err() {
        host.native_call(&request)
    } else {
        outcome
    };
    let mut s = shared.lock().unwrap();
    let outcome = match outcome {
        Ok(reply) if accept_snapshot(&mut s, &reply.snapshot) => Ok(reply),
        Ok(_) => Err(failure(gv::FailureKind::Stale)),
        Err(f) => Err(f),
    };
    let Some(r) = current(&mut s, id, &attempt) else {
        return;
    };
    if let Some(l) = &mut r.native {
        l.busy = false;
    }
    match outcome {
        Ok(reply) => {
            if reply.snapshot.service != attempt.service {
                set_failure(r, failure(gv::FailureKind::Stale));
                if let Some(l) = &mut r.native {
                    l.uncertain = true;
                }
            } else {
                if mounting {
                    if let Some(handle) = reply
                        .mount
                        .filter(|h| h.service == attempt.service && h.validate().is_ok())
                    {
                        r.native.as_mut().unwrap().uncertain = false;
                        if let Some(m) = reply.snapshot.mounts.iter().find(|m| m.handle == handle) {
                            r.view.native.as_mut().unwrap().mount =
                                Some(public_mount(m.clone(), true));
                            r.native.as_mut().unwrap().uncertain = false;
                        } else {
                            r.view.native.as_mut().unwrap().mount = Some(gv::Mount {
                                handle,
                                device: None,
                                title: String::new(),
                                transport: r
                                    .native
                                    .as_ref()
                                    .unwrap()
                                    .intent
                                    .as_ref()
                                    .unwrap()
                                    .transport,
                                readiness: gv::Readiness::Starting,
                                actual_root: None,
                                challenge: None,
                                capabilities: gv::Capabilities::default(),
                            });
                        }
                    } else if reply.failure.is_some() {
                        r.native = None;
                    } else {
                        r.native.as_mut().unwrap().uncertain = true;
                    }
                }
                if let Some(f) = reply.failure {
                    set_failure(r, f);
                }
                reconcile(r, &reply.snapshot);
            }
        }
        Err(f) => {
            set_failure(r, f);
            if mounting {
                r.native.as_mut().unwrap().uncertain = true;
            }
        }
    }
    if let Some(l) = &mut r.native {
        if l.release && !l.uncertain {
            l.pending = Some(Action::Release);
        }
    }
    if persist_custody(&mut s).is_err() {
        custody_failure(&mut s);
    }
    s.changed.notify_all();
}
fn release(shared: &Shared, host: &dyn Host, id: &str, attempt: &gv::Handle) {
    let outcome = host.native_call(&gv::Request::Snapshot);
    let handle = {
        let mut s = shared.lock().unwrap();
        let outcome = match outcome {
            Ok(reply) if accept_snapshot(&mut s, &reply.snapshot) => Ok(reply),
            Ok(_) => Err(failure(gv::FailureKind::Stale)),
            Err(f) => Err(f),
        };
        let Some(r) = current(&mut s, id, attempt) else {
            return;
        };
        match outcome {
            Ok(reply) => reconcile(r, &reply.snapshot),
            Err(f) => set_failure(r, f),
        }
        let Some(lease) = &mut r.native else {
            let _ = persist_custody(&mut s);
            return;
        };
        lease.busy = false;
        r.view
            .native
            .as_ref()
            .and_then(|v| v.mount.as_ref())
            .cloned()
    };
    let Some(mount) = handle else {
        return;
    };
    let request = if let Some(c) = mount.challenge {
        gv::Request::Answer {
            mount: mount.handle.clone(),
            serial: c.serial,
            answer: gv::AuthAnswer::Cancel,
        }
    } else if matches!(mount.readiness, gv::Readiness::Starting) {
        let mut s = shared.lock().unwrap();
        if let Some(r) = current(&mut s, id, attempt) {
            set_failure(r, failure(gv::FailureKind::Busy));
        }
        return;
    } else {
        gv::Request::Unmount {
            mount: mount.handle.clone(),
        }
    };
    let outcome = host.native_call(&request);
    // Always check exact logical absence, including a lost release reply.
    let checked = host.native_call(&gv::Request::Snapshot);
    let mut s = shared.lock().unwrap();
    let checked = match checked {
        Ok(reply) if accept_snapshot(&mut s, &reply.snapshot) => Ok(reply),
        Ok(_) => Err(failure(gv::FailureKind::Stale)),
        Err(f) => Err(f),
    };
    let Some(r) = current(&mut s, id, attempt) else {
        return;
    };
    if let Some(l) = &mut r.native {
        l.busy = false;
    }
    let release_failure = match outcome {
        Ok(reply) => reply.failure,
        Err(f) => Some(f),
    };
    match checked {
        Ok(reply) => reconcile(r, &reply.snapshot),
        Err(f) => set_failure(r, f),
    }
    if r.native.is_some() {
        if let Some(f) = release_failure {
            set_failure(r, f);
        }
    }
    if persist_custody(&mut s).is_err() {
        custody_failure(&mut s);
    }
    s.changed.notify_all();
}

#[cfg(test)]
#[path = "network_locations_native_tests.rs"]
mod tests;

//! Finds local file servers via one-shot DNS-SD queries (no listening socket). SMB share listing
//! uses a short unauthenticated native connection that always disconnects afterwards.
use seeddesk_core::gvfs_protocol as gv;
use seeddesk_core::network_locations_protocol::{Found, Location, Shares, Transport};
use seeddesk_printing::Advertised;
use std::{collections::BTreeSet, net::IpAddr, time::Duration};

/// How long one search asks the network. Servers answer in well under a
/// second; the rest covers retried questions on busy networks.
const SEARCH: Duration = Duration::from_secs(3);
/// Plain-HTTP WebDAV is not offered: SeedDesk connects to WebDAV over HTTPS only.
const SERVICES: [&str; 4] = ["_smb._tcp", "_webdavs._tcp", "_nfs._tcp", "_sftp-ssh._tcp"];

pub fn search() -> Result<Vec<Found>, String> {
    let advertised = seeddesk_printing::browse(&SERVICES, SEARCH).map_err(|_| {
        "No network connection could be searched. Check that this computer is on a network."
            .to_owned()
    })?;
    Ok(found(&advertised, &|host, port| resolves(host, port)))
}

/// Whether the system resolves `host` itself, so a saved location can keep
/// the name rather than an address that may change.
fn resolves(host: &str, port: u16) -> bool {
    use std::net::ToSocketAddrs;
    (host, port)
        .to_socket_addrs()
        .is_ok_and(|mut addresses| addresses.next().is_some())
}

fn found(advertised: &[Advertised], resolves: &dyn Fn(&str, u16) -> bool) -> Vec<Found> {
    let mut seen = BTreeSet::new();
    let mut found: Vec<Found> = advertised
        .iter()
        .filter_map(|service| location(service, resolves))
        .filter(|found| seen.insert((found.server.clone(), found.folder.clone())))
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name).then(a.server.cmp(&b.server)));
    found
}

fn location(service: &Advertised, resolves: &dyn Fn(&str, u16) -> bool) -> Option<Found> {
    let host = service.host.trim_end_matches('.');
    // A name the system cannot resolve would make a location that never connects.
    let authority = if resolves(host, service.port) {
        host.to_ascii_lowercase()
    } else {
        let address = service
            .addresses
            .iter()
            .find(|ip| ip.is_ipv4())
            .or(service.addresses.first())?;
        match address {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        }
    };
    let port = |default: u16| {
        if service.port == default {
            String::new()
        } else {
            format!(":{}", service.port)
        }
    };
    let path = service
        .text
        .iter()
        .find(|(key, _)| key == "path")
        .map(|(_, value)| value.trim_matches('/').to_owned())
        .unwrap_or_default();
    let (server, folder, check) = match service.service.as_str() {
        // The share is chosen afterwards from the server's own list.
        "_smb._tcp" => {
            let server = format!("smb://{authority}{}/", port(445));
            let check = format!("{server}share");
            (server, String::new(), check)
        }
        "_webdavs._tcp" => {
            // A certificate names the host, never its address.
            if !resolves(host, service.port) {
                return None;
            }
            let server = format!("https://{authority}{}/{path}", port(443));
            (server.clone(), String::new(), server)
        }
        "_nfs._tcp" if !path.is_empty() => {
            let server = format!("nfs://{authority}{}/{path}", port(2049));
            (server.clone(), String::new(), server)
        }
        // Other SSH ports are set in SSH configuration, never in a location.
        "_sftp-ssh._tcp" if service.port == 22 => (authority.clone(), String::new(), authority),
        _ => return None,
    };
    let location = Location {
        id: "0".repeat(31) + "1",
        name: service.instance.clone(),
        server: check,
        folder: folder.clone(),
        read_only: false,
        on_session_start: false,
    };
    location.validate().ok()?;
    if service.service == "_sftp-ssh._tcp" && location.transport() != Transport::Sshfs {
        return None;
    }
    Some(Found {
        name: service.instance.chars().take(128).collect(),
        server,
        folder,
    })
}

/// The shares `server` (`smb://host[:port]/`) lists without signing in.
pub fn shares(server: &str) -> Shares {
    let answer = |names: Vec<String>, note: Option<&str>| Shares {
        server: server.to_owned(),
        names,
        note: note.map(str::to_owned),
    };
    let trimmed = server.trim_end_matches('/');
    let checked = Location {
        id: "0".repeat(31) + "1",
        name: "Share list".into(),
        server: format!("{trimmed}/share"),
        folder: String::new(),
        read_only: false,
        on_session_start: false,
    };
    if !trimmed.starts_with("smb://")
        || trimmed["smb://".len()..].contains('/')
        || checked.validate().is_err()
    {
        return answer(Vec::new(), Some("Enter an SMB server as smb://server/."));
    }
    match list(&format!("{trimmed}/")) {
        Ok(mut names) => {
            names.retain(|name| !name.ends_with('$'));
            names.sort();
            let note = names
                .is_empty()
                .then_some("This server lists no shares. Enter the share name after its address.");
            answer(names, note)
        }
        Err(note) => answer(Vec::new(), Some(note)),
    }
}

fn list(uri: &str) -> Result<Vec<String>, &'static str> {
    let unavailable =
        "The share list could not be read. Enter the share name after the server's address.";
    let snapshot = gv::call(&gv::Request::Snapshot, &gv::FRAME_CLOCK)
        .map_err(|_| unavailable)?
        .snapshot;
    if !matches!(snapshot.readiness, gv::Readiness::Ready) {
        return Err(unavailable);
    }
    // The reservation lease ends with this function, so an interrupted
    // listing leaves no attempt behind in the connection service.
    let (reservation, _lease) =
        gv::reserve_mount_attempt(&snapshot.service, &gv::FRAME_CLOCK).map_err(|_| unavailable)?;
    let reply = gv::call(
        &gv::Request::MountReserved {
            attempt: reservation.attempt,
            interactive: false,
            transport: gv::Transport::SmbServer,
            uri: uri.to_owned(),
            title: "Share list".into(),
        },
        &gv::FRAME_CLOCK,
    )
    .map_err(|_| unavailable)?;
    let mount = reply.mount.ok_or(unavailable)?;
    let listed = ready(&mount).and_then(|()| names(&mount, unavailable));
    let _ = gv::call(&gv::Request::Unmount { mount }, &gv::FRAME_CLOCK);
    listed
}

fn ready(mount: &gv::MountHandle) -> Result<(), &'static str> {
    let unavailable = "The server did not answer. Enter the share name after its address.";
    let signed_in = "This server lists its shares only after you sign in. Enter the share name after its address.";
    let watchdog = seeddesk_core::clock::Watchdog::named("network.share_list");
    let deadline = watchdog.deadline(Duration::from_secs(30));
    let mut stream = gv::subscribe(&gv::FRAME_CLOCK).map_err(|_| unavailable)?;
    loop {
        let (reply, _): (gv::Reply, _) =
            gv::read_frame_bounded(&mut stream, watchdog.remaining(deadline), &gv::FRAME_CLOCK)
                .map_err(|_| unavailable)?;
        match reply
            .snapshot
            .mounts
            .iter()
            .find(|m| &m.handle == mount)
            .map(|m| &m.readiness)
        {
            Some(gv::Readiness::Ready) => return Ok(()),
            Some(gv::Readiness::Failed { failure })
                if failure.kind == gv::FailureKind::Permission =>
            {
                return Err(signed_in)
            }
            Some(gv::Readiness::Failed { .. }) | None => return Err(unavailable),
            Some(gv::Readiness::Starting) => {}
        }
    }
}

fn names(mount: &gv::MountHandle, unavailable: &'static str) -> Result<Vec<String>, &'static str> {
    let object = gv::ObjectRef {
        mount: mount.clone(),
        relative_path: String::new(),
    };
    let mut names = Vec::new();
    let mut cursor = None;
    loop {
        let reply = gv::call(
            &gv::Request::Enumerate {
                object: object.clone(),
                cursor,
            },
            &gv::FRAME_CLOCK,
        )
        .map_err(|_| unavailable)?;
        let page = reply.enumeration.ok_or(unavailable)?;
        names.extend(page.entries.into_iter().map(|entry| entry.name));
        match page.cursor {
            Some(next) => cursor = Some(next),
            None => return Ok(names),
        }
    }
}

#[cfg(test)]
#[path = "network_servers_tests.rs"]
mod tests;

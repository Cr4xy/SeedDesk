//! Finite business services. Every entry point runs on an owned worker, never
//! on the window callback. Profile writes use the guarded profile transport.
use super::{
    client::Client,
    configuration as config,
    dbus_util::{self, RegularFileError},
    nm::{self, hotspot, vpn},
    profile_client,
};
use std::{io::Read, path::Path};

fn load(
    client: &mut Client,
    profile: config::ProfileIdentity,
) -> Result<config::Snapshot, config::Failure> {
    match client.carry_profile(&profile_client::Command::Load { token: 1, profile }) {
        config::Event::Loaded { result, .. } => result,
        _ => Err(config::Failure::InvalidProfile),
    }
}

/// Fresh capabilities from the same uniquely named manager used by the write.
pub fn capabilities(
    client: &mut Client,
    device: &str,
) -> Result<(String, hotspot::Capabilities), config::Failure> {
    let owner = client
        .network_manager_owner()
        .map_err(|_| config::Failure::Unavailable)?;
    let reply = client
        .call(dbus_util::managed_objects_msg(
            &owner,
            nm::OBJECT_MANAGER_PATH,
        ))
        .map_err(|_| config::Failure::Unavailable)?;
    let capabilities =
        hotspot::Capabilities::from_objects(&nm::Objects::from_reply(&reply), device);
    if client
        .network_manager_owner()
        .map_err(|_| config::Failure::Unavailable)?
        != owner
    {
        return Err(config::Failure::Changed);
    }
    Ok((owner, capabilities))
}

/// Guard a special-purpose write immediately before the existing transport.
/// This is additional type/capability validation, never a second write policy.
pub fn guarded(
    client: &mut Client,
    command: &profile_client::Command,
    guard: &Guard,
) -> config::Event {
    let checked = (|| {
        match (guard, command) {
            (
                Guard::HotspotCreate { device },
                profile_client::Command::Create {
                    owner, settings, ..
                },
            ) => {
                let (current, caps) = capabilities(client, device)?;
                if &current != owner {
                    return Err(config::Failure::Changed);
                }
                hotspot::validate_start(settings, &caps).map_err(config::Failure::Validation)?;
            }
            (
                Guard::HotspotStart {
                    device,
                    disruption_confirmed,
                },
                profile_client::Command::Activate { profile, .. },
            ) => {
                let snapshot = load(client, profile.clone())?;
                let (owner, caps) = capabilities(client, device)?;
                if owner != profile.owner {
                    return Err(config::Failure::Changed);
                }
                hotspot::validate_start(&snapshot.settings, &caps)
                    .map_err(config::Failure::Validation)?;
                if !disruption_confirmed {
                    if let Some(message) = caps.disruption_message() {
                        return Err(config::Failure::Validation(message.into()));
                    }
                }
            }
            (Guard::Tunnel(kind), profile_client::Command::Activate { profile, .. }) => {
                let snapshot = load(client, profile.clone())?;
                vpn::TunnelIdentity {
                    connection: profile.path.clone(),
                    uuid: profile.uuid.clone(),
                    kind: *kind,
                }
                .verify(&snapshot.settings)
                .map_err(config::Failure::Validation)?;
                if *kind == vpn::TunnelKind::Vpn
                    && dbus_util::section_text(&snapshot.settings, "vpn", "service-type").is_empty()
                {
                    return Err(config::Failure::InvalidProfile);
                }
            }
            _ => return Err(config::Failure::InvalidProfile),
        }
        Ok(())
    })();
    match checked {
        Ok(()) => client.carry_profile(command),
        Err(e) => command.failed(e),
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Guard {
    HotspotCreate {
        device: String,
    },
    HotspotStart {
        device: String,
        disruption_confirmed: bool,
    },
    Tunnel(vpn::TunnelKind),
}

pub fn new_uuid() -> Result<String, config::Failure> {
    // The app's existing OS entropy primitive; no new dependency or fallback.
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| config::Failure::Unavailable)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

pub fn wireguard_file(
    path: &Path,
    name: &str,
    interface: &str,
) -> Result<vpn::WireGuardTextDraft, config::Failure> {
    if !path.is_absolute() {
        return Err(config::Failure::Validation(
            "Choose a configuration file by its absolute path.".into(),
        ));
    }
    // Only a regular file has an end; endless sources are refused for what they
    // are. Its content is streamed on this worker, so size alone refuses nothing.
    let file = dbus_util::open_regular_file(path).map_err(|e| match e {
        RegularFileError::Unreadable => config::Failure::Unavailable,
        RegularFileError::NotAFile => config::Failure::InvalidProfile,
    })?;
    vpn::import_wireguard(name, interface, std::io::BufReader::new(file))
        .map(Into::into)
        .map_err(|e| match e {
            vpn::WireGuardFileError::Unreadable => config::Failure::InvalidProfile,
            vpn::WireGuardFileError::Invalid(reason) => config::Failure::Validation(reason),
        })
}

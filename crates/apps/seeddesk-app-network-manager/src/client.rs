//! Unprivileged window delegates network changes to NetworkManager via polkit (active login
//! session).
//! ObjectManager fetches state in one call; stored connections are reread per path (cached by
//! profile version) because settings can change at an unchanged path.

use std::collections::BTreeMap;

use seeddesk_app_services::dbus::{Connection, Error, Message, Value};

use crate::dbus_util;
use crate::model::{Counters, Machine, Saved, Security};
use crate::nm::{
    self, Objects, CONNECTION_INTERFACE, DEVICE_INTERFACE, MANAGER_INTERFACE, MANAGER_PATH,
    NO_OBJECT, OBJECT_MANAGER_PATH, SERVICE, WIRELESS_INTERFACE,
};
use crate::traffic;

/// Stored profile as shown (service incarnation, object path, and UUID).
/// Both owner and UUID are required because a restarted manager may assign the same path to a
/// different profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub owner: String,
    pub path: String,
    pub uuid: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    /// Whatever stored profile the device offers, as a wired device's Connect.
    Profile,
    /// Join one ordinary Wi-Fi network: only an infrastructure profile for
    /// exactly this network, through the access point that was shown, or any
    /// of its access points (`/`) when none was.
    Infrastructure {
        access_point: String,
        ssid: Vec<u8>,
        key_management: String,
    },
}

impl Intent {
    /// Whether a profile read fresh before acting is still what was chosen.
    #[must_use]
    pub fn fits(&self, fresh: &Saved) -> bool {
        match self {
            Self::Profile => true,
            Self::Infrastructure {
                ssid,
                key_management,
                ..
            } => {
                fresh.is_infrastructure()
                    && fresh.ssid == *ssid
                    && fresh.key_management == *key_management
            }
        }
    }

    /// The access point an activation names, which NetworkManager calls its
    /// specific object.
    fn specific_object(&self) -> String {
        match self {
            Self::Profile => NO_OBJECT.to_owned(),
            Self::Infrastructure { access_point, .. } => access_point.clone(),
        }
    }
}

/// What NetworkManager accepted for one personal Wi-Fi join: the profile it
/// stored and the attempt it started, both in the incarnation that answered.
/// The join is not over until that attempt connects or ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Joined {
    pub owner: String,
    pub saved: String,
    pub active: String,
}

const RESTARTED: &str =
    "NetworkManager restarted since this was shown, so nothing was changed. Check the list and try again.";
const CHANGED: &str =
    "That saved network changed since it was shown, so nothing was changed. Check the list and try again.";
const NOT_THAT_NETWORK: &str =
    "That saved profile is not an ordinary connection to this Wi-Fi network, so it was not started.";

#[derive(Clone, PartialEq)]
pub enum Command {
    Profile(super::profile_client::Command),
    GuardedProfile {
        command: super::profile_client::Command,
        guard: super::vpn_client::Guard,
    },
    LoadEnterprise {
        token: u64,
        owner: String,
        connection: String,
    },
    Enterprise {
        token: u64,
        device: String,
        access_point: String,
        name: String,
        ssid: Vec<u8>,
        config: Box<crate::enterprise::Config>,
        secret: crate::enterprise::Secret,
        saved: Option<crate::enterprise_client::SavedEdit>,
        /// The admitted save this order carries, kept until it is settled.
        custody: Option<super::enterprise_custody::Envelope>,
    },
    CancelEnterprise {
        token: u64,
    },
    Connect {
        device: String,
        profile: Profile,
        intent: Intent,
    },
    Join {
        owner: String,
        device: String,
        access_point: String,
        name: String,
        ssid: Vec<u8>,
        security: Security,
        secret: String,
    },
    /// Correct the passphrase of the profile an earlier join stored, and
    /// bring it up again, rather than storing another one.
    Rejoin {
        owner: String,
        saved: String,
        device: String,
        access_point: String,
        ssid: Vec<u8>,
        security: Security,
        secret: String,
    },
    CancelJoin {
        owner: String,
        active: String,
    },
    Disconnect {
        owner: String,
        device: String,
    },
    Scan {
        owner: String,
        device: String,
    },
    Forget {
        profile: Profile,
    },
    Networking(bool),
    Wireless(bool),
    Reread,
    /// Follow the machine, or stop asking about it while nobody is looking.
    /// It is the host's own order ([`super::host::Host::watch`]).
    Watch(bool),
    SignIn,
    CheckConnectivity,
    Radios(super::radio::Action),
    Sim(super::sim::Request),
    Sharing(Box<super::sharing::Action>),
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Command")
            .field("attempt", &self.attempt())
            .finish_non_exhaustive()
    }
}

impl Command {
    pub const fn captive_action(&self) -> Option<super::captive::Action> {
        match self {
            Self::SignIn => Some(super::captive::Action::SignIn),
            Self::CheckConnectivity => Some(super::captive::Action::Check),
            _ => None,
        }
    }

    /// What this command was trying to do, for the one line the window shows
    /// when the machine refuses it.
    #[must_use]
    pub const fn attempt(&self) -> &'static str {
        match self {
            Self::Profile(command) | Self::GuardedProfile { command, .. } => command.attempt(),
            Self::LoadEnterprise { .. } => "read enterprise settings",
            Self::Enterprise { .. } => "connect to the enterprise network",
            Self::CancelEnterprise { .. } => "cancel the enterprise connection",
            Self::Connect { .. } => "connect that",
            Self::Join { .. } | Self::Rejoin { .. } => "join that network",
            Self::CancelJoin { .. } => "cancel joining that network",
            Self::Disconnect { .. } => "disconnect that",
            Self::Scan { .. } => "look for networks",
            Self::Forget { .. } => "forget that network",
            Self::Networking(true) => "switch networking on",
            Self::Networking(false) => "switch networking off",
            Self::Wireless(true) => "switch the radio on",
            Self::Wireless(false) => "switch the radio off",
            Self::Reread | Self::Watch(_) => "ask about this machine's networks",
            Self::SignIn => "open network sign-in",
            Self::CheckConnectivity => "check internet access",
            Self::Radios(_) => "change radio mode",
            Self::Sim(request) => match request.action {
                super::sim::Action::Read { .. } => "read SIM recovery state",
                super::sim::Action::Submit { .. } => "send this SIM recovery code",
            },
            Self::Sharing(_) => "share this Wi-Fi connection",
        }
    }

    /// Whether carrying this out changes the machine, which is what makes the
    /// window ask again straight afterwards.
    #[must_use]
    pub const fn changes_the_machine(&self) -> bool {
        !matches!(
            self,
            Self::Reread
                | Self::Watch(_)
                | Self::SignIn
                | Self::CheckConnectivity
                | Self::Sharing(_)
                | Self::Radios(super::radio::Action::Read)
                | Self::Sim(super::sim::Request {
                    action: super::sim::Action::Read { .. },
                    ..
                })
                | Self::Profile(super::profile_client::Command::Load { .. })
        )
    }
}

/// Read what each device has carried, when there is a window to show it in.
fn count_traffic(machine: &mut Machine, for_window: bool, mut read: impl FnMut(&str) -> Counters) {
    if !for_window {
        return;
    }
    for device in &mut machine.devices {
        device.counters = read(&device.interface);
    }
}

pub struct Client {
    pub(super) connection: Connection,
    pub(super) agent: crate::enterprise_client::Agent,
    /// Whether a Settings window is following this machine.
    for_window: bool,
    pub(super) profile_cache: BTreeMap<String, super::profile_client::CachedProfile>,
    pub(super) configuration_events: Vec<super::configuration::Event>,
    pub(super) enterprise_events: Vec<crate::enterprise_client::Event>,
    pub(super) enterprise_active: Option<(u64, String, String)>,
    pub(super) enterprise_custody: Option<super::enterprise_custody::Custody>,
    settings: BTreeMap<String, Saved>,
    settings_versions: BTreeMap<String, u64>,
    manager_owner: String,
    pub(super) pinned_owner: Option<String>,
    pub(super) sharing_leases: super::sharing::Leases,
}

impl Client {
    pub fn open() -> Result<Self, Error> {
        Self::from_connection(Connection::system()?)
    }

    pub(super) fn from_connection(mut connection: Connection) -> Result<Self, Error> {
        connection.set_read_timeout(std::time::Duration::from_secs(20))?;
        Ok(Self {
            connection,
            agent: Default::default(),
            for_window: false,
            profile_cache: BTreeMap::new(),
            configuration_events: Vec::new(),
            enterprise_events: Vec::new(),
            enterprise_active: None,
            enterprise_custody: None,
            settings: BTreeMap::new(),
            settings_versions: BTreeMap::new(),
            manager_owner: String::new(),
            pinned_owner: None,
            sharing_leases: Default::default(),
        })
    }

    /// Whether an admitted enterprise save is still in this client's hands:
    /// the window having gone then loses only what it would have shown.
    #[must_use]
    pub fn holds_custody(&self) -> bool {
        self.enterprise_custody.is_some()
    }

    /// Whether NetworkManager may ask this client for a secret, on the bus.
    #[must_use]
    pub fn answers_for_secrets(&self) -> bool {
        !self.agent.owner.is_empty()
    }

    /// The profile inventory and the traffic readout belong to a Settings
    /// window; the session watcher uses neither.
    pub fn set_for_window(&mut self, window: bool) {
        self.for_window = window;
    }

    pub fn describe(&mut self) -> Result<Machine, Error> {
        let owner = self.network_manager_owner()?;
        if !self.manager_owner.is_empty() && self.manager_owner != owner {
            return Err(Error::Protocol("NetworkManager restarted. Check the saved network and reopen enterprise setup before retrying.".into()));
        }
        self.manager_owner = owner.clone();
        let reply = self.call(dbus_util::managed_objects_msg(&owner, OBJECT_MANAGER_PATH))?;
        let objects = Objects::from_reply(&reply);
        if !objects.has(MANAGER_PATH, MANAGER_INTERFACE) {
            return Err(Error::Protocol(
                "this machine's network manager described nothing".to_owned(),
            ));
        }
        self.read_settings(&objects, &owner);
        if self.for_window {
            self.describe_configuration(&objects, &owner);
        }
        let mut machine = nm::machine_of(&objects, &self.settings);
        machine.manager_owner = owner.clone();
        machine.radios = super::radio_client::from_nm_objects(&objects, &owner);
        // BlueZ is observed only on deliberate radio requests, never by the
        // session's network-warning refresh. This is an NM-only observation.
        machine.radios.issues.push((
            super::radio::Kind::Bluetooth,
            super::radio::Failure::Unknown,
        ));
        if let Some((_, active, _)) = &self.enterprise_active {
            if machine.devices.iter().any(|d| {
                d.active.as_ref().is_some_and(|a| &a.path == active)
                    && d.state == crate::model::State::Connected
            }) {
                self.agent.secret.0.clear();
            }
        }
        self.settle_custody(&machine);
        count_traffic(&mut machine, self.for_window, traffic::counters);
        Ok(machine)
    }

    fn read_settings(&mut self, objects: &Objects, owner: &str) {
        let present: Vec<String> = objects
            .all_with(CONNECTION_INTERFACE)
            .map(|(path, _)| path.to_owned())
            .collect();
        self.settings.retain(|path, _| present.contains(path));
        self.profile_cache.retain(|path, _| present.contains(path));
        self.settings_versions
            .retain(|path, _| present.contains(path));
        for path in present {
            let version = objects
                .properties(&path, CONNECTION_INTERFACE)
                .map(|p| nm::number(p, "VersionId"))
                .unwrap_or(0);
            if version != 0 && self.settings_versions.get(&path) == Some(&version) {
                continue;
            }
            // A connection the machine will not describe is one this window
            // simply does not know the network of. Everything else about the
            // machine is still worth showing, so this is not a failure.
            let Ok(reply) = self.call(Message::call(
                owner,
                &path,
                CONNECTION_INTERFACE,
                "GetSettings",
                Vec::new(),
            )) else {
                self.settings.remove(&path);
                self.settings_versions.remove(&path);
                self.profile_cache.remove(&path);
                continue;
            };
            let Some(settings) = reply.body.first() else {
                continue;
            };
            if version != 0 {
                self.profile_cache.insert(
                    path.clone(),
                    super::profile_client::CachedProfile {
                        owner: owner.into(),
                        version,
                        settings: settings.clone(),
                    },
                );
            }
            self.settings
                .insert(path.clone(), nm::saved_of(&path, settings));
            self.settings_versions.insert(path, version);
        }
    }

    pub fn carry_out(&mut self, command: &Command) -> Result<(), Error> {
        match command {
            // These actions require their structured results; host dispatches
            // them through radios()/sharing() instead of discarding the receipt.
            Command::Radios(_) | Command::Sharing(_) | Command::Sim(_) => Err(Error::Protocol(
                "This request needs its specialized result handler.".into(),
            )),
            Command::GuardedProfile { command, guard } => {
                let event = super::vpn_client::guarded(self, command, guard);
                self.configuration_events.push(event);
                Ok(())
            }
            Command::Profile(command) => {
                let event = self.carry_profile(command);
                self.configuration_events.push(event);
                Ok(())
            }
            Command::LoadEnterprise {
                token,
                owner,
                connection,
            } => {
                self.load_enterprise(*token, owner, connection);
                Ok(())
            }
            Command::Enterprise { .. } => {
                self.save_enterprise(command);
                Ok(())
            }
            Command::CancelEnterprise { token } => self.cancel_enterprise(*token),
            Command::Reread | Command::Watch(_) => Ok(()),
            Command::SignIn => self.captive(super::captive::Action::SignIn).map(|_| ()),
            Command::CheckConnectivity => self.captive(super::captive::Action::Check).map(|_| ()),
            Command::Connect {
                device,
                profile,
                intent,
            } => self.with_owner(&profile.owner, |client| {
                let settings = client.shown_profile(profile)?;
                if !intent.fits(&nm::saved_of(&profile.path, &settings)) {
                    return Err(Error::Protocol(NOT_THAT_NETWORK.into()));
                }
                // Only a profile that is still the one chosen gets the
                // credential agent ready for it.
                if settings.entry("802-1x").is_some() {
                    client.prepare_agent(&profile.path, &settings, Default::default())?;
                }
                client.nm_activate(&profile.path, device, &intent.specific_object())?;
                Ok(())
            }),
            Command::Join { .. } | Command::Rejoin { .. } => self.join(command).map(drop),
            Command::CancelJoin { owner, active } => {
                // An attempt of a manager that is no longer answering ended
                // with it.
                if self.network_manager_owner()? != *owner {
                    return Ok(());
                }
                self.with_owner(owner, |client| {
                    client.nm_deactivate(SERVICE, active)?;
                    Ok(())
                })
            }
            Command::Disconnect { owner, device } => self.with_owner(owner, |client| {
                client.nm_call(device, DEVICE_INTERFACE, "Disconnect", Vec::new())?;
                Ok(())
            }),
            Command::Scan { owner, device } => self.with_owner(owner, |client| {
                client.nm_call(
                    device,
                    WIRELESS_INTERFACE,
                    "RequestScan",
                    vec![Value::empty_options()],
                )?;
                Ok(())
            }),
            Command::Forget { profile } => self.with_owner(&profile.owner, |client| {
                client.shown_profile(profile)?;
                client.nm_call(&profile.path, CONNECTION_INTERFACE, "Delete", Vec::new())?;
                Ok(())
            }),
            Command::Networking(on) => {
                self.nm_manager("Enable", vec![Value::Bool(*on)])?;
                Ok(())
            }
            Command::Wireless(on) => {
                self.call(dbus_util::set_prop_msg(
                    SERVICE,
                    MANAGER_PATH,
                    MANAGER_INTERFACE,
                    "WirelessEnabled",
                    Value::Bool(*on),
                ))?;
                Ok(())
            }
        }
    }

    pub fn captive(
        &mut self,
        action: super::captive::Action,
    ) -> Result<super::captive::Outcome, Error> {
        let owner = self.network_manager_owner()?;
        if !self.manager_owner.is_empty() && self.manager_owner != owner {
            return Err(Error::Protocol("NetworkManager restarted. Refresh the network before trying sign-in or checking again.".into()));
        }
        self.with_pinned_owner(Some(owner), |client| {
            super::captive::perform(
                action,
                |request| client.call(request),
                |uri| {
                    seeddesk_app_services::open_file::open_resource(std::ffi::OsStr::new(uri), None)
                },
            )
        })
    }

    pub fn join(&mut self, command: &Command) -> Result<Joined, Error> {
        match command {
            Command::Join {
                owner,
                device,
                access_point,
                name,
                ssid,
                security,
                secret,
            } => {
                if *security == Security::Enterprise {
                    return Err(Error::Protocol("Use enterprise setup to provide the account and server verification settings.".into()));
                }
                self.with_owner(owner, |client| {
                    let reply = client.nm_manager(
                        "AddAndActivateConnection",
                        vec![
                            nm::wireless_connection(name, ssid, *security, secret),
                            Value::ObjectPath(device.clone()),
                            Value::ObjectPath(access_point.clone()),
                        ],
                    )?;
                    match (
                        dbus_util::reply_object_path(&reply, 0),
                        dbus_util::reply_object_path(&reply, 1),
                    ) {
                        (Some(saved), Some(active)) => Ok(Joined {
                            owner: owner.clone(),
                            saved,
                            active,
                        }),
                        _ => Err(Error::Protocol(
                            "NetworkManager did not identify the joined network.".into(),
                        )),
                    }
                })
            }
            Command::Rejoin {
                owner,
                saved,
                device,
                access_point,
                ssid,
                security,
                secret,
            } => self.with_owner(owner, |client| {
                let version = client.nm_version_id(saved)?;
                if version == 0 {
                    return Err(Error::Protocol("Correcting a saved passphrase here requires NetworkManager 1.44 or newer. Forget the network, then join it again.".into()));
                }
                let mut settings = client.nm_get_settings(saved)?;
                let fresh = nm::saved_of(saved, &settings);
                let Some(section) = nm::with_secret(&settings, *security, secret)
                    .filter(|_| fresh.is_infrastructure() && fresh.ssid == *ssid)
                else {
                    return Err(Error::Protocol(NOT_THAT_NETWORK.into()));
                };
                super::enterprise::replace(&mut settings, "802-11-wireless-security", section, false);
                client.nm_update2(saved, settings, super::profile_client::SAVE_FLAGS, version)?;
                let reply = client.nm_activate(saved, device, access_point)?;
                let active = dbus_util::reply_object_path(&reply, 0).ok_or_else(|| {
                    Error::Protocol(
                        "NetworkManager did not identify the connection attempt.".into(),
                    )
                })?;
                Ok(Joined {
                    owner: owner.clone(),
                    saved: saved.clone(),
                    active,
                })
            }),
            _ => Err(Error::Protocol("This is not a join.".into())),
        }
    }

    pub(super) fn with_pinned_owner<T>(
        &mut self,
        owner: Option<String>,
        act: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let previous = std::mem::replace(&mut self.pinned_owner, owner);
        let result = act(self);
        self.pinned_owner = previous;
        result
    }

    /// Execute an action only against the unique bus name that described its target.
    /// A restarted manager is never addressed because it could map the same object paths to
    /// different profiles.
    pub(super) fn with_owner<T>(
        &mut self,
        owner: &str,
        act: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if owner.is_empty() || self.network_manager_owner()? != owner {
            return Err(Error::Protocol(RESTARTED.into()));
        }
        self.with_pinned_owner(Some(owner.to_owned()), act)
    }

    fn shown_profile(&mut self, profile: &Profile) -> Result<Value, Error> {
        let settings = self.nm_get_settings(&profile.path)?;
        if profile.uuid.is_empty() || nm::saved_of(&profile.path, &settings).uuid != profile.uuid {
            return Err(Error::Protocol(CHANGED.into()));
        }
        Ok(settings)
    }

    pub(super) fn nm_call(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
    ) -> Result<Message, Error> {
        self.call(Message::call(SERVICE, path, interface, member, body))
    }

    pub(super) fn nm_manager(&mut self, member: &str, body: Vec<Value>) -> Result<Message, Error> {
        self.nm_call(MANAGER_PATH, MANAGER_INTERFACE, member, body)
    }

    pub(super) fn nm_get_settings(&mut self, path: &str) -> Result<Value, Error> {
        self.nm_call(path, CONNECTION_INTERFACE, "GetSettings", Vec::new())?
            .body
            .into_iter()
            .next()
            .ok_or_else(|| {
                Error::Protocol("The saved network's settings were not returned.".into())
            })
    }

    pub(super) fn nm_version_id(&mut self, path: &str) -> Result<u64, Error> {
        Ok(self
            .call(dbus_util::get_prop_msg(
                SERVICE,
                path,
                CONNECTION_INTERFACE,
                "VersionId",
            ))?
            .body
            .first()
            .and_then(Value::as_u64)
            .unwrap_or(0))
    }

    pub(super) fn nm_update2(
        &mut self,
        path: &str,
        settings: Value,
        flags: u32,
        version: u64,
    ) -> Result<Message, Error> {
        self.nm_call(
            path,
            CONNECTION_INTERFACE,
            "Update2",
            vec![
                settings,
                Value::U32(flags),
                dbus_util::props([("version-id", Value::U64(version))]),
            ],
        )
    }

    pub(super) fn nm_activate(
        &mut self,
        profile: &str,
        device: &str,
        specific_object: &str,
    ) -> Result<Message, Error> {
        self.nm_manager(
            "ActivateConnection",
            vec![
                Value::ObjectPath(profile.into()),
                Value::ObjectPath(device.into()),
                Value::ObjectPath(specific_object.into()),
            ],
        )
    }

    pub(super) fn nm_deactivate(&mut self, dest: &str, active: &str) -> Result<Message, Error> {
        self.call(Message::call(
            dest,
            MANAGER_PATH,
            MANAGER_INTERFACE,
            "DeactivateConnection",
            vec![Value::ObjectPath(active.into())],
        ))
    }

    pub(super) fn call(&mut self, mut request: Message) -> Result<Message, Error> {
        if request.destination.as_deref() == Some(SERVICE) {
            if let Some(owner) = &self.pinned_owner {
                request.destination = Some(owner.clone());
            }
        }
        self.connection.call(request, &mut self.agent)
    }
}

/// Format a refusal for the user, preferring NetworkManager's message since it names the network
/// and device.
/// Never expose the bare name of a remote D-Bus error.
#[must_use]
pub fn refusal(error: &Error, attempt: &str) -> crate::service_locale::DeferredText {
    if let Error::Remote { name, .. } = error {
        if let Some(key) = remote_meaning(name) {
            return crate::service_locale::deferred(key, &[]);
        }
    }
    let key = match attempt {
        "read enterprise settings" => "Could not read enterprise settings.",
        "connect to the enterprise network" => "Could not connect to the enterprise network.",
        "cancel the enterprise connection" => "Could not cancel the enterprise connection.",
        "connect that" => "Could not connect that.",
        "join that network" => "Could not join that network.",
        "cancel joining that network" => "Could not cancel joining that network.",
        "disconnect that" => "Could not disconnect that.",
        "look for networks" => "Could not look for networks.",
        "forget that network" => "Could not forget that network.",
        "switch networking on" => "Could not switch networking on.",
        "switch networking off" => "Could not switch networking off.",
        "switch the radio on" => "Could not switch the radio on.",
        "switch the radio off" => "Could not switch the radio off.",
        "ask about this machine's networks" => "Could not ask about this machine's networks.",
        "open network sign-in" => "Could not open network sign-in.",
        "check internet access" => "Could not check internet access.",
        _ => "Could not complete the network request.",
    };
    let detail = match error {
        Error::Remote { text, .. } if text.trim().is_empty() => {
            return crate::service_locale::composed(
                "{operation} {reason}",
                &[
                    ("operation", crate::service_locale::deferred(key, &[])),
                    (
                        "reason",
                        crate::service_locale::deferred("The machine gave no reason.", &[]),
                    ),
                ],
            );
        }
        Error::Remote { text, .. } => text.clone(),
        Error::Transport(text) | Error::Protocol(text) => text.clone(),
    };
    crate::service_locale::with_detail(key, detail)
}

fn remote_meaning(name: &str) -> Option<&'static str> {
    Some(match name {
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner" => "NetworkManager is not running.",
        "org.freedesktop.DBus.Error.AccessDenied"
        | "org.freedesktop.NetworkManager.PermissionDenied"
        | "org.freedesktop.NetworkManager.Settings.PermissionDenied"
        | "org.freedesktop.NetworkManager.Device.NotAllowed" => {
            "This session is not allowed to change networking."
        }
        "org.freedesktop.DBus.Error.NoReply" | "org.freedesktop.DBus.Error.Timeout" => {
            "NetworkManager did not answer in time."
        }
        "org.freedesktop.NetworkManager.Device.NotActive" => "This device is not connected.",
        "org.freedesktop.NetworkManager.UnknownDevice" => "This device is no longer available.",
        "org.freedesktop.NetworkManager.UnknownConnection" => "This network is no longer stored.",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{count_traffic, refusal, Command, Intent, Profile};
    use crate::model::{Counters, Saved, Security, WirelessMode};

    #[test]
    fn only_a_window_reads_what_each_interface_has_carried() {
        let carried = Counters {
            received: 7,
            sent: 9,
        };
        let mut machine = crate::fixture::described();
        for device in &mut machine.devices {
            device.counters = Counters::default();
        }
        let mut session = machine.clone();
        count_traffic(&mut session, false, |interface| {
            panic!("the session watcher read {interface}")
        });
        assert_eq!(session, machine);
        let mut read = Vec::new();
        count_traffic(&mut machine, true, |interface| {
            read.push(interface.to_owned());
            carried
        });
        assert!(machine.devices.iter().all(|d| d.counters == carried));
        assert_eq!(read.len(), machine.devices.len());
    }

    #[test]
    fn a_wifi_row_starts_only_an_ordinary_profile_for_exactly_its_network() {
        let intent = Intent::Infrastructure {
            access_point: "/ap/7".into(),
            ssid: b"Cafe".to_vec(),
            key_management: "wpa-psk".into(),
        };
        let ordinary = Saved {
            kind: "802-11-wireless".into(),
            ssid: b"Cafe".to_vec(),
            key_management: "wpa-psk".into(),
            ..Saved::default()
        };
        assert!(intent.fits(&ordinary));
        assert_eq!(intent.specific_object(), "/ap/7");
        let hotspot = Saved {
            mode: WirelessMode::AccessPoint,
            ..ordinary.clone()
        };
        assert!(!intent.fits(&hotspot), "a saved hotspot is never joined");
        let mesh = Saved {
            mode: WirelessMode::Other,
            ..ordinary.clone()
        };
        assert!(!intent.fits(&mesh), "an unknown mode is not infrastructure");
        let renamed = Saved {
            ssid: b"Other".to_vec(),
            ..ordinary.clone()
        };
        assert!(!intent.fits(&renamed));
        let resecured = Saved {
            key_management: "sae".into(),
            ..ordinary.clone()
        };
        assert!(!intent.fits(&resecured));
        let wired = Saved {
            kind: "802-3-ethernet".into(),
            ..Saved::default()
        };
        assert!(!intent.fits(&wired));
        assert!(Intent::Profile.fits(&wired));
        assert_eq!(Intent::Profile.specific_object(), "/");
    }
    use seeddesk_app_services::dbus::Error;

    #[test]
    fn every_command_says_what_it_was_trying_to_do() {
        let commands = [
            Command::Connect {
                device: "/d".to_owned(),
                profile: Profile::default(),
                intent: Intent::Profile,
            },
            Command::Join {
                owner: ":1.1".to_owned(),
                device: "/d".to_owned(),
                access_point: "/a".to_owned(),
                name: "Kitchen".to_owned(),
                ssid: b"Kitchen".to_vec(),
                security: Security::Wpa2,
                secret: "hunter2".to_owned(),
            },
            Command::Disconnect {
                owner: ":1.1".to_owned(),
                device: "/d".to_owned(),
            },
            Command::Scan {
                owner: ":1.1".to_owned(),
                device: "/d".to_owned(),
            },
            Command::Forget {
                profile: Profile::default(),
            },
            Command::Networking(true),
            Command::Wireless(false),
            Command::Reread,
        ];
        for command in &commands {
            let attempt = command.attempt();
            assert!(!attempt.is_empty());
            assert!(
                attempt.chars().next().is_some_and(char::is_lowercase),
                "an attempt reads on from \"Could not\": {attempt}"
            );
        }
        assert!(!Command::Reread.changes_the_machine());
        assert!(Command::Networking(true).changes_the_machine());
    }

    #[test]
    fn a_refusal_is_one_sentence_about_what_the_person_asked_for() {
        let denied = Error::Remote {
            name: "org.freedesktop.DBus.Error.AccessDenied".to_owned(),
            text: "insufficient privileges".to_owned(),
        };
        assert_eq!(
            refusal(&denied, "join that network"),
            "This session is not allowed to change networking."
        );
    }

    #[test]
    fn the_managers_own_words_are_used_when_they_are_the_clearest_thing_there_is() {
        let unavailable = Error::Remote {
            name: "org.freedesktop.NetworkManager.ConnectionNotAvailable".to_owned(),
            text: "Connection 'Kitchen' is not available on wlp2s0".to_owned(),
        };
        assert_eq!(
            refusal(&unavailable, "connect that"),
            "Could not connect that. Connection 'Kitchen' is not available on wlp2s0"
        );
    }

    #[test]
    fn a_refusal_with_nothing_in_it_still_says_something() {
        let silent = Error::Remote {
            name: "org.example.Whatever".to_owned(),
            text: "   ".to_owned(),
        };
        let said = refusal(&silent, "look for networks");
        assert_eq!(
            said,
            "Could not look for networks. The machine gave no reason."
        );
        assert!(
            !said.contains("org.example"),
            "a name from the wire is not something to read"
        );
    }

    #[test]
    fn a_bus_that_is_not_there_is_said_as_a_missing_network_manager() {
        let gone = Error::Remote {
            name: "org.freedesktop.DBus.Error.ServiceUnknown".to_owned(),
            text: String::new(),
        };
        assert_eq!(
            refusal(&gone, "connect that"),
            "NetworkManager is not running."
        );
        let broken = Error::Transport("cannot reach the system message bus".to_owned());
        assert_eq!(
            refusal(&broken, "connect that"),
            "Could not connect that. cannot reach the system message bus"
        );
    }
}

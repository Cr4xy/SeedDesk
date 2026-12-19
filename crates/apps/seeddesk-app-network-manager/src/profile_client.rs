//! IP saves omit secrets and preserve credential flags; NM 1.44+ update_auth_cb merges existing
//! secrets.
use super::{
    client::Client,
    configuration::{
        self as config, ActiveConnection, ActiveIdentity, Draft, Event, Failure, Inventory,
        ProfileEntry, ProfileIdentity, Snapshot,
    },
    dbus_util::{self, SETTINGS_INTERFACE, SETTINGS_PATH},
    nm,
};
use seeddesk_app_services::dbus::{Error, Message, Value};
/// Only non-secret GetSettings results, tied to one daemon and nonzero version.
#[derive(Clone, PartialEq)]
pub(super) struct CachedProfile {
    pub owner: String,
    pub version: u64,
    pub settings: Value,
}
pub const SAVE_FLAGS: u32 = 1 | 0x40; // to-disk | no-reapply; preserve autoconnect.
pub const CREATE_FLAGS: u32 = 1; // builders explicitly choose autoconnect policy.
#[derive(Clone, PartialEq)]
pub enum Command {
    Load {
        token: u64,
        profile: ProfileIdentity,
    },
    Create {
        token: u64,
        owner: String,
        settings: Value,
    },
    Save {
        token: u64,
        snapshot: Box<Snapshot>,
        draft: Box<Draft>,
    },
    Delete {
        token: u64,
        snapshot: Box<Snapshot>,
    },
    Activate {
        token: u64,
        profile: ProfileIdentity,
        device: String,
        specific_object: String,
    },
    Deactivate {
        token: u64,
        active: ActiveIdentity,
    },
}
impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProfileCommand")
            .field("token", &self.token())
            .field("operation", &self.operation())
            .finish_non_exhaustive()
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Operation {
    Load,
    Create,
    Save,
    Delete,
    Activate,
    Deactivate,
}
impl Command {
    pub const fn token(&self) -> u64 {
        match self {
            Self::Load { token, .. }
            | Self::Create { token, .. }
            | Self::Save { token, .. }
            | Self::Delete { token, .. }
            | Self::Activate { token, .. }
            | Self::Deactivate { token, .. } => *token,
        }
    }
    pub const fn operation(&self) -> Operation {
        match self {
            Self::Load { .. } => Operation::Load,
            Self::Create { .. } => Operation::Create,
            Self::Save { .. } => Operation::Save,
            Self::Delete { .. } => Operation::Delete,
            Self::Activate { .. } => Operation::Activate,
            Self::Deactivate { .. } => Operation::Deactivate,
        }
    }
    pub const fn attempt(&self) -> &'static str {
        match self.operation() {
            Operation::Load => "read that profile",
            Operation::Create => "create that profile",
            Operation::Save => "save that profile",
            Operation::Delete => "delete that profile",
            Operation::Activate => "activate that profile",
            Operation::Deactivate => "stop that connection",
        }
    }
    pub fn failed(&self, error: Failure) -> Event {
        let token = self.token();
        match self.operation() {
            Operation::Load => Event::Loaded {
                token,
                result: Err(error),
            },
            Operation::Create => Event::Created {
                token,
                result: Err(error),
            },
            Operation::Save => Event::Saved {
                token,
                result: Err(error),
            },
            Operation::Delete => Event::Deleted {
                token,
                result: Err(error),
            },
            Operation::Activate => Event::ActivationRequested {
                token,
                result: Err(error),
            },
            Operation::Deactivate => Event::DeactivationRequested {
                token,
                result: Err(error),
            },
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct SaveReceipt {
    pub identity: ProfileIdentity,
    pub snapshot: Option<Snapshot>,
}
/// Strictly parse the capability rather than assuming old managers ignore version-id.
pub fn supports_editing(version: &str) -> bool {
    let mut v = version.split('.');
    let Some(major) = v.next().and_then(|n| n.parse::<u32>().ok()) else {
        return false;
    };
    let Some(minor) = v.next().and_then(|n| n.parse::<u32>().ok()) else {
        return false;
    };
    major > 1 || major == 1 && minor >= 44
}
pub(super) fn remote_failure(e: Error, mutation: bool) -> Failure {
    match e {
        Error::Remote { name, .. } if name.ends_with("VersionIdMismatch") => Failure::Changed,
        Error::Remote { name, .. } if dbus_util::is_permission_denied(&name) => Failure::Permission,
        Error::Remote { name, .. } if dbus_util::is_service_absent(&name) => Failure::Unavailable,
        Error::Transport(_) => {
            if mutation {
                Failure::Uncertain
            } else {
                Failure::Unavailable
            }
        }
        Error::Protocol(_) => {
            if mutation {
                Failure::Uncertain
            } else {
                Failure::InvalidProfile
            }
        }
        _ => Failure::Refused,
    }
}
fn path_valid(s: &str) -> bool {
    s.starts_with('/')
        && s.len() > 1
        && s.split('/')
            .skip(1)
            .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
}
fn reply_valid_path(reply: &Message) -> Result<String, Failure> {
    reply
        .body
        .first()
        .and_then(Value::as_str)
        .filter(|p| path_valid(p))
        .map(str::to_owned)
        .ok_or(Failure::Uncertain)
}
impl Client {
    fn profile_call(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
        mutation: bool,
    ) -> Result<Message, Failure> {
        self.nm_call(path, interface, member, body)
            .map_err(|e| remote_failure(e, mutation))
    }
    fn pin_profile_owner(&mut self, expected: &str) -> Result<String, Failure> {
        self.pinned_owner = None;
        let owner = self
            .network_manager_owner()
            .map_err(|e| remote_failure(e, false))?;
        if expected != owner || !owner.starts_with(':') {
            return Err(Failure::Changed);
        }
        Ok(owner)
    }
    fn profile_property(
        &mut self,
        path: &str,
        interface: &str,
        name: &str,
    ) -> Result<Value, Failure> {
        self.call(dbus_util::get_prop_msg(nm::SERVICE, path, interface, name))
            .map_err(|e| remote_failure(e, false))?
            .body
            .into_iter()
            .next()
            .ok_or(Failure::InvalidProfile)
    }
    fn profile_version(&mut self, path: &str) -> Result<u64, Failure> {
        let value = self
            .profile_property(path, nm::CONNECTION_INTERFACE, "VersionId")
            .map_err(|e| {
                if matches!(e, Failure::Refused) {
                    Failure::UnsupportedVersion
                } else {
                    e
                }
            })?;
        match config::unvariant(&value) {
            Value::U64(n) if *n != 0 => Ok(*n),
            _ => Err(Failure::UnsupportedVersion),
        }
    }
    fn require_profile_versions(&mut self) -> Result<(), Failure> {
        let version = self.profile_property(nm::MANAGER_PATH, nm::MANAGER_INTERFACE, "Version")?;
        if !version.as_str().is_some_and(supports_editing) {
            return Err(Failure::UnsupportedVersion);
        }
        Ok(())
    }
    fn profile_settings(&mut self, path: &str) -> Result<Value, Failure> {
        if !path_valid(path) {
            return Err(Failure::InvalidProfile);
        }
        let reply = self.profile_call(path, nm::CONNECTION_INTERFACE, "GetSettings", vec![], false);
        if reply.is_err() {
            self.profile_cache.remove(path);
        }
        let s = reply?
            .body
            .into_iter()
            .next()
            .ok_or(Failure::InvalidProfile)?;
        config::validate_settings(&s).map_err(|_| Failure::InvalidProfile)?;
        Ok(s)
    }
    fn check_profile(&mut self, p: &ProfileIdentity) -> Result<Value, Failure> {
        if self.pinned_owner.as_deref() != Some(&p.owner) || !path_valid(&p.path) {
            return Err(Failure::Changed);
        }
        let s = self.profile_settings(&p.path)?;
        if dbus_util::section_text(&s, "connection", "uuid") != p.uuid {
            return Err(Failure::Changed);
        }
        Ok(s)
    }
    fn load_profile(&mut self, p: &ProfileIdentity) -> Result<Snapshot, Failure> {
        self.require_profile_versions()?;
        let version = self.profile_version(&p.path)?;
        let settings = self.check_profile(p)?;
        if self.profile_version(&p.path)? != version {
            return Err(Failure::Changed);
        }
        Ok(Snapshot {
            identity: p.clone(),
            version,
            settings,
        })
    }
    fn load_matching_snapshot(&mut self, expected: &Snapshot) -> Result<Snapshot, Failure> {
        let current = self.load_profile(&expected.identity)?;
        if current.version != expected.version || current.settings != expected.settings {
            return Err(Failure::Changed);
        }
        Ok(current)
    }
    pub fn carry_profile(&mut self, command: &Command) -> Event {
        let token = command.token();
        let owner = match command {
            Command::Load { profile, .. } | Command::Activate { profile, .. } => &profile.owner,
            Command::Create { owner, .. } => owner,
            Command::Save { snapshot, .. } | Command::Delete { snapshot, .. } => {
                &snapshot.identity.owner
            }
            Command::Deactivate { active, .. } => &active.owner,
        };
        let pinned = match self.pin_profile_owner(owner) {
            Ok(owner) => owner,
            Err(e) => return command.failed(e),
        };
        self.with_pinned_owner(Some(pinned), |client| match command {
            Command::Load { profile, .. } => Event::Loaded {
                token,
                result: client.load_profile(profile),
            },
            Command::Create {
                owner, settings, ..
            } => Event::Created {
                token,
                result: client.create_profile(owner, settings),
            },
            Command::Save {
                snapshot, draft, ..
            } => Event::Saved {
                token,
                result: client.save_profile(snapshot, draft),
            },
            Command::Delete { snapshot, .. } => Event::Deleted {
                token,
                result: client.delete_profile(snapshot),
            },
            Command::Activate {
                profile,
                device,
                specific_object,
                ..
            } => Event::ActivationRequested {
                token,
                result: client.activate_profile(profile, device, specific_object),
            },
            Command::Deactivate { active, .. } => Event::DeactivationRequested {
                token,
                result: client.deactivate_profile(active),
            },
        })
    }
    fn create_profile(
        &mut self,
        owner: &str,
        settings: &Value,
    ) -> Result<ProfileIdentity, Failure> {
        let uuid = config::validate_settings(settings).map_err(Failure::Validation)?;
        let reply = self.profile_call(
            SETTINGS_PATH,
            SETTINGS_INTERFACE,
            "AddConnection2",
            vec![
                settings.clone(),
                Value::U32(CREATE_FLAGS),
                Value::empty_options(),
            ],
            true,
        )?;
        let path = reply_valid_path(&reply)?;
        // Publish this receipt immediately: no post-write read can turn a created profile into a retryable failure.
        Ok(ProfileIdentity {
            owner: owner.into(),
            path,
            uuid,
        })
    }
    fn save_profile(&mut self, snapshot: &Snapshot, draft: &Draft) -> Result<SaveReceipt, Failure> {
        let current = self.load_matching_snapshot(snapshot)?;
        let settings = draft.patched(&current).map_err(Failure::Validation)?;
        self.nm_update2(
            &current.identity.path,
            settings,
            SAVE_FLAGS,
            current.version,
        )
        .map_err(|e| remote_failure(e, true))?;
        // A successful save remains successful if the subsequent read is unavailable. Another edit requires reload.
        let refreshed = self.load_profile(&current.identity).ok();
        Ok(SaveReceipt {
            identity: current.identity,
            snapshot: refreshed,
        })
    }
    fn delete_profile(&mut self, snapshot: &Snapshot) -> Result<ProfileIdentity, Failure> {
        self.load_matching_snapshot(snapshot)?;
        self.profile_call(
            &snapshot.identity.path,
            nm::CONNECTION_INTERFACE,
            "Delete",
            vec![],
            true,
        )?;
        Ok(snapshot.identity.clone())
    }
    fn activate_profile(
        &mut self,
        profile: &ProfileIdentity,
        device: &str,
        specific_object: &str,
    ) -> Result<ActiveIdentity, Failure> {
        if device != "/" && !path_valid(device)
            || specific_object != "/" && !path_valid(specific_object)
        {
            return Err(Failure::InvalidProfile);
        }
        let settings = self.check_profile(profile)?;
        if settings.entry("802-1x").is_some() {
            self.prepare_agent(&profile.path, &settings, Default::default())
                .map_err(|e| remote_failure(e, false))?;
        }
        let reply = self
            .nm_activate(&profile.path, device, specific_object)
            .map_err(|e| remote_failure(e, true))?;
        let path = reply_valid_path(&reply)?;
        Ok(ActiveIdentity {
            owner: profile.owner.clone(),
            path,
            uuid: profile.uuid.clone(),
            profile_path: profile.path.clone(),
        })
    }
    fn deactivate_profile(&mut self, active: &ActiveIdentity) -> Result<ActiveIdentity, Failure> {
        let reply = self
            .call(dbus_util::managed_objects_msg(
                nm::SERVICE,
                nm::OBJECT_MANAGER_PATH,
            ))
            .map_err(|e| remote_failure(e, false))?;
        let objects = nm::Objects::from_reply(&reply);
        if !active_inventory(&objects, &active.owner)?
            .iter()
            .any(|a| a.identity == *active)
        {
            return Err(Failure::Changed);
        }
        self.nm_deactivate(nm::SERVICE, &active.path)
            .map_err(|e| remote_failure(e, true))?;
        Ok(active.clone())
    }
    pub(super) fn describe_configuration(&mut self, objects: &nm::Objects, owner: &str) {
        let result = self.pin_profile_owner(owner).and_then(|pinned| {
            self.with_pinned_owner(Some(pinned), |client| {
                client.profile_inventory(objects, owner, false)
            })
        });
        self.configuration_events.push(Event::Inventory(result));
    }
    pub fn configuration_inventory(&mut self) -> Result<Inventory, Failure> {
        self.pinned_owner = None;
        let owner = self
            .network_manager_owner()
            .map_err(|e| remote_failure(e, false))?;
        self.with_pinned_owner(Some(owner.clone()), |client| {
            let reply = client
                .call(dbus_util::managed_objects_msg(
                    nm::SERVICE,
                    nm::OBJECT_MANAGER_PATH,
                ))
                .map_err(|e| remote_failure(e, false))?;
            client.profile_inventory(&nm::Objects::from_reply(&reply), &owner, true)
        })
    }
    fn profile_inventory(
        &mut self,
        objects: &nm::Objects,
        owner: &str,
        force_fresh: bool,
    ) -> Result<Inventory, Failure> {
        let reply = self.profile_call(
            SETTINGS_PATH,
            SETTINGS_INTERFACE,
            "ListConnections",
            vec![],
            false,
        )?;
        let mut paths = reply
            .body
            .first()
            .and_then(Value::as_items)
            .ok_or(Failure::InvalidProfile)?
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|s| path_valid(s))
                    .map(str::to_owned)
                    .ok_or(Failure::InvalidProfile)
            })
            .collect::<Result<Vec<_>, _>>()?;
        paths.extend(
            objects
                .all_with(nm::CONNECTION_INTERFACE)
                .map(|(p, _)| p.to_owned()),
        );
        paths.sort();
        paths.dedup();
        self.profile_cache
            .retain(|path, c| paths.contains(path) && c.owner == owner);
        let mut profiles = vec![];
        for path in paths {
            let version = objects
                .properties(&path, nm::CONNECTION_INTERFACE)
                .and_then(|p| p.entry("VersionId"))
                .and_then(Value::as_u64)
                .filter(|v| *v != 0);
            let mut entry = ProfileEntry {
                owner: owner.into(),
                path: path.clone(),
                uuid: None,
                name: None,
                kind: None,
                vpn_service_type: None,
                version,
                unreadable: None,
            };
            let cached = (!force_fresh)
                .then(|| self.profile_cache.get(&path))
                .flatten()
                .filter(|c| c.owner == owner && version == Some(c.version))
                .map(|c| c.settings.clone());
            let result = cached
                .map(Ok)
                .unwrap_or_else(|| self.profile_settings(&path));
            match result {
                Ok(s) => {
                    if let Some(version) = version {
                        self.profile_cache.insert(
                            path.clone(),
                            CachedProfile {
                                owner: owner.into(),
                                version,
                                settings: s.clone(),
                            },
                        );
                    }
                    let c = s.entry("connection").unwrap();
                    entry.uuid = Some(nm::text(c, "uuid"));
                    entry.name = Some(nm::text(c, "id"));
                    entry.kind = Some(nm::text(c, "type"));
                    entry.vpn_service_type = s.entry("vpn").map(|v| nm::text(v, "service-type"));
                }
                Err(e) => {
                    self.profile_cache.remove(&path);
                    entry.unreadable = Some(e);
                }
            }
            profiles.push(entry);
        }
        let editing_supported = objects
            .properties(nm::MANAGER_PATH, nm::MANAGER_INTERFACE)
            .and_then(|p| p.entry("Version"))
            .and_then(Value::as_str)
            .is_some_and(supports_editing);
        Ok(Inventory {
            owner: owner.into(),
            editing_supported,
            profiles,
            active: active_inventory(objects, owner)?,
        })
    }
    pub fn take_configuration_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.configuration_events)
    }
}
/// Independent of devices: VPNs, virtual links and multiple activations all remain visible.
pub fn active_inventory(
    objects: &nm::Objects,
    owner: &str,
) -> Result<Vec<ActiveConnection>, Failure> {
    let mut paths = objects
        .all_with(nm::ACTIVE_INTERFACE)
        .map(|(p, _)| p.to_owned())
        .collect::<Vec<_>>();
    if let Some(manager) = objects.properties(nm::MANAGER_PATH, nm::MANAGER_INTERFACE) {
        paths.extend(nm::paths(manager, "ActiveConnections"));
    }
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .map(|path| {
            let p = objects
                .properties(&path, nm::ACTIVE_INTERFACE)
                .ok_or(Failure::InvalidProfile)?;
            let uuid = nm::text(p, "Uuid");
            let profile_path = nm::object(p, "Connection").ok_or(Failure::InvalidProfile)?;
            if uuid.is_empty() {
                return Err(Failure::InvalidProfile);
            }
            Ok(ActiveConnection {
                identity: ActiveIdentity {
                    owner: owner.into(),
                    path,
                    uuid,
                    profile_path,
                },
                name: nm::text(p, "Id"),
                kind: nm::text(p, "Type"),
                state: nm::number(p, "State") as u32,
                devices: nm::paths(p, "Devices"),
            })
        })
        .collect()
}

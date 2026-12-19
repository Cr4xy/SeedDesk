//! Deliberate NM persistent-PSK reads with before/after identity validation.
use super::{
    client::Client,
    dbus_util,
    nm::{self, Objects},
    radio_client,
    sharing::{self, Action, Candidate, Details, Failure, Outcome, Target},
};
use seeddesk_app_services::dbus::{Error, Message, Value};
use std::time::Instant;

fn failure(error: Error) -> Failure {
    match error {
        Error::Remote { name, mut text } => {
            // A service error is not logged or retained; it may include private data.
            sharing::wipe_text(&mut text);
            if dbus_util::is_permission_denied(&name) {
                Failure::Denied
            } else if name.ends_with("NoSecrets") || name.ends_with("InvalidSetting") {
                Failure::Missing
            } else if name.ends_with("UserCanceled")
                || name.ends_with("Cancelled")
                || name.ends_with("Canceled")
            {
                Failure::Cancelled
            } else {
                Failure::Unavailable
            }
        }
        Error::Transport(mut text) | Error::Protocol(mut text) => {
            sharing::wipe_text(&mut text);
            Failure::Unavailable
        }
    }
}
fn owner(
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
    expected: &str,
) -> Result<(), Failure> {
    let owner = radio_client::owner(call, nm::SERVICE).map_err(|_| Failure::Unavailable)?;
    if owner == expected {
        Ok(())
    } else {
        Err(Failure::Changed)
    }
}
fn objects(
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
    target: &Target,
) -> Result<Objects, Failure> {
    owner(call, &target.owner)?;
    radio_client::objects(call, &target.owner, nm::OBJECT_MANAGER_PATH)
        .map_err(|_| Failure::Unavailable)
}

fn active_profile<'a>(
    objects: &'a Objects,
    target: &Target,
) -> Result<(&'a Value, &'a Value, String), Failure> {
    let device = objects
        .properties(&target.device, nm::DEVICE_INTERFACE)
        .ok_or(Failure::Changed)?;
    if nm::number(device, "State") != 100 {
        return Err(Failure::NotConnected);
    }
    if nm::number(device, "DeviceType") != 2
        || nm::text(device, "Interface") != target.interface
        || nm::object(device, "ActiveConnection").as_deref() != Some(&target.active)
    {
        return Err(Failure::Changed);
    }
    let wireless = objects
        .properties(&target.device, nm::WIRELESS_INTERFACE)
        .ok_or(Failure::Changed)?;
    let mut address = nm::text(device, "HwAddress");
    if address.is_empty() {
        address = nm::text(wireless, "HwAddress");
    }
    if target.hardware_address.is_empty()
        || address != target.hardware_address
        || nm::object(wireless, "ActiveAccessPoint").as_deref() != Some(&target.access_point)
    {
        return Err(Failure::Changed);
    }
    let active = objects
        .properties(&target.active, nm::ACTIVE_INTERFACE)
        .ok_or(Failure::Changed)?;
    if nm::number(active, "State") != 2
        || nm::text(active, "Type") != "802-11-wireless"
        || !nm::paths(active, "Devices").contains(&target.device)
    {
        return Err(Failure::NotConnected);
    }
    let profile = nm::object(active, "Connection").ok_or(Failure::Changed)?;
    Ok((device, active, profile))
}

fn candidate(objects: &Objects, target: &Target, settings: &Value) -> Result<Candidate, Failure> {
    let (device, active, profile) = active_profile(objects, target)?;
    let device_udi = nm::text(device, "Udi");
    if device_udi.is_empty() {
        return Err(Failure::Changed);
    }
    let profile_properties = objects
        .properties(&profile, nm::CONNECTION_INTERFACE)
        .ok_or(Failure::Changed)?;
    let version = nm::number(profile_properties, "VersionId");
    if version == 0 {
        return Err(Failure::VersionUnavailable);
    }
    if nm::flag(profile_properties, "Unsaved") != Some(false)
        || nm::number(profile_properties, "Flags") & 3 != 0
    {
        return Err(Failure::NotPersistent);
    }
    let ap = objects
        .properties(&target.access_point, nm::ACCESS_POINT_INTERFACE)
        .ok_or(Failure::Changed)?;
    let access_point_address = nm::text(ap, "HwAddress");
    if access_point_address.is_empty() || nm::bytes(ap, "Ssid") != target.ssid {
        return Err(Failure::Changed);
    }
    if nm::number(ap, "Flags") & 1 == 0
        || nm::number(ap, "RsnFlags") & 0x100 == 0
        || nm::security_of(
            nm::number(ap, "Flags"),
            nm::number(ap, "WpaFlags"),
            nm::number(ap, "RsnFlags"),
        ) != super::model::Security::Wpa2
    {
        return Err(Failure::Unsupported);
    }
    let ssid = sharing::simple_ssid(&target.ssid)
        .ok_or(Failure::Unsupported)?
        .to_owned();
    let connection = settings.entry("connection").ok_or(Failure::Unsupported)?;
    let wifi = settings
        .entry("802-11-wireless")
        .ok_or(Failure::Unsupported)?;
    let security = settings
        .entry("802-11-wireless-security")
        .ok_or(Failure::Unsupported)?;
    if nm::text(connection, "type") != "802-11-wireless"
        || settings.entry("802-1x").is_some()
        || nm::text(security, "key-mgmt") != "wpa-psk"
        || nm::flag(wifi, "hidden") == Some(true)
        || !matches!(nm::text(wifi, "mode").as_str(), "" | "infrastructure")
    {
        return Err(Failure::Unsupported);
    }
    if nm::bytes(wifi, "ssid") != target.ssid {
        return Err(Failure::Changed);
    }
    let protocols = nm::strings(security, "proto");
    if !protocols.is_empty() && protocols != ["rsn"] {
        return Err(Failure::Unsupported);
    }
    let flags = match security.entry("psk-flags") {
        None => 0,
        Some(value) => value.as_u64().ok_or(Failure::Unsupported)?,
    };
    match flags {
        0 => {}
        flags if flags & 1 != 0 => return Err(Failure::AgentOwned),
        _ => return Err(Failure::NotPersistent),
    }
    let uuid = nm::text(connection, "uuid");
    if uuid.is_empty() || uuid != nm::text(active, "Uuid") {
        return Err(Failure::Changed);
    }
    Ok(Candidate {
        target: target.clone(),
        device_udi,
        access_point_address,
        profile,
        uuid,
        version,
        ssid,
    })
}

fn prepare(
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
    target: &Target,
) -> Result<Candidate, Failure> {
    let before = objects(call, target)?;
    let (_, _, profile) = active_profile(&before, target)?;
    let reply = call(Message::call(
        &target.owner,
        &profile,
        nm::CONNECTION_INTERFACE,
        "GetSettings",
        vec![],
    ))
    .map_err(failure)?;
    let settings = reply.body.first().ok_or(Failure::Unsupported)?;
    let selected = candidate(&before, target, settings)?;
    // A profile update between GetManagedObjects and GetSettings cannot attach
    // new metadata to the version the person selected.
    let after = objects(call, target)?;
    if candidate(&after, target, settings)? != selected {
        return Err(Failure::Changed);
    }
    owner(call, &target.owner)?;
    Ok(selected)
}

/// Wipe the decoded string values we own. NM's PSK is a D-Bus string. The
/// transport, allocator, swap and rendering copies are outside this guarantee.
struct SecretReply(Message);
impl Drop for SecretReply {
    fn drop(&mut self) {
        fn wipe(value: &mut Value) {
            match value {
                Value::Str(s) | Value::ObjectPath(s) | Value::Signature(s) => sharing::wipe_text(s),
                Value::Array { items, .. } | Value::Struct(items) => {
                    for item in items {
                        wipe(item);
                    }
                }
                Value::DictEntry(key, value) => {
                    wipe(key);
                    wipe(value);
                }
                Value::Variant(value) => wipe(value),
                _ => {}
            }
        }
        for value in &mut self.0.body {
            wipe(value);
        }
    }
}

/// The only GetSecrets call in this path lives under Action::Reveal. A synthetic
/// provider can drive every outcome without opening a bus or touching credentials.
pub fn perform(
    action: &Action,
    mut call: impl FnMut(Message) -> Result<Message, Error>,
    now: Instant,
    mut retain: impl FnMut(sharing::Secret) -> Result<(), Failure>,
) -> Result<Outcome, Failure> {
    let cancel = action.cancellation();
    if cancel.cancelled() {
        return Err(Failure::Cancelled);
    }
    match action {
        Action::Prepare { target, .. } => {
            let candidate = prepare(&mut call, target)?;
            if cancel.cancelled() {
                return Err(Failure::Cancelled);
            }
            Ok(Outcome::Ready(candidate))
        }
        Action::Reveal {
            candidate: selected,
            ..
        } => {
            if prepare(&mut call, &selected.target)? != *selected {
                return Err(Failure::Changed);
            }
            if cancel.cancelled() {
                return Err(Failure::Cancelled);
            }
            let reply = SecretReply(
                call(Message::call(
                    &selected.target.owner,
                    &selected.profile,
                    nm::CONNECTION_INTERFACE,
                    "GetSecrets",
                    vec![Value::Str("802-11-wireless-security".into())],
                ))
                .map_err(failure)?,
            );
            if cancel.cancelled() {
                return Err(Failure::Cancelled);
            }
            let text = reply
                .0
                .body
                .first()
                .and_then(|v| v.entry("802-11-wireless-security"))
                .and_then(|v| v.entry("psk"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or(Failure::Missing)?
                .to_owned();
            let secret = sharing::Secret::new(text, now)?;
            drop(reply);
            struct RevokeOnDrop(Option<sharing::Secret>);
            impl Drop for RevokeOnDrop {
                fn drop(&mut self) {
                    if let Some(secret) = self.0.take() {
                        secret.revoke();
                    }
                }
            }
            let mut guard = RevokeOnDrop(Some(secret));
            retain(guard.0.as_ref().unwrap().clone())?;
            // Never reveal a replacement profile/device/service, even if it reused
            // the same paths. No secret travels on a late/failed/cancelled result.
            let verified = prepare(&mut call, &selected.target);
            if cancel.cancelled() {
                return Err(Failure::Cancelled);
            }
            if verified? != *selected {
                return Err(Failure::Changed);
            }
            Ok(Outcome::Revealed(Details {
                candidate: selected.clone(),
                secret: guard.0.take().unwrap(),
            }))
        }
    }
}

impl Client {
    pub fn sharing(&mut self, action: &Action) -> Result<Outcome, Failure> {
        let mut leases = std::mem::take(&mut self.sharing_leases);
        let outcome = perform(
            action,
            |request| self.call(request),
            Instant::now(),
            |secret| leases.retain(secret),
        );
        self.sharing_leases = leases;
        if let Ok(Outcome::Revealed(details)) = &outcome {
            if !details.secret.is_live(Instant::now()) {
                return Err(Failure::Expired);
            }
        }
        outcome
    }
}

//! NetworkManager and BlueZ radio properties, addressed to exact service owners.
use super::{
    client::Client,
    dbus_util,
    nm::{self, Objects},
    radio::{self, Failure, Identity, Kind, Radio, Snapshot},
};
use seeddesk_app_bluetooth::bluez;
use seeddesk_app_services::dbus::{Error, Message, Value};

pub(super) fn owner(
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
    service: &str,
) -> Result<String, Failure> {
    let reply = call(dbus_util::name_owner_msg(service)).map_err(|_| Failure::Unavailable)?;
    dbus_util::reply_unique_owner(&reply).ok_or(Failure::Unknown)
}
pub(super) fn objects(
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
    owner: &str,
    path: &str,
) -> Result<Objects, Failure> {
    let reply =
        call(dbus_util::managed_objects_msg(owner, path)).map_err(|_| Failure::Unavailable)?;
    if reply.body.first().and_then(Value::as_items).is_none() {
        return Err(Failure::Unknown);
    }
    Ok(Objects::from_reply(&reply))
}
fn bracketed(
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
    service: &str,
    path: &str,
) -> Result<(String, Objects), Failure> {
    let service_owner = owner(call, service)?;
    let objs = objects(call, &service_owner, path)?;
    // Revalidate the well-known name as well as addressing its unique owner.
    if owner(call, service)? != service_owner {
        return Err(Failure::Changed);
    }
    Ok((service_owner, objs))
}

pub fn from_nm_objects(objects: &Objects, owner: &str) -> Snapshot {
    let mut snapshot = Snapshot::default();
    let Some(manager) = objects.properties(nm::MANAGER_PATH, nm::MANAGER_INTERFACE) else {
        snapshot.issues.push((Kind::Wifi, Failure::Unknown));
        snapshot.issues.push((Kind::Wwan, Failure::Unknown));
        return snapshot;
    };
    for (kind, number, property, hardware) in [
        (Kind::Wifi, 2, "WirelessEnabled", "WirelessHardwareEnabled"),
        (Kind::Wwan, 8, "WwanEnabled", "WwanHardwareEnabled"),
    ] {
        let devices: Vec<_> = objects
            .all_with(nm::DEVICE_INTERFACE)
            .filter(|(_, props)| nm::number(props, "DeviceType") == number)
            .map(|(path, props)| {
                (
                    path.to_owned(),
                    format!(
                        "{}|{}|{}",
                        nm::text(props, "Udi"),
                        nm::text(props, "Interface"),
                        nm::text(props, "HwAddress")
                    ),
                )
            })
            .collect();
        if devices.is_empty() {
            continue;
        }
        let enabled = nm::flag(manager, property);
        let identity_known =
            !owner.is_empty() && devices.iter().all(|(_, id)| !id.starts_with('|'));
        snapshot.radios.push(Radio {
            identity: Identity {
                owner: owner.into(),
                kind,
                path: nm::MANAGER_PATH.into(),
                devices,
            },
            enabled: if identity_known { enabled } else { None },
            hardware_enabled: nm::flag(manager, hardware),
        });
    }
    snapshot
}

pub fn append_bluetooth(
    snapshot: &mut Snapshot,
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
) {
    match bracketed(call, bluez::SERVICE, "/") {
        Ok((service_owner, objects)) => {
            snapshot
                .radios
                .extend(
                    objects
                        .all_with(bluez::ADAPTER_INTERFACE)
                        .map(|(path, props)| {
                            let address = nm::text(props, "Address");
                            Radio {
                                identity: Identity {
                                    owner: service_owner.clone(),
                                    kind: Kind::Bluetooth,
                                    path: path.into(),
                                    devices: vec![(path.into(), address.clone())],
                                },
                                enabled: (!address.is_empty())
                                    .then(|| nm::flag(props, "Powered"))
                                    .flatten(),
                                // BlueZ reports rfkill as a refusal; it does not publish an rfkill property.
                                hardware_enabled: None,
                            }
                        }),
                )
        }
        Err(failure) => snapshot.issues.push((Kind::Bluetooth, failure)),
    }
}

pub fn snapshot(call: &mut impl FnMut(Message) -> Result<Message, Error>) -> Snapshot {
    let mut snapshot = match bracketed(call, nm::SERVICE, nm::OBJECT_MANAGER_PATH) {
        Ok((service_owner, objects)) => from_nm_objects(&objects, &service_owner),
        Err(failure) => Snapshot {
            radios: vec![],
            issues: vec![(Kind::Wifi, failure), (Kind::Wwan, failure)],
        },
    };
    append_bluetooth(&mut snapshot, call);
    snapshot
}

pub struct Bus<F>(pub F);
impl<F: FnMut(Message) -> Result<Message, Error>> radio::Provider for Bus<F> {
    fn snapshot(&mut self) -> Snapshot {
        snapshot(&mut self.0)
    }
    fn set(&mut self, identity: &Identity, enabled: bool) -> Result<(), Failure> {
        // A fresh inventory prevents a queued action from writing to a replacement
        // adapter, a new manager owner, or an NM aggregate with different members.
        let current = self.snapshot();
        let radio = current
            .radios
            .iter()
            .find(|r| &r.identity == identity)
            .ok_or(Failure::Changed)?;
        if radio.enabled.is_none() {
            return Err(Failure::Unknown);
        }
        if enabled && radio.hardware_enabled == Some(false) {
            return Err(Failure::Blocked);
        }
        let (interface, property) = match identity.kind {
            Kind::Wifi => (nm::MANAGER_INTERFACE, "WirelessEnabled"),
            Kind::Wwan => (nm::MANAGER_INTERFACE, "WwanEnabled"),
            Kind::Bluetooth => (bluez::ADAPTER_INTERFACE, "Powered"),
        };
        (self.0)(dbus_util::set_prop_msg(
            &identity.owner,
            &identity.path,
            interface,
            property,
            Value::Bool(enabled),
        ))
        .map_err(|error| match error {
            Error::Remote { name, .. } if name.ends_with("Blocked") => Failure::Blocked,
            Error::Remote { .. } => Failure::Refused,
            _ => Failure::Unavailable,
        })?;
        Ok(())
    }
}

impl Client {
    pub fn radios(&mut self, action: &radio::Action) -> radio::Outcome {
        radio::perform(&mut Bus(|request| self.call(request)), action)
    }
}

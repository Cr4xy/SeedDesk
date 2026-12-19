//! Installed ModemManager adapter. Only a deliberate form request calls this;
//! the normal network description and session watcher never read SIM state.

use std::collections::BTreeMap;
use std::time::Duration;

use seeddesk_app_services::dbus::{Error, Message, Value};

use super::client::Client;
use super::dbus_util;
use super::nm;
use super::sim::{
    self, Credentials, Failure, Lock, Outcome, Provider, Reply, Request, Snapshot, Target,
};

pub const SERVICE: &str = "org.freedesktop.ModemManager1";
pub const MODEM_INTERFACE: &str = "org.freedesktop.ModemManager1.Modem";
pub const SIM_INTERFACE: &str = "org.freedesktop.ModemManager1.Sim";
const MODEM_PREFIX: &str = "/org/freedesktop/ModemManager1/Modem/";
const SIM_PREFIX: &str = "/org/freedesktop/ModemManager1/SIM/";
const DEVICE_PREFIX: &str = "/org/freedesktop/NetworkManager/Devices/";
const CALL_TIMEOUT: Duration = Duration::from_secs(20);

impl Client {
    pub fn sim_read(&mut self, device: &str) -> Result<Snapshot, Failure> {
        read_with(device, &mut |request| self.sim_call(request))
    }

    /// Consume one queued request once. The host publishes the result under
    /// request.ticket and drops the command so its owned codes are wiped.
    pub fn sim_perform(&mut self, request: &Request) -> Outcome {
        sim::perform_request(&mut Installed(self), request)
    }

    fn sim_call(&mut self, request: Message) -> Result<Message, Error> {
        // Every provider request already names a unique owner, so the ordinary
        // network client's pinned-owner rewriting must not reinterpret it.
        self.connection
            .call_with_timeout(request, &mut self.agent, CALL_TIMEOUT)
    }
}

struct Installed<'a>(&'a mut Client);

impl Provider for Installed<'_> {
    fn read(&mut self, device: &str) -> Result<Snapshot, Failure> {
        self.0.sim_read(device)
    }

    fn send(&mut self, target: &Target, credentials: &Credentials) -> Reply {
        send_with(target, credentials, &mut |request| self.0.sim_call(request))
    }
}

/// Testable wire boundary: calls do not activate absent services. Resolve their
/// current owners first, then address only those unique bus names. Udi, not a
/// port name or a best-effort hardware label, maps NM to the exact MM modem.
pub(super) fn read_with(
    device: &str,
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
) -> Result<Snapshot, Failure> {
    if !dbus_util::numbered_path(device, DEVICE_PREFIX) {
        return Err(Failure::NotModem);
    }
    let network_owner = owner(nm::SERVICE, call)?;
    let modem = mapped_modem(&network_owner, device, call)?;
    let modem_owner = owner(SERVICE, call)?;
    let (sim, sim_identifier, modem_properties, sim_properties) =
        read_modem_and_sim(&modem_owner, &modem, None, call)?;
    let target = Target {
        network_owner,
        device: device.into(),
        modem_owner,
        modem,
        sim,
        sim_identifier,
    };
    let first = snapshot(target, &modem_properties, &sim_properties)?;

    // Bracket the read to reject slot switches, reprobes, and lock transitions across reads.
    // MM allocates a new SIM object path per SIM instance, and unique-owner addressing prevents
    // path reuse across service restarts.
    let (_, second_sim_id, second_modem, second_sim) = read_modem_and_sim(
        &first.target.modem_owner,
        &first.target.modem,
        Some(&first.target.sim),
        call,
    )?;
    if second_sim_id != first.target.sim_identifier
        || mapped_modem(&first.target.network_owner, device, call)? != first.target.modem
        || owner(nm::SERVICE, call)? != first.target.network_owner
        || owner(SERVICE, call)? != first.target.modem_owner
    {
        return Err(Failure::TargetChanged);
    }
    let second = snapshot(first.target.clone(), &second_modem, &second_sim)?;
    if first.lock != second.lock {
        return Err(Failure::LockChanged);
    }
    if first.retries != second.retries {
        return Err(Failure::RetriesChanged);
    }
    if first.active != second.active {
        return Err(Failure::TargetChanged);
    }
    Ok(second)
}

fn read_modem_and_sim(
    owner: &str,
    modem: &str,
    expected_sim: Option<&str>,
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
) -> Result<(String, Option<String>, Value, Value), Failure> {
    let modem_properties = properties(owner, modem, MODEM_INTERFACE, call)?;
    let sim = sim_path(&modem_properties)?;
    if expected_sim.is_some_and(|expected| expected != sim) {
        return Err(Failure::TargetChanged);
    }
    let sim_properties = properties(owner, &sim, SIM_INTERFACE, call)?;
    let sim_identifier = optional_text(&sim_properties, "SimIdentifier")?;
    Ok((sim, sim_identifier, modem_properties, sim_properties))
}

fn owner(
    service: &str,
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
) -> Result<String, Failure> {
    let reply =
        call(dbus_util::name_owner_msg(service)).map_err(|error| match error.remote_name() {
            Some(
                "org.freedesktop.DBus.Error.NameHasNoOwner"
                | "org.freedesktop.DBus.Error.ServiceUnknown",
            ) => {
                if service == SERVICE {
                    Failure::MissingModemManager
                } else {
                    Failure::MissingNetworkManager
                }
            }
            _ => failure(&error),
        })?;
    match reply.body.as_slice() {
        [Value::Str(owner)] if owner.starts_with(':') && owner.len() > 1 => Ok(owner.clone()),
        _ => Err(Failure::InvalidReply),
    }
}

fn properties(
    owner: &str,
    path: &str,
    interface: &str,
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
) -> Result<Value, Failure> {
    let reply =
        call(dbus_util::get_all_msg(owner, path, interface)).map_err(|error| failure(&error))?;
    // GetAll's exact a{sv} shape matters. Silently treating a malformed reply
    // as an empty dictionary would turn unknown facts into fabricated state.
    let [dict] = reply.body.as_slice() else {
        return Err(Failure::InvalidReply);
    };
    if !dbus_util::is_valid_dict(dict, "{sv}", |v| matches!(v, Value::Variant(_))) {
        return Err(Failure::InvalidReply);
    }
    Ok(reply
        .body
        .into_iter()
        .next()
        .expect("checked one dictionary"))
}

fn unvariant(value: &Value) -> &Value {
    match value {
        Value::Variant(value) => value,
        value => value,
    }
}

fn optional_text(properties: &Value, key: &str) -> Result<Option<String>, Failure> {
    match properties.entry(key).map(unvariant) {
        Some(Value::Str(text)) => Ok((!text.is_empty()).then(|| text.clone())),
        None => Ok(None),
        _ => Err(Failure::InvalidReply),
    }
}

fn mapped_modem(
    owner: &str,
    device: &str,
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
) -> Result<String, Failure> {
    let properties = properties(owner, device, nm::DEVICE_INTERFACE, call)?;
    if !matches!(
        properties.entry("DeviceType").map(unvariant),
        Some(Value::U32(8))
    ) {
        return Err(Failure::NotModem);
    }
    match properties.entry("Udi").map(unvariant) {
        Some(Value::Str(udi)) if dbus_util::numbered_path(udi, MODEM_PREFIX) => Ok(udi.clone()),
        _ => Err(Failure::NotModem),
    }
}

fn sim_path(properties: &Value) -> Result<String, Failure> {
    match properties.entry("Sim").map(unvariant) {
        Some(Value::ObjectPath(path)) if dbus_util::numbered_path(path, SIM_PREFIX) => {
            Ok(path.clone())
        }
        Some(Value::ObjectPath(path)) if path == "/" => Err(Failure::NoSim),
        None => Err(Failure::NoSim),
        _ => Err(Failure::InvalidReply),
    }
}

pub(super) fn snapshot(target: Target, modem: &Value, sim: &Value) -> Result<Snapshot, Failure> {
    let lock = match modem.entry("UnlockRequired").map(unvariant) {
        Some(Value::U32(code)) => Lock::from_code(*code),
        None => Lock::Unknown,
        _ => return Err(Failure::InvalidReply),
    };
    let active = match sim.entry("Active").map(unvariant) {
        Some(Value::Bool(active)) => Some(*active),
        None => None,
        _ => return Err(Failure::InvalidReply),
    };
    let mut retries = BTreeMap::new();
    if let Some(reported) = modem.entry("UnlockRetries") {
        let Value::Array { element, items } = unvariant(reported) else {
            return Err(Failure::InvalidReply);
        };
        if element != "{uu}" {
            return Err(Failure::InvalidReply);
        }
        for item in items {
            let Value::DictEntry(key, value) = item else {
                return Err(Failure::InvalidReply);
            };
            let (Value::U32(key), Value::U32(value)) = (key.as_ref(), value.as_ref()) else {
                return Err(Failure::InvalidReply);
            };
            if retries.insert(*key, *value).is_some() {
                return Err(Failure::InvalidReply);
            }
        }
    }
    Ok(Snapshot {
        target,
        lock,
        retries,
        active,
    })
}

pub(super) fn send_with(
    target: &Target,
    credentials: &Credentials,
    call: &mut impl FnMut(Message) -> Result<Message, Error>,
) -> Reply {
    // This addresses the exact MM incarnation and SIM object read immediately
    // before dispatch by perform; no well-known name can start a new daemon.
    let (method, body) = match credentials {
        Credentials::Pin(pin) => ("SendPin", vec![Value::Str(pin.as_str().into())]),
        Credentials::Puk { puk, new_pin, .. } => (
            "SendPuk",
            vec![
                Value::Str(puk.as_str().into()),
                Value::Str(new_pin.as_str().into()),
            ],
        ),
    };
    match call(Message::call(
        &target.modem_owner,
        &target.sim,
        SIM_INTERFACE,
        method,
        body,
    )) {
        Ok(reply) if reply.body.is_empty() => Reply::Accepted,
        Ok(_) => Reply::Uncertain,
        Err(error) => {
            let reason = failure(&error);
            if matches!(reason, Failure::Transport | Failure::InvalidReply) {
                Reply::Uncertain
            } else {
                Reply::Rejected(reason)
            }
        }
    }
}

/// Opaque service text is discarded, including for errors after sending codes.
pub(super) fn failure(error: &Error) -> Failure {
    match error {
        Error::Transport(_) | Error::Protocol(_) => Failure::Transport,
        Error::Remote { name, .. } => match name.as_str() {
            "org.freedesktop.DBus.Error.AccessDenied"
            | "org.freedesktop.ModemManager1.Error.Core.Unauthorized" => Failure::Denied,
            "org.freedesktop.DBus.Error.UnknownMethod"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.ModemManager1.Error.Core.Unsupported" => Failure::Unsupported,
            "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.ModemManager1.Error.Core.NotFound" => Failure::Unavailable,
            "org.freedesktop.DBus.Error.NoReply"
            | "org.freedesktop.DBus.Error.Timeout"
            | "org.freedesktop.DBus.Error.Disconnected"
            | "org.freedesktop.ModemManager1.Error.Core.Timeout"
            | "org.freedesktop.ModemManager1.Error.Core.Protocol"
            | "org.freedesktop.ModemManager1.Error.Serial.ResponseTimeout" => Failure::Transport,
            "org.freedesktop.ModemManager1.Error.MobileEquipment.IncorrectPassword" => {
                Failure::IncorrectCode
            }
            "org.freedesktop.ModemManager1.Error.MobileEquipment.SimPuk"
            | "org.freedesktop.ModemManager1.Error.MobileEquipment.SimPin" => Failure::LockChanged,
            _ => Failure::Refused,
        },
    }
}

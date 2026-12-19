//! Shared test-only fixtures and protocol value builders for `seeddesk-app-obex`.

use std::io;

use seeddesk_app_services::{
    dbus::Value,
    obex_protocol::{
        Destination, DeviceId, DirectoryId, IncomingOffer, ProviderId, RequestId, TransferId,
    },
};
use seeddesk_atomic_file::NewFile;

pub(crate) const fn req(owner: u64, serial: u64) -> RequestId {
    RequestId { owner, serial }
}

pub(crate) fn provider_id(bus_epoch: u64, unique_owner: &str) -> ProviderId {
    ProviderId {
        bus_epoch,
        unique_owner: unique_owner.into(),
    }
}

pub(crate) fn device_id(bluez: ProviderId, address: &str) -> DeviceId {
    DeviceId {
        bluez,
        adapter_path: "/org/bluez/hci0".into(),
        device_path: format!("/org/bluez/hci0/dev_{}", address.replace(':', "_")),
        address: address.into(),
    }
}

pub(crate) fn destination(lease: u64, device: u64, inode: u64, name: &str) -> Destination {
    Destination {
        directory: DirectoryId {
            lease,
            device,
            inode,
        },
        name: name.into(),
    }
}

pub(crate) fn server_offer(
    request: RequestId,
    provider: ProviderId,
    bluez: ProviderId,
    consent: RequestId,
    remote_name: &str,
) -> IncomingOffer {
    IncomingOffer {
        transfer: TransferId {
            request,
            provider,
            device: device_id(bluez, "AA:BB:CC:DD:EE:FF"),
            session_path: "/org/bluez/obex/server/session1".into(),
            transfer_path: "/org/bluez/obex/server/session1/transfer1".into(),
            incarnation: 1,
        },
        authorization_serial: 19,
        consent,
        remote_name: remote_name.into(),
        size: None,
    }
}

pub(crate) fn dbus_strings(items: &[&str]) -> Value {
    Value::Array {
        element: "s".into(),
        items: items.iter().map(|s| Value::Str((*s).into())).collect(),
    }
}

/// Because `seeddesk-atomic-file`'s partial-init checkpoints and injector are crate-private, this
/// seam models the retained reservation error using a real held empty `NewFile`.
/// Shared `seeddesk-atomic-file` fixtures cover the actual `ReservationFailure` and
/// `cleanup_empty`.
#[derive(Debug)]
pub(crate) struct FixtureReservation(pub(crate) NewFile, pub(crate) &'static str);

impl std::fmt::Display for FixtureReservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}

impl std::error::Error for FixtureReservation {}

#[track_caller]
pub(crate) fn resolve_reservation(error: &mut io::Error) -> io::Result<()> {
    error
        .get_mut()
        .unwrap()
        .downcast_mut::<FixtureReservation>()
        .unwrap()
        .0
        .discard()
}

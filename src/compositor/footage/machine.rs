//! The recorded machine's network and Bluetooth, stood in for on a system bus
//! of the recording's own.
//!
//! The generation's bar reads the machine's radios from NetworkManager and
//! BlueZ on the system bus at `/run/dbus/system_bus_socket`
//! (`seeddesk-shell-status`'s `system_status`). A recording runs sealed, with
//! a private `/run` and no bus there, so without this the bar says no network
//! service answers and offers no Bluetooth at all. A script that names a
//! wireless network or a Bluetooth adapter (`wifi`, `bluetooth`) gets a
//! `dbus-daemon` listening at that very path and one connection of the
//! recorder owning the names it named, which answers the generation's
//! `GetManagedObjects` with exactly what the script says: one wireless network,
//! connected, with its signal and a working internet; one adapter, on or off,
//! with nothing connected. Switching the adapter, by the script's
//! `bluetooth on|off` or by a quick action in the bar, changes its `Powered`
//! and says so with `PropertiesChanged`, as BlueZ does. Nothing here reads the
//! machine's own services.

use crate::dbus::{
    Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
    PROPERTIES_INTERFACE,
};
use anyhow::{bail, ensure, Context, Result};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const SOCKET: &str = "/run/dbus/system_bus_socket";
const CONFIGURATION: &str = "/run/dbus/footage-system-bus.conf";
const DBUS_DAEMON: &str = "/usr/bin/dbus-daemon";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";

const NETWORK: &str = "org.freedesktop.NetworkManager";
const NETWORK_ROOT: &str = "/org/freedesktop";
const NETWORK_MANAGER: &str = "/org/freedesktop/NetworkManager";
const ACTIVE: &str = "/org/freedesktop/NetworkManager/ActiveConnection/1";
const DEVICE: &str = "/org/freedesktop/NetworkManager/Devices/1";
const ACCESS_POINT: &str = "/org/freedesktop/NetworkManager/AccessPoint/1";

const BLUEZ: &str = "org.bluez";
const BLUEZ_ROOT: &str = "/";
const ADAPTER: &str = "/org/bluez/hci0";
const ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";

/// How long the stand-in's loop waits on its socket before it looks at the
/// recorder's requests again. It decides nothing: every answer is given the
/// moment its call is read.
const STEP: Duration = Duration::from_millis(5);
/// Must exceed system_status's 750 ms REFRESH_INTERVAL so radio switches are seen while the clock
/// is paused.
pub(in crate::compositor) const READ_INTERVAL: Duration = Duration::from_millis(800);
/// How long setting the bus up may take before the recording fails. A guard,
/// never an outcome.
const SETUP_GUARD: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct Wireless {
    pub(in crate::compositor) name: String,
    /// The signal, 0–100 %.
    pub(in crate::compositor) signal: u8,
}

/// The radios a script gives its machine: none of either is no service.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::compositor) struct Radios {
    pub(in crate::compositor) wireless: Option<Wireless>,
    /// The Bluetooth adapter, and whether it starts switched on.
    pub(in crate::compositor) bluetooth: Option<bool>,
}

impl Radios {
    pub(in crate::compositor) fn any(&self) -> bool {
        self.wireless.is_some() || self.bluetooth.is_some()
    }

    /// What the bar's buttons say once the generation has read these radios,
    /// each exactly as the semantic inventory labels it.
    pub(in crate::compositor) fn labels(&self) -> Vec<String> {
        let mut labels = Vec::new();
        if let Some(wireless) = &self.wireless {
            labels.push(format!(
                "Network: {} · Wireless · {}% · Internet reachable",
                wireless.name, wireless.signal
            ));
        }
        if let Some(on) = self.bluetooth {
            labels.push(bluetooth_label(on).to_owned());
        }
        labels
    }
}

pub(in crate::compositor) fn bluetooth_label(on: bool) -> &'static str {
    if on {
        "Bluetooth: Bluetooth is on. Nothing connected"
    } else {
        "Bluetooth: Bluetooth is off"
    }
}

/// The bus and its stand-ins, for as long as the recording runs. Dropping it
/// ends both.
pub(in crate::compositor) struct Machine {
    daemon: Daemon,
    requests: mpsc::Sender<(bool, mpsc::SyncSender<()>)>,
    failure: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Machine {
    /// Starts the bus and owns every name `radios` needs, so a generation
    /// started after this finds them answering on its first look.
    pub(in crate::compositor) fn start(radios: &Radios) -> Result<Self> {
        seeddesk_test_seal::assert_sealed("the recorded machine's system bus");
        std::fs::create_dir_all("/run/dbus").context("make the recording's /run/dbus")?;
        ensure!(
            !Path::new(SOCKET).exists(),
            "something else already listens at {SOCKET}"
        );
        seeddesk_atomic_file::write(
            CONFIGURATION,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>system</type><listen>unix:path={SOCKET}</listen><auth>EXTERNAL</auth>
<policy context="default"><allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/></policy>
</busconfig>"#
            ),
        )?;
        let mut command = Command::new(DBUS_DAEMON);
        command
            .arg("--nofork")
            .arg("--nopidfile")
            .arg(format!("--config-file={CONFIGURATION}"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        let mut daemon = Daemon(
            command
                .spawn()
                .context("start the recorded machine's system bus")?,
        );
        let guard = seeddesk_test_seal::hang_guard::deadline(SETUP_GUARD);
        while UnixStream::connect(SOCKET).is_err() {
            if let Some(status) = daemon.0.try_wait()? {
                bail!("the recorded machine's system bus ended before it listened: {status}");
            }
            ensure!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the recorded machine's system bus never listened at {SOCKET}"
            );
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt a daemon starting to listen announces nothing a
            // recorder could wait on; this is setup before the first frame
            std::thread::sleep(Duration::from_millis(2));
        }
        // SAFETY: getuid always succeeds and reads only the caller's identity.
        let mut connection = Connection::open(Path::new(SOCKET), unsafe { libc::getuid() })
            .context("connect the recorded machine's services to its bus")?;
        let names = radios
            .wireless
            .is_some()
            .then_some(NETWORK)
            .into_iter()
            .chain(radios.bluetooth.is_some().then_some(BLUEZ));
        for name in names {
            let serial = connection.send(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                    .with_body(vec![Value::Str(name.to_owned()), Value::Uint32(0)]),
            )?;
            let reply = startup_reply(&mut connection, serial, name)?;
            ensure!(
                reply.body == [Value::Uint32(1)],
                "the recorded machine did not become the owner of {name}: {:?}",
                reply.body
            );
        }
        let (requests, received) = mpsc::channel();
        let failure = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let radios = radios.clone();
            let failure = Arc::clone(&failure);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("footage-machine".into())
                .spawn(move || {
                    if let Err(error) = serve(&mut connection, radios, &received, &stop) {
                        *failure.lock().unwrap() = Some(format!("{error:#}"));
                    }
                })?
        };
        Ok(Self {
            daemon,
            requests,
            failure,
            stop,
            thread: Some(thread),
        })
    }

    /// Switches the adapter on or off as BlueZ does, and returns once the
    /// change has been said on the bus.
    pub(in crate::compositor) fn switch_bluetooth(&self, on: bool) -> Result<()> {
        let (said, heard) = mpsc::sync_channel(1);
        self.requests
            .send((on, said))
            .ok()
            .context("the recorded machine's services ended")?;
        if heard.recv_timeout(SETUP_GUARD).is_err() {
            match self.failure.lock().unwrap().clone() {
                Some(failure) => bail!("the recorded machine's services failed: {failure}"),
                None => bail!("the recorded machine's services never switched Bluetooth"),
            }
        }
        Ok(())
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.daemon.0.kill();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(SOCKET);
        let _ = std::fs::remove_file(CONFIGURATION);
    }
}

/// Owns the daemon from its spawn on, failures while it starts included.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn startup_reply(connection: &mut Connection, serial: u32, name: &str) -> Result<Message> {
    let guard = seeddesk_test_seal::hang_guard::deadline(SETUP_GUARD);
    loop {
        connection.flush()?;
        for message in connection.receive()? {
            if message.reply_serial == Some(serial) {
                ensure!(
                    message.kind == MessageKind::MethodReturn,
                    "the recorded machine's bus refused the name {name}: {:?}",
                    message.error_name
                );
                return Ok(message);
            }
        }
        ensure!(
            !connection.is_closed(),
            "the recorded machine's bus closed while taking the name {name}"
        );
        ensure!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the recorded machine's bus never answered the request for {name}"
        );
        connection.wait(Some(STEP));
    }
}

fn serve(
    connection: &mut Connection,
    mut radios: Radios,
    requests: &mpsc::Receiver<(bool, mpsc::SyncSender<()>)>,
    stop: &AtomicBool,
) -> Result<()> {
    while !stop.load(Ordering::SeqCst) {
        while let Ok((on, said)) = requests.try_recv() {
            ensure!(
                radios.bluetooth.is_some(),
                "the script's machine has no Bluetooth adapter to switch"
            );
            radios.bluetooth = Some(on);
            connection.send(powered_changed(on))?;
            connection.flush()?;
            let _ = said.send(());
        }
        for call in connection.receive()? {
            if call.kind != MessageKind::MethodCall {
                continue;
            }
            let reply = answer(&call, &mut radios, connection)?;
            if call.expects_reply() {
                connection.send(reply)?;
            }
        }
        connection.flush()?;
        if connection.is_closed() {
            // The daemon ended with the recording.
            return Ok(());
        }
        connection.wait(Some(STEP));
    }
    Ok(())
}

fn answer(call: &Message, radios: &mut Radios, connection: &mut Connection) -> Result<Message> {
    let path = call.path.as_deref().unwrap_or("");
    if call.is(OBJECT_MANAGER, "GetManagedObjects") {
        let objects = match (call.destination.as_deref(), path) {
            (Some(NETWORK), NETWORK_ROOT) => radios.wireless.as_ref().map(network_objects),
            (Some(BLUEZ), BLUEZ_ROOT) => radios.bluetooth.map(bluetooth_objects),
            _ => None,
        };
        if let Some(objects) = objects {
            return Ok(Message::reply_to(call, vec![objects]));
        }
    }
    if call.is(PROPERTIES_INTERFACE, "Set") && path == ADAPTER {
        if let [Value::Str(interface), Value::Str(name), Value::Variant(value)] =
            call.body.as_slice()
        {
            if let (ADAPTER_INTERFACE, "Powered", Value::Bool(on)) =
                (interface.as_str(), name.as_str(), value.as_ref())
            {
                if radios.bluetooth.is_some() {
                    radios.bluetooth = Some(*on);
                    connection.send(powered_changed(*on))?;
                    return Ok(Message::reply_to(call, Vec::new()));
                }
            }
        }
    }
    Ok(Message::error_to(
        call,
        "org.freedesktop.DBus.Error.UnknownMethod",
        "The recorded machine answers only what its bar reads",
    ))
}

fn powered_changed(on: bool) -> Message {
    Message::signal(ADAPTER, PROPERTIES_INTERFACE, "PropertiesChanged").with_body(vec![
        Value::Str(ADAPTER_INTERFACE.to_owned()),
        properties(&[("Powered", Value::Bool(on))]),
        Value::Array {
            element: "s".to_owned(),
            items: Vec::new(),
        },
    ])
}

fn network_objects(wireless: &Wireless) -> Value {
    managed(&[
        (
            NETWORK_MANAGER,
            &[(
                "org.freedesktop.NetworkManager",
                properties(&[
                    ("NetworkingEnabled", Value::Bool(true)),
                    ("WirelessEnabled", Value::Bool(true)),
                    ("State", Value::Uint32(70)),
                    ("Connectivity", Value::Uint32(4)),
                    ("ConnectivityCheckAvailable", Value::Bool(true)),
                    ("ConnectivityCheckEnabled", Value::Bool(true)),
                    ("Metered", Value::Uint32(4)),
                    ("PrimaryConnection", Value::ObjectPath(ACTIVE.to_owned())),
                ]),
            )],
        ),
        (
            ACTIVE,
            &[(
                "org.freedesktop.NetworkManager.Connection.Active",
                properties(&[
                    ("Id", Value::Str(wireless.name.clone())),
                    ("State", Value::Uint32(2)),
                    (
                        "Devices",
                        Value::Array {
                            element: "o".to_owned(),
                            items: vec![Value::ObjectPath(DEVICE.to_owned())],
                        },
                    ),
                ]),
            )],
        ),
        (
            DEVICE,
            &[
                (
                    "org.freedesktop.NetworkManager.Device",
                    properties(&[
                        ("DeviceType", Value::Uint32(2)),
                        ("State", Value::Uint32(100)),
                    ]),
                ),
                (
                    "org.freedesktop.NetworkManager.Device.Wireless",
                    properties(&[(
                        "ActiveAccessPoint",
                        Value::ObjectPath(ACCESS_POINT.to_owned()),
                    )]),
                ),
            ],
        ),
        (
            ACCESS_POINT,
            &[(
                "org.freedesktop.NetworkManager.AccessPoint",
                properties(&[("Strength", Value::Byte(wireless.signal))]),
            )],
        ),
    ])
}

fn bluetooth_objects(on: bool) -> Value {
    managed(&[(
        ADAPTER,
        &[(
            ADAPTER_INTERFACE,
            properties(&[("Powered", Value::Bool(on))]),
        )],
    )])
}

fn managed(objects: &[(&str, &[(&str, Value)])]) -> Value {
    Value::Array {
        element: "{oa{sa{sv}}}".to_owned(),
        items: objects
            .iter()
            .map(|(path, interfaces)| {
                Value::DictEntry(
                    Box::new(Value::ObjectPath((*path).to_owned())),
                    Box::new(Value::Array {
                        element: "{sa{sv}}".to_owned(),
                        items: interfaces
                            .iter()
                            .map(|(name, properties)| {
                                Value::DictEntry(
                                    Box::new(Value::Str((*name).to_owned())),
                                    Box::new(properties.clone()),
                                )
                            })
                            .collect(),
                    }),
                )
            })
            .collect(),
    }
}

fn properties(entries: &[(&str, Value)]) -> Value {
    Value::Array {
        element: "{sv}".to_owned(),
        items: entries
            .iter()
            .map(|(name, value)| {
                Value::DictEntry(
                    Box::new(Value::Str((*name).to_owned())),
                    Box::new(Value::Variant(Box::new(value.clone()))),
                )
            })
            .collect(),
    }
}

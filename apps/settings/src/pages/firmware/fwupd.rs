//! Reads fwupd state over org.freedesktop.fwupd D-Bus and delegates downloads/writes to fwupdmgr;
//! fwupd and polkit own verification and authorization.
//! Pure Value parsers allow unit tests to run without a system bus.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use seeddesk_app_services::dbus::{
    Connection, Message, Value, MESSAGE_TYPE_ERROR, MESSAGE_TYPE_METHOD_RETURN, MESSAGE_TYPE_SIGNAL,
};

use super::model::{flags, Device, Failure, LastResult, Progress, Release, Step};

const SERVICE: &str = "org.freedesktop.fwupd";
const PATH: &str = "/";
const INTERFACE: &str = "org.freedesktop.fwupd";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// How long a reading call may take. fwupd answers these from memory.
const READ_PATIENCE: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(100);
const CLIENT: [&str; 2] = ["/usr/bin/fwupdmgr", "/bin/fwupdmgr"];
const OUTPUT_TAIL: usize = 4096;

pub trait Service {
    /// Every device fwupd knows, updatable or not.
    fn devices(&mut self) -> Result<Vec<Device>, Failure>;
    /// The releases offered as updates for one device, newest first.
    fn upgrades(&mut self, device: &str) -> Result<Vec<Release>, Failure>;
    fn last_result(&mut self, device: &str) -> Result<Option<LastResult>, Failure>;
    /// Run fwupd's own client with `arguments`, reporting fwupd's progress
    /// until it ends. A client that found nothing to do has succeeded.
    fn client(
        &mut self,
        arguments: &[&str],
        progress: &mut dyn FnMut(Progress),
    ) -> Result<(), Failure>;
}

fn failure(name: &str, text: &str) -> Failure {
    match name {
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner"
        | "org.freedesktop.DBus.Error.Spawn.ServiceNotFound" => Failure::ServiceUnavailable,
        "org.freedesktop.fwupd.AuthFailed"
        | "org.freedesktop.fwupd.PermissionDenied"
        | "org.freedesktop.DBus.Error.AccessDenied" => Failure::PermissionDenied,
        _ if text.is_empty() => Failure::Refused(name.to_owned()),
        _ => Failure::Refused(text.to_owned()),
    }
}

fn nothing(name: &str) -> bool {
    matches!(
        name,
        "org.freedesktop.fwupd.NothingToDo" | "org.freedesktop.fwupd.NotSupported"
    )
}

fn text(record: &Value, key: &str) -> Option<String> {
    record
        .entry(key)?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn number(record: &Value, key: &str) -> Option<u64> {
    record.entry(key)?.as_u64()
}

/// The records of an `aa{sv}` answer.
fn records(reply: &Message) -> Result<&[Value], Failure> {
    match reply.body.as_slice() {
        [list] => list.as_items().ok_or(Failure::InvalidReply),
        _ => Err(Failure::InvalidReply),
    }
}

pub fn device(record: &Value) -> Option<Device> {
    Some(Device {
        id: text(record, "DeviceId")?,
        name: text(record, "Name")?,
        vendor: text(record, "Vendor"),
        version: text(record, "Version"),
        flags: number(record, "Flags").unwrap_or(0),
        update: None,
        last: None,
    })
}

pub fn updatable(device: &Device) -> bool {
    device.flags & flags::UPDATABLE != 0 && device.flags & flags::UPDATABLE_HIDDEN == 0
}

pub fn release(record: &Value) -> Option<Release> {
    Some(Release {
        version: text(record, "Version")?,
        notes: text(record, "Description")
            .map(|markup| seeddesk_app_documents::markup::plain_text(&markup))
            .filter(|notes| !notes.is_empty()),
        size: number(record, "Size").filter(|size| *size > 0),
    })
}

pub fn last_result(record: &Value) -> Option<LastResult> {
    match number(record, "UpdateState")? {
        2 => Some(LastResult::Succeeded),
        3 | 5 => Some(LastResult::Failed(text(record, "UpdateError"))),
        4 => Some(LastResult::NeedsRestart),
        _ => None,
    }
}

pub fn progress_change(message: &Message, progress: &mut Progress) -> bool {
    if message.kind != MESSAGE_TYPE_SIGNAL
        || message.interface.as_deref() != Some(PROPERTIES)
        || message.member.as_deref() != Some("PropertiesChanged")
    {
        return false;
    }
    let [Value::Str(interface), changed, ..] = message.body.as_slice() else {
        return false;
    };
    if interface != INTERFACE {
        return false;
    }
    let mut moved = false;
    if let Some(status) = changed.entry("Status").and_then(Value::as_u64) {
        progress.step = Some(Step::Status(status as u32));
        moved = true;
    }
    if let Some(percentage) = changed.entry("Percentage").and_then(Value::as_u64) {
        progress.percentage = Some(percentage.min(100) as u32);
        moved = true;
    }
    moved
}

/// What a device asks the person to do in the middle of an update.
pub fn request(message: &Message) -> Option<String> {
    if message.kind != MESSAGE_TYPE_SIGNAL
        || message.interface.as_deref() != Some(INTERFACE)
        || message.member.as_deref() != Some("DeviceRequest")
    {
        return None;
    }
    let record = message.body.first()?;
    text(record, "UpdateMessage")
}

pub struct System {
    connection: Connection,
    cancelled: std::sync::Arc<AtomicBool>,
}

impl System {
    pub fn connect(cancelled: std::sync::Arc<AtomicBool>) -> Result<Self, Failure> {
        let connection = Connection::connect_with_timeout(
            std::path::Path::new(seeddesk_app_services::dbus::SYSTEM_BUS_PATH),
            Duration::from_secs(5),
        )
        .map_err(|_| Failure::ServiceUnavailable)?;
        Ok(Self {
            connection,
            cancelled,
        })
    }

    /// Wait for the answer to the call sent as `serial`, handing every other
    /// message to `observe`. An error keeps fwupd's name for it and its text.
    fn wait(
        &mut self,
        serial: u32,
        patience: Duration,
        observe: &mut dyn FnMut(&Message),
    ) -> Result<Result<Message, (String, String)>, Failure> {
        let deadline = Instant::now() + patience;
        loop {
            if Instant::now() >= deadline {
                return Err(Failure::Transport);
            }
            let Some(message) = self
                .connection
                .wait_for_message(TICK)
                .map_err(|_| Failure::Transport)?
            else {
                continue;
            };
            if message.reply_serial != Some(serial) {
                observe(&message);
                continue;
            }
            return match message.kind {
                MESSAGE_TYPE_METHOD_RETURN => Ok(Ok(message)),
                MESSAGE_TYPE_ERROR => Ok(Err((
                    message.error_name.clone().unwrap_or_default(),
                    message
                        .body
                        .first()
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                ))),
                _ => Err(Failure::InvalidReply),
            };
        }
    }

    fn answer(
        &mut self,
        serial: u32,
        patience: Duration,
        observe: &mut dyn FnMut(&Message),
    ) -> Result<Message, Failure> {
        self.wait(serial, patience, observe)?
            .map_err(|(name, text)| failure(&name, &text))
    }

    fn send(&mut self, member: &str, body: Vec<Value>) -> Result<u32, Failure> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Failure::Changed);
        }
        self.connection
            .send_serial(Message::call(SERVICE, PATH, INTERFACE, member, body))
            .map_err(|_| Failure::Transport)
    }

    fn call(&mut self, member: &str, body: Vec<Value>) -> Result<Message, Failure> {
        let serial = self.send(member, body)?;
        self.answer(serial, READ_PATIENCE, &mut |_| {})
    }

    /// A call that names a device, where fwupd may have nothing to say about
    /// it: no update offered, or no update remembered.
    fn about(&mut self, member: &str, device: &str) -> Result<Option<Message>, Failure> {
        let serial = self.send(member, vec![Value::Str(device.to_owned())])?;
        match self.wait(serial, READ_PATIENCE, &mut |_| {})? {
            Ok(reply) => Ok(Some(reply)),
            Err((name, _)) if nothing(&name) => Ok(None),
            Err((name, text)) => Err(failure(&name, &text)),
        }
    }

    fn subscribe(&mut self, rule: String) -> Result<(), Failure> {
        let serial = self
            .connection
            .send_serial(Message::call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "AddMatch",
                vec![Value::Str(rule)],
            ))
            .map_err(|_| Failure::Transport)?;
        self.answer(serial, READ_PATIENCE, &mut |_| {}).map(|_| ())
    }
}

impl Service for System {
    fn devices(&mut self) -> Result<Vec<Device>, Failure> {
        let reply = self.call("GetDevices", Vec::new())?;
        Ok(records(&reply)?.iter().filter_map(device).collect())
    }

    fn upgrades(&mut self, device: &str) -> Result<Vec<Release>, Failure> {
        let Some(reply) = self.about("GetUpgrades", device)? else {
            return Ok(Vec::new());
        };
        Ok(records(&reply)?.iter().filter_map(release).collect())
    }

    fn last_result(&mut self, device: &str) -> Result<Option<LastResult>, Failure> {
        let Some(reply) = self.about("GetResults", device)? else {
            return Ok(None);
        };
        Ok(reply.body.first().and_then(last_result))
    }

    fn client(
        &mut self,
        arguments: &[&str],
        progress: &mut dyn FnMut(Progress),
    ) -> Result<(), Failure> {
        let program = CLIENT
            .into_iter()
            .find(|path| std::path::Path::new(path).exists())
            .ok_or(Failure::ServiceUnavailable)?;
        self.subscribe(format!(
            "type='signal',sender='{SERVICE}',path='{PATH}',interface='{PROPERTIES}',member='PropertiesChanged'"
        ))?;
        self.subscribe(format!(
            "type='signal',sender='{SERVICE}',interface='{INTERFACE}',member='DeviceRequest'"
        ))?;
        // Flags prevent fwupdmgr from prompting interactively without a terminal.
        let mut child = Command::new(program)
            .args(arguments)
            .args(["--json", "--no-reboot-check", "--no-unreported-check"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| Failure::ServiceUnavailable)?;
        let readers = [child.stdout.take().map(tail), child.stderr.take().map(tail)];
        let mut state = Progress::default();
        // A client is never abandoned halfway: fwupd finishes writing a device
        // whatever happens to its client, so the page waits for it to end.
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|_| Failure::Transport)? {
                break status;
            }
            if let Ok(Some(message)) = self.connection.wait_for_message(TICK) {
                let moved = progress_change(&message, &mut state);
                if let Some(asked) = request(&message) {
                    state.request = Some(asked);
                    progress(state.clone());
                } else if moved {
                    progress(state.clone());
                }
            }
        };
        let [stdout, stderr] = readers.map(|reader| {
            reader
                .and_then(|reader| reader.join().ok())
                .unwrap_or_default()
        });
        // fwupd's clients end with 2 when there was nothing to do.
        match status.code() {
            Some(0 | 2) => Ok(()),
            code => Err(Failure::Refused(explanation(&stderr, &stdout, code))),
        }
    }
}

/// Keep the end of one output stream of a client, reading it to its end so
/// the client never blocks on a full pipe.
fn tail(mut stream: impl Read + Send + 'static) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0_u8; 4096];
        while let Ok(read) = stream.read(&mut buffer) {
            if read == 0 {
                break;
            }
            kept.extend_from_slice(&buffer[..read]);
            if kept.len() > OUTPUT_TAIL {
                kept.drain(..kept.len() - OUTPUT_TAIL);
            }
        }
        String::from_utf8_lossy(&kept).into_owned()
    })
}

pub fn explanation(stderr: &str, stdout: &str, code: Option<i32>) -> String {
    [stderr, stdout]
        .into_iter()
        .flat_map(|output| output.lines().rev())
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with(['{', '}', '[', ']', '"']))
        .map(|line| line.chars().take(300).collect())
        .unwrap_or_else(|| match code {
            Some(code) => format!("fwupdmgr ended with status {code}"),
            None => "fwupdmgr was stopped".to_owned(),
        })
}

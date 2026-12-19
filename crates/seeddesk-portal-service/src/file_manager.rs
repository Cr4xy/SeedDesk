//! Public org.freedesktop.FileManager1 adapter on each private application bus.
//! The bus daemon authenticates the unique sender PID; the credential-bearing
//! relay verifies that originating process against the helper's private bus.
//! Filesystem checks and association resolution happen on a bounded worker,
//! never in the desktop generation's input exchange.
//! A caller in a sandbox is refused at once, before any path is looked at; it
//! shows folders through the OpenURI portal's OpenDirectory.

use anyhow::{bail, Context, Result};
use seeddesk_core::{
    dbus::{
        Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
        INTROSPECTABLE_INTERFACE, PEER_INTERFACE,
    },
    desktop_service,
};
use seeddesk_ui::file_manager::{self as wire, DirectoryHandler, Kind, Reply, Request};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::{ffi::OsStringExt, fs::DirBuilderExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

pub const ARGUMENT: &str = "--seeddesk-file-manager";
pub const NAME: &str = "org.freedesktop.FileManager1";
pub const PATH: &str = "/org/freedesktop/FileManager1";
pub const INTERFACE: &str = NAME;
const MAX_PENDING: usize = 8;
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
const INVALID: &str = "org.freedesktop.DBus.Error.InvalidArgs";
const DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";
const FAILED: &str = "org.freedesktop.DBus.Error.Failed";
/// All a program in a sandbox is told, whatever it asked for.
const CONFINED: &str =
    "Programs in a sandbox show folders through the OpenURI portal's OpenDirectory.";
/// All a caller is told about a folder that could not be shown. The caller
/// may be a sandboxed program, which learns nothing about a path outside its
/// sandbox from it; why is in this service's log.
const NOT_SHOWN: &str = "The folder could not be shown.";

const XML: &str = "<node><interface name='org.freedesktop.FileManager1'><method name='ShowFolders'><arg name='URIs' type='as' direction='in'/><arg name='StartupId' type='s' direction='in'/></method><method name='ShowItems'><arg name='URIs' type='as' direction='in'/><arg name='StartupId' type='s' direction='in'/></method><method name='ShowItemProperties'><arg name='URIs' type='as' direction='in'/><arg name='StartupId' type='s' direction='in'/></method></interface></node>";

/// Publish beside the existing portal service directory. Each generation must
/// materialize this declaration privately before the broker publishes it.
pub fn publish(root: &Path) -> Result<PathBuf> {
    let services = root.join("services");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&services)?;
    let executable =
        crate::dbus_endpoint::stage_service_executable(root, "file-manager", ARGUMENT)?;
    crate::dbus_endpoint::write_dbus_service_file(
        &services,
        NAME,
        &format!("{} {ARGUMENT}", executable.display()),
    )?;
    Ok(services)
}

/// The parent supplies its existing association resolver. It runs only on the
/// worker and returns None only when no explicit directory choice exists.
/// A broken explicit choice must be DirectoryHandler::Unavailable, never None.
pub fn serve(
    resolve_directory: impl Fn() -> Result<Option<DirectoryHandler>, String> + Send + 'static,
) -> Result<()> {
    let address = std::env::var("DBUS_STARTER_ADDRESS")
        .context("the file-manager service was not activated by its private bus")?;
    // SAFETY: getuid reads this process's numeric user identity.
    let uid = unsafe { libc::getuid() };
    serve_on(
        &bus_socket(&address)?,
        uid,
        &desktop_service::socket_path(uid),
        resolve_directory,
        caller_is_confined,
    )
}

/// True for callers without host view (SeedDesk bus proxy, Flatpak `/.flatpak-info`, or foreign
/// root/mount namespace); refused before inspecting any path so replies leak nothing about the
/// host.
fn caller_is_confined(pid: u32) -> bool {
    !matches!(
        crate::portal_documents::classify_caller(pid),
        Ok(crate::portal_documents::CallerAccess::Native { .. })
    )
}

fn bus_socket(address: &str) -> Result<PathBuf> {
    for address in address.split(';') {
        let Some(fields) = address.strip_prefix("unix:") else {
            continue;
        };
        let Some(field) = fields.split(',').find_map(|f| f.strip_prefix("path=")) else {
            continue;
        };
        let mut bytes = Vec::new();
        let mut input = field.bytes();
        while let Some(byte) = input.next() {
            bytes.push(if byte == b'%' {
                let hex = |b: u8| char::from(b).to_digit(16).map(|n| n as u8);
                let a = input
                    .next()
                    .and_then(hex)
                    .context("invalid private bus address escape")?;
                let b = input
                    .next()
                    .and_then(hex)
                    .context("invalid private bus address escape")?;
                a * 16 + b
            } else {
                byte
            });
        }
        if bytes.contains(&0) {
            bail!("private bus address contains a zero byte");
        }
        let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        if !path.is_absolute() {
            bail!("private bus socket is not absolute");
        }
        return Ok(path);
    }
    bail!("the private bus did not name a filesystem Unix socket");
}

/// Parse exactly the standard `(as,s)` methods. A malformed URI, remote
/// authority, wrong array signature or absent bus sender is a protocol error,
/// not a best-effort parent-open with part of the request silently dropped.
#[allow(clippy::result_large_err)] // Return the complete D-Bus error reply, as the other portal parsers do.
fn parse(call: &Message, pid: Option<u32>) -> std::result::Result<Request, Message> {
    if call.unix_fd_count() != 0 {
        return Err(Message::error_to(
            call,
            INVALID,
            "FileManager1 does not accept file descriptors.",
        ));
    }
    let kind = match call.member.as_deref() {
        Some("ShowFolders") => Kind::Folders,
        Some("ShowItems") => Kind::Items,
        Some("ShowItemProperties") => Kind::Properties,
        _ => {
            return Err(Message::error_to(
                call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "This file-manager method is not supported.",
            ))
        }
    };
    if call
        .sender
        .as_deref()
        .is_none_or(|s| !s.starts_with(':') || s.len() > 256)
        || pid.is_none_or(|pid| pid == 0)
    {
        return Err(Message::error_to(
            call,
            DENIED,
            "The private bus could not identify the program asking for these files.",
        ));
    }
    let [Value::Array { element, items }, Value::Str(startup_id)] = call.body.as_slice() else {
        return Err(Message::error_to(
            call,
            INVALID,
            "FileManager1 expects a URI array and a startup identifier.",
        ));
    };
    if element != "s"
        || items.is_empty()
        || items.len() > wire::MAX_PATHS
        || !wire::valid_startup_id(startup_id)
    {
        return Err(Message::error_to(
            call,
            INVALID,
            "The file-manager arguments are malformed or too large.",
        ));
    }
    let paths = items
        .iter()
        .map(|item| {
            let Value::Str(uri) = item else {
                return Err("Every file-manager URI must be a string.".to_owned());
            };
            wire::local_uri(uri).map_err(|e| e.to_string())
        })
        .collect::<std::result::Result<Vec<_>, String>>()
        .map_err(|reason| Message::error_to(call, INVALID, &reason))?;
    if !wire::valid_paths(&paths) {
        return Err(Message::error_to(
            call,
            INVALID,
            "The local file paths exceed the file-manager request size.",
        ));
    }
    Ok(Request::Show {
        service: wire::SERVICE.into(),
        version: wire::VERSION,
        kind,
        paths,
        startup_id: startup_id.clone(),
        directory_handler: None,
    })
}

fn simple(call: &Message) -> Option<Message> {
    if call.path.as_deref() != Some(PATH) {
        return Some(Message::error_to(
            call,
            "org.freedesktop.DBus.Error.UnknownObject",
            "This file-manager object does not exist.",
        ));
    }
    if call.is(INTROSPECTABLE_INTERFACE, "Introspect") && call.body.is_empty() {
        return Some(Message::reply_to(call, vec![Value::Str(XML.into())]));
    }
    if call.is(PEER_INTERFACE, "Ping") && call.body.is_empty() {
        return Some(Message::reply_to(call, Vec::new()));
    }
    if call.interface.as_deref() != Some(INTERFACE) {
        return Some(Message::error_to(
            call,
            "org.freedesktop.DBus.Error.UnknownInterface",
            "This file-manager interface does not exist.",
        ));
    }
    None
}

fn sender_pid(identities: &mut Connection, call: &Message) -> Result<u32> {
    let sender = call
        .sender
        .as_deref()
        .filter(|s| s.starts_with(':'))
        .context("no unique bus sender")?;
    crate::dbus_endpoint::query_sender_pid(identities, sender)
}

struct Job {
    call: Message,
    pid: u32,
    request: Request,
    cancelled: Arc<AtomicBool>,
}
struct Completion {
    call: Message,
    result: std::result::Result<Reply, String>,
    cancelled: Arc<AtomicBool>,
}

fn prepare(
    request: &mut Request,
    resolver: &impl Fn() -> std::result::Result<Option<DirectoryHandler>, String>,
) -> std::result::Result<(), String> {
    if let Request::Show {
        kind: Kind::Folders,
        paths,
        directory_handler,
        ..
    } = request
    {
        for path in paths {
            let path = wire::path(path).ok_or(NOT_SHOWN)?;
            let directory = fs::metadata(&path).and_then(|data| {
                if data.is_dir() {
                    Ok(())
                } else {
                    Err(std::io::ErrorKind::NotADirectory.into())
                }
            });
            if let Err(error) = directory {
                eprintln!("the file manager could not show {path:?}: {error}");
                return Err(NOT_SHOWN.into());
            }
        }
        *directory_handler = resolver()?;
    }
    Ok(())
}

pub fn serve_on(
    socket: &Path,
    uid: u32,
    policy: &Path,
    resolver: impl Fn() -> std::result::Result<Option<DirectoryHandler>, String> + Send + 'static,
    confined: impl Fn(u32) -> bool,
) -> Result<()> {
    let mut connection = Connection::open(socket, uid)?;
    let mut identities = Connection::open(socket, uid)?;
    // The broker accepts a sandboxed program's requests only from a relay it
    // has verified. Queue this helper's observation before taking the name,
    // without waiting for a broker that may be awaiting this activation; it
    // is kept until the helper retires.
    let _principal_registration =
        desktop_service::begin_principal_relay_registration(policy, CALL_TIMEOUT).ok();
    let serial = connection.send(Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(vec![Value::Str("type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged'".into())]))?;
    if connection.await_reply(serial)?.kind != MessageKind::MethodReturn {
        bail!("the private bus refused the file-manager owner watch");
    }
    let serial = connection.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
            .with_body(vec![Value::Str(NAME.into()), Value::Uint32(4)]),
    )?;
    if connection
        .await_reply(serial)?
        .body
        .first()
        .and_then(Value::as_i64)
        != Some(1)
    {
        bail!("another service already owns FileManager1 on this private bus");
    }
    let policy = policy.to_path_buf();
    let (jobs, receive) = mpsc::sync_channel::<Job>(MAX_PENDING);
    let (answers, ready) = mpsc::channel::<Completion>();
    std::thread::Builder::new()
        .name("file-manager-calls".into())
        .spawn(move || {
            while let Ok(mut job) = receive.recv() {
                let result = (|| {
                    if job.cancelled.load(Ordering::Acquire) {
                        return Err("The calling program closed the request.".into());
                    }
                    prepare(&mut job.request, &resolver)?;
                    if job.cancelled.load(Ordering::Acquire) {
                        return Err("The calling program closed the request.".into());
                    }
                    let body = serde_json::to_vec(&job.request).map_err(|e| e.to_string())?;
                    let reply = desktop_service::call_cancellable(
                        &policy,
                        &body,
                        None,
                        Some(job.pid),
                        CALL_TIMEOUT,
                        &job.cancelled,
                    )
                    .map_err(|e| {
                        format!("The desktop could not confirm the file-manager request: {e:#}")
                    })?;
                    let reply: Reply = serde_json::from_slice(&reply).map_err(|e| {
                        format!("The desktop returned an invalid file-manager reply: {e}")
                    })?;
                    if job.cancelled.load(Ordering::Acquire) {
                        if let Reply::Accepted { correlations, .. } = &reply {
                            for correlation in correlations {
                                let cancel = serde_json::to_vec(&Request::Cancel {
                                    service: wire::SERVICE.into(),
                                    version: wire::VERSION,
                                    correlation: *correlation,
                                })
                                .unwrap();
                                let _ = desktop_service::call(
                                    &policy,
                                    &cancel,
                                    None,
                                    Some(job.pid),
                                    CALL_TIMEOUT,
                                );
                            }
                        }
                    }
                    Ok(reply)
                })();
                if answers
                    .send(Completion {
                        call: job.call,
                        result,
                        cancelled: job.cancelled,
                    })
                    .is_err()
                {
                    return;
                }
            }
        })?;
    let mut pending: BTreeMap<(String, u32), Arc<AtomicBool>> = BTreeMap::new();
    loop {
        for done in ready.try_iter() {
            pending.remove(&(
                done.call.sender.clone().unwrap_or_default(),
                done.call.serial,
            ));
            if done.cancelled.load(Ordering::Acquire) {
                continue;
            }
            let answer = match done.result {
                Ok(Reply::Accepted { version, .. }) if version == wire::VERSION => {
                    Message::reply_to(&done.call, Vec::new())
                }
                Ok(Reply::Unavailable { reason, .. }) => {
                    Message::error_to(&done.call, FAILED, &reason)
                }
                Ok(_) => Message::error_to(
                    &done.call,
                    FAILED,
                    "The desktop did not accept the file-manager request.",
                ),
                Err(reason) => Message::error_to(&done.call, FAILED, &reason),
            };
            connection.send(answer)?;
        }
        let arrived = match connection.receive() {
            Ok(messages) => messages,
            Err(_) => {
                for cancel in pending.values() {
                    cancel.store(true, Ordering::Release);
                }
                return Ok(());
            }
        };
        for call in arrived {
            if let Some(sender) = crate::appearance::disappeared_sender(&call) {
                for ((owner, _), cancel) in &pending {
                    if owner == sender {
                        cancel.store(true, Ordering::Release);
                    }
                }
                continue;
            }
            if call.kind != MessageKind::MethodCall {
                continue;
            }
            if let Some(answer) = simple(&call) {
                connection.send(answer)?;
                continue;
            }
            let pid = sender_pid(&mut identities, &call).ok();
            let request = match parse(&call, pid) {
                Ok(request) => request,
                Err(answer) => {
                    connection.send(answer)?;
                    continue;
                }
            };
            // One fixed answer, before any path is looked at, the desktop is
            // asked or a line is logged: what a sandboxed program hears from
            // here depends on nothing on the host.
            if confined(pid.expect("authenticated PID")) {
                connection.send(Message::error_to(&call, DENIED, CONFINED))?;
                continue;
            }
            if pending.len() >= MAX_PENDING {
                connection.send(Message::error_to(
                    &call,
                    "org.freedesktop.DBus.Error.LimitsExceeded",
                    "Several file-manager requests are still waiting. Try again shortly.",
                ))?;
                continue;
            }
            let cancelled = Arc::new(AtomicBool::new(false));
            let key = (
                call.sender.clone().expect("authenticated unique sender"),
                call.serial,
            );
            let job = Job {
                call,
                pid: pid.expect("authenticated PID"),
                request,
                cancelled: cancelled.clone(),
            };
            match jobs.try_send(job) {
                Ok(()) => {
                    pending.insert(key, cancelled);
                }
                Err(error) => {
                    let call = match error {
                        mpsc::TrySendError::Full(j) | mpsc::TrySendError::Disconnected(j) => j.call,
                    };
                    connection.send(Message::error_to(
                        &call,
                        FAILED,
                        "The file-manager worker is unavailable.",
                    ))?;
                }
            }
        }
        connection.flush()?;
        connection.wait((!pending.is_empty()).then_some(Duration::from_millis(20)));
    }
}

#[cfg(test)]
#[path = "file_manager_tests.rs"]
mod bus_tests;

#[cfg(test)]
mod tests {
    use super::*;
    fn call(member: &str, uris: &[&str]) -> Message {
        let mut call = Message::call(NAME, PATH, INTERFACE, member).with_body(vec![
            Value::strings(uris.iter().map(|u| (*u).into())),
            Value::Str("token".into()),
        ]);
        call.sender = Some(":1.7".into());
        call
    }
    #[test]
    fn wire_methods_require_exact_shapes_local_uris_and_authenticated_owners() {
        for (method, kind) in [
            ("ShowFolders", Kind::Folders),
            ("ShowItems", Kind::Items),
            ("ShowItemProperties", Kind::Properties),
        ] {
            let request = parse(&call(method, &["file:///tmp/%FF"]), Some(42)).unwrap();
            assert!(
                matches!(request, Request::Show { kind: k, paths, .. } if k == kind && paths == [b"/tmp/\xff".to_vec()])
            );
        }
        let valid = call("ShowItems", &["file:///tmp/one"]);
        assert_eq!(
            parse(&valid, None).unwrap_err().error_name.as_deref(),
            Some(DENIED)
        );
        let mut foreign = valid.clone();
        foreign.sender = None;
        assert_eq!(
            parse(&foreign, Some(42)).unwrap_err().error_name.as_deref(),
            Some(DENIED)
        );
        for uri in [
            "file://remote/item",
            "file:///tmp/%00",
            "file:///tmp/%GG",
            "file:///tmp/a?b",
        ] {
            assert_eq!(
                parse(&call("ShowItems", &[uri]), Some(42))
                    .unwrap_err()
                    .error_name
                    .as_deref(),
                Some(INVALID)
            );
        }
        let mut wrong = valid;
        wrong.body[0] = Value::Array {
            element: "v".into(),
            items: vec![Value::Str("file:///tmp/one".into())],
        };
        assert!(parse(&wrong, Some(42)).is_err());
    }
    #[test]
    fn publication_owns_standard_name_and_keeps_its_generation_link() {
        let scratch = tempfile::tempdir().unwrap();
        let services = publish(scratch.path()).unwrap();
        let text = fs::read_to_string(services.join(format!("{NAME}.service"))).unwrap();
        assert!(text.contains("Name=org.freedesktop.FileManager1\n"));
        assert!(text.contains(ARGUMENT));
        assert_eq!(
            fs::read_link(scratch.path().join("file-manager")).unwrap(),
            PathBuf::from(format!("/proc/{}/exe", std::process::id()))
        );
        publish(scratch.path()).unwrap();
        assert!(scratch.path().join("file-manager").exists());
    }
    #[test]
    fn every_folder_that_cannot_be_shown_is_answered_alike() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("file");
        seeddesk_atomic_file::write(&file, b"data").unwrap();
        let closed = scratch.path().join("closed");
        fs::create_dir_all(closed.join("folder")).unwrap();
        let answer = |path: &Path| {
            let mut request = Request::Show {
                service: wire::SERVICE.into(),
                version: wire::VERSION,
                kind: Kind::Folders,
                paths: vec![path.as_os_str().as_encoded_bytes().to_vec()],
                startup_id: String::new(),
                directory_handler: None,
            };
            prepare(&mut request, &|| Ok(None))
        };
        let refused = Err(NOT_SHOWN.to_owned());
        assert_eq!(answer(&file), refused, "a regular file");
        assert_eq!(answer(&file.join("below")), refused, "below a file");
        assert_eq!(answer(&scratch.path().join("missing")), refused);
        assert_eq!(answer(&closed.join("folder")), Ok(()));
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = answer(&closed.join("folder"));
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(unreadable, refused, "an unreadable folder");
    }
    #[test]
    fn explicit_broken_directory_choice_is_not_converted_to_explorer_fallback() {
        let scratch = tempfile::tempdir().unwrap();
        let mut request = Request::Show {
            service: wire::SERVICE.into(),
            version: wire::VERSION,
            kind: Kind::Folders,
            paths: vec![scratch.path().as_os_str().as_encoded_bytes().to_vec()],
            startup_id: String::new(),
            directory_handler: None,
        };
        prepare(&mut request, &|| {
            Ok(Some(DirectoryHandler::Unavailable {
                reason: "chosen manager is missing".into(),
            }))
        })
        .unwrap();
        assert!(matches!(
            request,
            Request::Show {
                directory_handler: Some(DirectoryHandler::Unavailable { .. }),
                ..
            }
        ));
    }
}

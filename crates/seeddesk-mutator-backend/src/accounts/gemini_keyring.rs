//! Host-side Antigravity (`agy`) OAuth credential lookup and synchronization.
//!
//! Added Gemini accounts always run with `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`,
//! storing their OAuth token in a private `0600` file inside their own profile.
//! The default CLI login may store its token either in that same file or in
//! `org.freedesktop.secrets` (`service=gemini`, `username=antigravity`).
//!
//! Reading or updating the host keyring happens strictly on the host side of
//! the sandbox boundary; the agent bwrap namespace never sees D-Bus or the
//! keyring socket.

use super::identity_digest;
use crate::sanitize_usage_text;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::{
    authentication::PrivateBytes,
    dbus::{
        Connection as SessionBus, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH,
        BUS_SERVICE, PROPERTIES_INTERFACE,
    },
    lock_diagnostics::HeldFlock,
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

const SECRET_SERVICE: &str = "org.freedesktop.secrets";
const SECRET_SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SECRET_SERVICE_INTERFACE: &str = "org.freedesktop.Secret.Service";
const SECRET_COLLECTION_INTERFACE: &str = "org.freedesktop.Secret.Collection";
const SECRET_ITEM_INTERFACE: &str = "org.freedesktop.Secret.Item";
const SECRET_PROMPT_INTERFACE: &str = "org.freedesktop.Secret.Prompt";
const SECRET_SESSION_INTERFACE: &str = "org.freedesktop.Secret.Session";
const NO_PROMPT: &str = "/";

const GEMINI_KEYRING_SERVICE: &str = "gemini";
const GEMINI_KEYRING_USERNAME: &str = "antigravity";
const GEMINI_KEYRING_SCHEMA: &str = "org.freedesktop.Secret.Generic";
const GEMINI_KEYRING_LABEL: &str = "Password for 'antigravity' on 'gemini'";
const SECRET_CONTENT_TYPE: &str = "text/plain";

/// Relative path from a Gemini profile's `.gemini` root to the file-backed
/// OAuth token `agy` writes when file token storage is enabled or when no
/// Secret Service is reachable.
pub const GEMINI_TOKEN_RELATIVE_PATH: &str = "antigravity-cli/antigravity-oauth-token";
pub use seeddesk_workflow::credential_mirror::GEMINI_TOKEN_FILE_NAME;
pub const MAX_GEMINI_TOKEN_BYTES: u64 = 1024 * 1024;

/// What one stored Antigravity OAuth token identifies: the Google account
/// email the person reads it by, and the digest of its normalized identity.
pub fn gemini_token_identity(bytes: &[u8]) -> Result<(String, Option<String>)> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).context("The Gemini account token is unreadable")?;
    let has_token = value
        .pointer("/token/access_token")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|token| !token.is_empty())
        || value
            .pointer("/token/refresh_token")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|token| !token.is_empty());
    ensure!(
        has_token,
        "Gemini has no active OAuth token stored on this profile"
    );
    let raw_email = value
        .get("id_token_email")
        .or_else(|| value.get("email"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|email| !email.is_empty());
    let label = raw_email
        .map(sanitize_usage_text)
        .filter(|email| !email.is_empty())
        .unwrap_or_else(|| "Gemini account".to_owned());
    let identity = raw_email.and_then(|email| identity_digest(&email.to_ascii_lowercase()));
    Ok((label, identity))
}

/// Read a bounded, private, non-symlinked token file.
pub fn read_gemini_token_file(path: &Path) -> Result<Option<PrivateBytes>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open the Gemini account token"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.len() <= MAX_GEMINI_TOKEN_BYTES,
        "The Gemini account token is not a bounded private file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_GEMINI_TOKEN_BYTES + 1)
        .read_to_end(&mut bytes)?;
    let bytes = PrivateBytes(bytes);
    ensure!(
        bytes.len() as u64 <= MAX_GEMINI_TOKEN_BYTES,
        "The Gemini account token is too large"
    );
    Ok(Some(bytes))
}

/// Atomically replace a file-backed token with mode `0600`.
pub fn write_gemini_token_file(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() as u64 <= MAX_GEMINI_TOKEN_BYTES,
        "The Gemini account token is too large"
    );
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context("create the Gemini token directory")?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    let mut replacement = seeddesk_atomic_file::Replacing::create_exact(path)?;
    replacement.write_all(bytes)?;
    replacement.commit()?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Read the default Gemini account's OAuth token, checking file storage first
/// and then the login session's Secret Service keyring.
pub fn read_default_gemini_token(default_home: &Path) -> Result<Option<PrivateBytes>> {
    #[cfg(test)]
    DEFAULT_TOKEN_READS.with(|reads| reads.set(reads.get() + 1));
    let file_path = default_gemini_token_file(default_home);
    if let Some(bytes) = read_gemini_token_file(&file_path)? {
        return Ok(Some(bytes));
    }
    if cfg!(any(test, feature = "test-support")) || force_file_token_storage() {
        return Ok(None);
    }
    let Some(socket) = session_bus_socket() else {
        return Ok(None);
    };
    let turn = super::AccountsStore::at(super::AccountProvider::Gemini, default_home.to_owned())
        .gemini_keyring_lock()?;
    read_keyring_token_on(&turn, &socket)
}

#[cfg(test)]
thread_local! {
    pub(crate) static DEFAULT_TOKEN_READS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

pub fn write_default_gemini_token(default_home: &Path, bytes: &[u8]) -> Result<()> {
    let file_path = default_gemini_token_file(default_home);
    if file_path.exists() || cfg!(any(test, feature = "test-support")) || force_file_token_storage()
    {
        return write_gemini_token_file(&file_path, bytes);
    }
    let Some(socket) = session_bus_socket() else {
        return write_gemini_token_file(&file_path, bytes);
    };
    let turn = super::AccountsStore::at(super::AccountProvider::Gemini, default_home.to_owned())
        .gemini_keyring_lock()?;
    write_keyring_token_on(&turn, &socket, bytes)
}

/// File path where `agy` reads/writes the default account token when file
/// token storage is active.
pub fn default_gemini_token_file(default_home: &Path) -> PathBuf {
    if !cfg!(any(test, feature = "test-support")) {
        if let Some(declared) = std::env::var_os("ANTIGRAVITY_APP_DATA_DIR") {
            let path = PathBuf::from(declared);
            if path.is_absolute() {
                return path.join(GEMINI_TOKEN_FILE_NAME);
            }
        }
    }
    default_home.join(GEMINI_TOKEN_RELATIVE_PATH)
}

fn force_file_token_storage() -> bool {
    std::env::var_os("AGY_CLI_FORCE_FILE_TOKEN_STORAGE").is_some_and(|value| {
        let value = value.to_string_lossy();
        value == "1" || value.eq_ignore_ascii_case("true")
    })
}

fn session_bus_socket() -> Option<PathBuf> {
    if let Some(address) = std::env::var_os("DBUS_SESSION_BUS_ADDRESS") {
        if let Some(path) = parse_dbus_unix_socket(&address.to_string_lossy()) {
            if path.exists() {
                return Some(path);
            }
        }
    }
    let uid = unsafe { libc::geteuid() };
    let fallback = PathBuf::from(format!("/run/user/{uid}/bus"));
    fallback.exists().then_some(fallback)
}

pub fn parse_dbus_unix_socket(address: &str) -> Option<PathBuf> {
    for entry in address.split(';') {
        let Some(rest) = entry.strip_prefix("unix:") else {
            continue;
        };
        for pair in rest.split(',') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            if key == "path" && !value.is_empty() {
                let decoded = percent_decode(value)?;
                let path = PathBuf::from(decoded);
                if path.is_absolute() {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hi = *bytes.get(index + 1)?;
            let lo = *bytes.get(index + 2)?;
            let pair = [hi, lo];
            let hex = std::str::from_utf8(&pair).ok()?;
            output.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).ok()
}

fn keyring_call(
    connection: &mut SessionBus,
    path: &str,
    interface: &str,
    member: &str,
    body: Vec<Value>,
) -> Result<seeddesk_core::dbus::PrivateMessage> {
    let serial = connection
        .send_private(Message::call(SECRET_SERVICE, path, interface, member).with_body(body))?;
    let reply = connection.await_private_reply(serial)?;
    if reply.kind == MessageKind::Error {
        let name = reply
            .error_name
            .as_deref()
            .unwrap_or("org.freedesktop.DBus.Error.Failed");
        bail!("Secret Service refused {member} ({name})");
    }
    Ok(reply)
}

fn open_plain_session(connection: &mut SessionBus) -> Result<String> {
    let reply = keyring_call(
        connection,
        SECRET_SERVICE_PATH,
        SECRET_SERVICE_INTERFACE,
        "OpenSession",
        vec![
            Value::Str("plain".to_owned()),
            Value::Variant(Box::new(Value::Str(String::new()))),
        ],
    )?;
    reply
        .body
        .get(1)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .context("Secret Service did not return a session path")
}

fn search_attributes() -> Value {
    Value::Array {
        element: "{ss}".to_owned(),
        items: vec![
            Value::DictEntry(
                Box::new(Value::Str("service".to_owned())),
                Box::new(Value::Str(GEMINI_KEYRING_SERVICE.to_owned())),
            ),
            Value::DictEntry(
                Box::new(Value::Str("username".to_owned())),
                Box::new(Value::Str(GEMINI_KEYRING_USERNAME.to_owned())),
            ),
        ],
    }
}

fn secret_struct(session: &str, bytes: &[u8]) -> Value {
    Value::Struct(vec![
        Value::ObjectPath(session.to_owned()),
        Value::Bytes(Vec::new()),
        Value::Bytes(bytes.to_vec()),
        Value::Str(SECRET_CONTENT_TYPE.to_owned()),
    ])
}

fn search_gemini_items(connection: &mut SessionBus) -> Result<(Vec<String>, Vec<String>)> {
    let reply = keyring_call(
        connection,
        SECRET_SERVICE_PATH,
        SECRET_SERVICE_INTERFACE,
        "SearchItems",
        vec![search_attributes()],
    )?;
    let extract = |index: usize| {
        reply
            .body
            .get(index)
            .and_then(Value::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    Ok((extract(0), extract(1)))
}

/// Drop closes the session and awaits the daemon's reply before closing the socket.
struct KeyringSession {
    connection: SessionBus,
    path: String,
}

impl KeyringSession {
    fn open(mut connection: SessionBus) -> Result<Self> {
        let path = open_plain_session(&mut connection)?;
        Ok(Self { connection, path })
    }
}

impl Drop for KeyringSession {
    fn drop(&mut self) {
        let _ = keyring_call(
            &mut self.connection,
            &self.path,
            SECRET_SESSION_INTERFACE,
            "Close",
            Vec::new(),
        );
    }
}

/// This process's one Secret Service session, kept for every later reading or
/// writing of Gemini's sign-in instead of a connection and session apiece.
///
/// Workaround for gnome-keyring-daemon 46.1: short-lived connections that open
/// a `plain` session and leave race in its `plain_negotiate` and
/// `gkd_secret_service_get_pkcs11_session`, and the daemon dies on an
/// assertion and restarts with every keyring locked. One long-lived session,
/// closed explicitly whenever it is given up, never gives it that pattern;
/// [`super::AccountsStore::gemini_keyring_lock`] keeps SeedDesk's processes
/// from overlapping theirs.
struct SharedKeyringSession {
    socket: Option<PathBuf>,
    session: Option<KeyringSession>,
}

static SHARED_KEYRING_SESSION: Mutex<SharedKeyringSession> = Mutex::new(SharedKeyringSession {
    socket: None,
    session: None,
});

/// Run `operation` on `slot`'s session (opening via `connect` if empty), closing and replacing it
/// once on failure because a restarted daemon forgets sessions or a lost bus closes the connection.
/// Returns `None` if no bus or Secret Service is reachable.
fn with_keyring_session<T>(
    slot: &mut Option<KeyringSession>,
    mut connect: impl FnMut() -> Result<SessionBus>,
    mut operation: impl FnMut(&mut KeyringSession) -> Result<T>,
) -> Result<Option<T>> {
    if let Some(session) = slot.as_mut() {
        match operation(session) {
            Ok(value) => return Ok(Some(value)),
            Err(_) => drop(slot.take()),
        }
    }
    let Ok(connection) = connect() else {
        return Ok(None);
    };
    let Ok(session) = KeyringSession::open(connection) else {
        return Ok(None);
    };
    let result = operation(slot.insert(session));
    if result.is_err() {
        drop(slot.take());
    }
    result.map(Some)
}

/// Run `operation` on this process's shared session with the Secret Service
/// on `socket`. The caller holds the cross-process keyring turn.
fn with_shared_keyring_session<T>(
    _turn: &HeldFlock,
    socket: &Path,
    operation: impl FnMut(&mut KeyringSession) -> Result<T>,
) -> Result<Option<T>> {
    let mut shared = SHARED_KEYRING_SESSION
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if shared.socket.as_deref() != Some(socket) {
        drop(shared.session.take());
        shared.socket = Some(socket.to_owned());
    }
    let uid = unsafe { libc::geteuid() };
    with_keyring_session(
        &mut shared.session,
        || SessionBus::open(socket, uid),
        operation,
    )
}

enum KeyringToken {
    Found(PrivateBytes),
    Missing,
    Locked,
}

fn read_keyring_token_in(session: &mut KeyringSession) -> Result<KeyringToken> {
    let (unlocked, locked) = search_gemini_items(&mut session.connection)?;
    let Some(item) = unlocked.first() else {
        return Ok(if locked.is_empty() {
            KeyringToken::Missing
        } else {
            KeyringToken::Locked
        });
    };
    let reply = keyring_call(
        &mut session.connection,
        item,
        SECRET_ITEM_INTERFACE,
        "GetSecret",
        vec![Value::ObjectPath(session.path.clone())],
    )?;
    let bytes = reply
        .body
        .first()
        .and_then(Value::as_struct)
        .and_then(|fields| fields.get(2))
        .and_then(Value::as_bytes)
        .context("Secret Service returned an unexpected secret shape")?;
    Ok(KeyringToken::Found(PrivateBytes(bytes)))
}

fn keyring_token_result(token: Option<KeyringToken>) -> Result<Option<PrivateBytes>> {
    match token {
        None | Some(KeyringToken::Missing) => Ok(None),
        Some(KeyringToken::Locked) => {
            bail!("The login keyring holding Gemini's sign-in is locked")
        }
        Some(KeyringToken::Found(bytes)) => {
            ensure!(
                bytes.len() as u64 <= MAX_GEMINI_TOKEN_BYTES,
                "The Gemini keyring token is too large"
            );
            Ok(Some(bytes))
        }
    }
}

fn read_keyring_token_on(turn: &HeldFlock, socket: &Path) -> Result<Option<PrivateBytes>> {
    keyring_token_result(with_shared_keyring_session(
        turn,
        socket,
        read_keyring_token_in,
    )?)
}

enum KeyringWrite {
    Stored,
    Locked,
}

fn write_keyring_token_in(session: &mut KeyringSession, bytes: &[u8]) -> Result<KeyringWrite> {
    let (unlocked, locked) = search_gemini_items(&mut session.connection)?;
    if let Some(item) = unlocked.first() {
        keyring_call(
            &mut session.connection,
            item,
            SECRET_ITEM_INTERFACE,
            "SetSecret",
            vec![secret_struct(&session.path, bytes)],
        )?;
        return Ok(KeyringWrite::Stored);
    }
    if !locked.is_empty() {
        return Ok(KeyringWrite::Locked);
    }
    let alias = keyring_call(
        &mut session.connection,
        SECRET_SERVICE_PATH,
        SECRET_SERVICE_INTERFACE,
        "ReadAlias",
        vec![Value::Str("default".to_owned())],
    )?;
    let collection = alias
        .body
        .first()
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty() && *path != NO_PROMPT)
        .context("The login keyring has no default collection")?
        .to_owned();
    let properties = Value::Array {
        element: "{sv}".to_owned(),
        items: vec![
            Value::DictEntry(
                Box::new(Value::Str("org.freedesktop.Secret.Item.Label".to_owned())),
                Box::new(Value::Variant(Box::new(Value::Str(
                    GEMINI_KEYRING_LABEL.to_owned(),
                )))),
            ),
            Value::DictEntry(
                Box::new(Value::Str(
                    "org.freedesktop.Secret.Item.Attributes".to_owned(),
                )),
                Box::new(Value::Variant(Box::new(Value::Array {
                    element: "{ss}".to_owned(),
                    items: vec![
                        Value::DictEntry(
                            Box::new(Value::Str("service".to_owned())),
                            Box::new(Value::Str(GEMINI_KEYRING_SERVICE.to_owned())),
                        ),
                        Value::DictEntry(
                            Box::new(Value::Str("username".to_owned())),
                            Box::new(Value::Str(GEMINI_KEYRING_USERNAME.to_owned())),
                        ),
                        Value::DictEntry(
                            Box::new(Value::Str("xdg:schema".to_owned())),
                            Box::new(Value::Str(GEMINI_KEYRING_SCHEMA.to_owned())),
                        ),
                    ],
                }))),
            ),
        ],
    };
    let reply = keyring_call(
        &mut session.connection,
        &collection,
        SECRET_COLLECTION_INTERFACE,
        "CreateItem",
        vec![
            properties,
            secret_struct(&session.path, bytes),
            Value::Bool(true),
        ],
    )?;
    if let Some(prompt) = reply
        .body
        .get(1)
        .and_then(Value::as_str)
        .filter(|prompt| !prompt.is_empty() && *prompt != NO_PROMPT)
    {
        let _ = keyring_call(
            &mut session.connection,
            prompt,
            SECRET_PROMPT_INTERFACE,
            "Dismiss",
            Vec::new(),
        );
        return Ok(KeyringWrite::Locked);
    }
    Ok(KeyringWrite::Stored)
}

fn keyring_write_result(written: Option<KeyringWrite>) -> Result<()> {
    match written {
        Some(KeyringWrite::Stored) => Ok(()),
        Some(KeyringWrite::Locked) => {
            bail!("The login keyring holding Gemini's sign-in is locked")
        }
        None => bail!("The login keyring could not be reached"),
    }
}

fn write_keyring_token_on(turn: &HeldFlock, socket: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() as u64 <= MAX_GEMINI_TOKEN_BYTES,
        "The Gemini keyring token is too large"
    );
    keyring_write_result(with_shared_keyring_session(turn, socket, |session| {
        write_keyring_token_in(session, bytes)
    })?)
}

/// Watches D-Bus signals without opening a Secret Service session, avoiding daemon crash/lock side
/// effects.
pub fn watch_keyring_changes() -> Result<Option<SessionBus>> {
    if cfg!(any(test, feature = "test-support")) || force_file_token_storage() {
        return Ok(None);
    }
    let Some(socket) = session_bus_socket() else {
        return Ok(None);
    };
    let uid = unsafe { libc::geteuid() };
    let mut connection = SessionBus::open(&socket, uid)?;
    subscribe_to_keyring_changes(&mut connection)?;
    Ok(Some(connection))
}

/// Ask the bus for the signals [`is_keyring_change`] recognizes.
pub fn subscribe_to_keyring_changes(connection: &mut SessionBus) -> Result<()> {
    for rule in [
        format!(
            "type='signal',sender='{SECRET_SERVICE}',interface='{SECRET_COLLECTION_INTERFACE}'"
        ),
        format!(
            "type='signal',sender='{BUS_SERVICE}',interface='{BUS_INTERFACE}',\
             member='NameOwnerChanged',arg0='{SECRET_SERVICE}'"
        ),
    ] {
        connection.send(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                .with_body(vec![Value::Str(rule)])
                .without_reply(),
        )?;
    }
    connection.flush()
}

/// Whether `message` says the keyring's items, or the program serving them,
/// may have changed.
pub fn is_keyring_change(message: &Message) -> bool {
    if message.kind != MessageKind::Signal {
        return false;
    }
    match (message.interface.as_deref(), message.member.as_deref()) {
        (
            Some(SECRET_COLLECTION_INTERFACE),
            Some("ItemCreated" | "ItemChanged" | "ItemDeleted"),
        ) => true,
        (Some(BUS_INTERFACE), Some("NameOwnerChanged")) => {
            message.body.first().and_then(Value::as_str) == Some(SECRET_SERVICE)
        }
        _ => false,
    }
}

/// Read-only check: must never D-Bus-activate org.freedesktop.secrets or trigger
/// Unlock/CreateItem/Prompt.
pub fn default_keyring_collection_locked() -> bool {
    if cfg!(any(test, feature = "test-support")) {
        return false;
    }
    let Some(socket) = session_bus_socket() else {
        return false;
    };
    default_keyring_collection_locked_on(&socket)
}

fn default_keyring_collection_locked_on(socket: &Path) -> bool {
    let uid = unsafe { libc::geteuid() };
    let Ok(mut connection) = SessionBus::open(socket, uid) else {
        return false;
    };
    default_keyring_collection_locked_with(|destination, path, interface, member, body| {
        let serial =
            connection.send(Message::call(destination, path, interface, member).with_body(body))?;
        connection.await_reply(serial)
    })
}

fn default_keyring_collection_locked_with(
    mut call: impl FnMut(&str, &str, &str, &str, Vec<Value>) -> Result<Message>,
) -> bool {
    let has_owner = call(
        BUS_SERVICE,
        BUS_PATH,
        BUS_INTERFACE,
        "NameHasOwner",
        vec![Value::Str(SECRET_SERVICE.to_owned())],
    )
    .ok()
    .and_then(|reply| reply.body.into_iter().next())
    .and_then(|value| match value {
        Value::Bool(owned) => Some(owned),
        _ => None,
    })
    .unwrap_or(false);
    if !has_owner {
        return false;
    }
    let alias = call(
        SECRET_SERVICE,
        SECRET_SERVICE_PATH,
        SECRET_SERVICE_INTERFACE,
        "ReadAlias",
        vec![Value::Str("default".to_owned())],
    )
    .ok()
    .and_then(|reply| reply.body.into_iter().next())
    .and_then(|value| match value {
        Value::ObjectPath(path) | Value::Str(path)
            if path.starts_with('/') && path != NO_PROMPT =>
        {
            Some(path)
        }
        _ => None,
    });
    let Some(collection) = alias else {
        return false;
    };
    call(
        SECRET_SERVICE,
        &collection,
        PROPERTIES_INTERFACE,
        "Get",
        vec![
            Value::Str(SECRET_COLLECTION_INTERFACE.to_owned()),
            Value::Str("Locked".to_owned()),
        ],
    )
    .ok()
    .and_then(|reply| reply.body.into_iter().next())
    .and_then(|value| match value {
        Value::Variant(inner) => match *inner {
            Value::Bool(locked) => Some(locked),
            _ => None,
        },
        Value::Bool(locked) => Some(locked),
        _ => None,
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::net::UnixStream, sync::Arc, thread};

    #[derive(Default)]
    struct FakeKeyring {
        secret: Option<Vec<u8>>,
        /// Sessions the service still knows; a restart forgets them all.
        sessions: Vec<String>,
        opened: usize,
        closed: Vec<String>,
        hang_up: bool,
    }

    fn serve_fake_keyring(mut peer: SessionBus, keyring: Arc<Mutex<FakeKeyring>>) {
        const ITEM: &str = "/org/freedesktop/secrets/collection/login/1";
        loop {
            peer.wait(None);
            let Ok(calls) = peer.receive() else {
                return;
            };
            for call in calls {
                let mut keyring = keyring.lock().unwrap();
                if std::mem::take(&mut keyring.hang_up) {
                    return;
                }
                let session_known = |keyring: &FakeKeyring, value: Option<&Value>| {
                    value
                        .and_then(Value::as_str)
                        .is_some_and(|path| keyring.sessions.iter().any(|known| known == path))
                };
                let reply = match call.member.as_deref().unwrap() {
                    "OpenSession" => {
                        keyring.opened += 1;
                        let path = format!("/org/freedesktop/secrets/session/{}", keyring.opened);
                        keyring.sessions.push(path.clone());
                        Message::reply_to(
                            &call,
                            vec![
                                Value::Variant(Box::new(Value::Str(String::new()))),
                                Value::ObjectPath(path),
                            ],
                        )
                    }
                    "Close" => {
                        let path = call.path.clone().unwrap();
                        assert_eq!(call.interface.as_deref(), Some(SECRET_SESSION_INTERFACE));
                        keyring.sessions.retain(|known| *known != path);
                        keyring.closed.push(path);
                        Message::reply_to(&call, Vec::new())
                    }
                    "SearchItems" => Message::reply_to(
                        &call,
                        vec![
                            Value::Array {
                                element: "o".to_owned(),
                                items: keyring
                                    .secret
                                    .iter()
                                    .map(|_| Value::ObjectPath(ITEM.to_owned()))
                                    .collect(),
                            },
                            Value::Array {
                                element: "o".to_owned(),
                                items: Vec::new(),
                            },
                        ],
                    ),
                    "GetSecret" if !session_known(&keyring, call.body.first()) => {
                        Message::error_to(
                            &call,
                            "org.freedesktop.Secret.Error.NoSession",
                            "no such session",
                        )
                    }
                    "GetSecret" => {
                        let session = call.body[0].clone();
                        Message::reply_to(
                            &call,
                            vec![Value::Struct(vec![
                                session,
                                Value::Bytes(Vec::new()),
                                Value::Bytes(keyring.secret.clone().unwrap()),
                                Value::Str(SECRET_CONTENT_TYPE.to_owned()),
                            ])],
                        )
                    }
                    "SetSecret" => {
                        let fields = call.body[0].as_struct().unwrap();
                        assert!(session_known(&keyring, fields.first()));
                        keyring.secret = fields[2].as_bytes();
                        Message::reply_to(&call, Vec::new())
                    }
                    other => panic!("unexpected Secret Service call {other}"),
                };
                drop(keyring);
                peer.send(reply).unwrap();
                peer.flush().unwrap();
            }
        }
    }

    fn fake_connector<'a>(
        keyring: &'a Arc<Mutex<FakeKeyring>>,
        servers: &'a mut Vec<thread::JoinHandle<()>>,
    ) -> impl FnMut() -> Result<SessionBus> + 'a {
        move || {
            let (client, server) = UnixStream::pair()?;
            let server = SessionBus::from_peer(server)?;
            let keyring = keyring.clone();
            servers.push(thread::spawn(move || serve_fake_keyring(server, keyring)));
            SessionBus::from_peer(client)
        }
    }

    fn read_token(
        slot: &mut Option<KeyringSession>,
        connect: impl FnMut() -> Result<SessionBus>,
    ) -> Option<Vec<u8>> {
        keyring_token_result(with_keyring_session(slot, connect, read_keyring_token_in).unwrap())
            .unwrap()
            .map(|bytes| bytes.0.clone())
    }

    #[test]
    fn keyring_readings_and_writings_share_one_session_and_close_it() {
        let keyring = Arc::new(Mutex::new(FakeKeyring {
            secret: Some(b"first".to_vec()),
            ..FakeKeyring::default()
        }));
        let mut servers = Vec::new();
        let mut slot = None;
        for _ in 0..3 {
            assert_eq!(
                read_token(&mut slot, fake_connector(&keyring, &mut servers)),
                Some(b"first".to_vec())
            );
        }
        keyring_write_result(
            with_keyring_session(
                &mut slot,
                fake_connector(&keyring, &mut servers),
                |session| write_keyring_token_in(session, b"second"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_token(&mut slot, fake_connector(&keyring, &mut servers)),
            Some(b"second".to_vec())
        );
        assert_eq!(servers.len(), 1, "every call reuses one connection");
        assert_eq!(keyring.lock().unwrap().opened, 1, "one OpenSession only");
        assert!(keyring.lock().unwrap().closed.is_empty());

        // Giving the session up closes it, answered, before the socket ends.
        drop(slot.take());
        assert_eq!(
            keyring.lock().unwrap().closed,
            ["/org/freedesktop/secrets/session/1"]
        );
        for server in servers {
            server.join().unwrap();
        }
    }

    #[test]
    fn keyring_session_reconnects_once_after_a_hang_up_or_a_restarted_service() {
        let keyring = Arc::new(Mutex::new(FakeKeyring {
            secret: Some(b"token".to_vec()),
            ..FakeKeyring::default()
        }));
        let mut servers = Vec::new();
        let mut slot = None;
        assert_eq!(
            read_token(&mut slot, fake_connector(&keyring, &mut servers)),
            Some(b"token".to_vec())
        );

        keyring.lock().unwrap().hang_up = true;
        assert_eq!(
            read_token(&mut slot, fake_connector(&keyring, &mut servers)),
            Some(b"token".to_vec())
        );
        assert_eq!(servers.len(), 2);
        assert_eq!(keyring.lock().unwrap().opened, 2);

        // A restarted service forgot every session: the stale one is closed
        // and replaced by one fresh session on a fresh connection.
        keyring.lock().unwrap().sessions.clear();
        assert_eq!(
            read_token(&mut slot, fake_connector(&keyring, &mut servers)),
            Some(b"token".to_vec())
        );
        assert_eq!(servers.len(), 3);
        assert_eq!(keyring.lock().unwrap().opened, 3);
        assert_eq!(
            keyring.lock().unwrap().closed,
            ["/org/freedesktop/secrets/session/2"]
        );

        assert_eq!(
            read_token(&mut slot, fake_connector(&keyring, &mut servers)),
            Some(b"token".to_vec())
        );
        assert_eq!(servers.len(), 3);
        assert_eq!(keyring.lock().unwrap().opened, 3);
        drop(slot.take());
        assert_eq!(
            keyring.lock().unwrap().closed,
            [
                "/org/freedesktop/secrets/session/2",
                "/org/freedesktop/secrets/session/3"
            ]
        );
        for server in servers {
            server.join().unwrap();
        }
    }

    #[test]
    fn keyring_change_signals_are_recognized_and_others_ignored() {
        let changed = Message::signal(
            "/org/freedesktop/secrets/collection/login",
            SECRET_COLLECTION_INTERFACE,
            "ItemChanged",
        )
        .with_body(vec![Value::ObjectPath("/item".to_owned())]);
        assert!(is_keyring_change(&changed));
        let restarted =
            Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
                Value::Str(SECRET_SERVICE.to_owned()),
                Value::Str(":1.1".to_owned()),
                Value::Str(":1.2".to_owned()),
            ]);
        assert!(is_keyring_change(&restarted));
        let unrelated =
            Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
                Value::Str("org.example.Other".to_owned()),
                Value::Str(String::new()),
                Value::Str(":1.3".to_owned()),
            ]);
        assert!(!is_keyring_change(&unrelated));
        assert!(!is_keyring_change(&Message::signal(
            BUS_PATH,
            BUS_INTERFACE,
            "NameAcquired"
        )));
    }

    #[test]
    fn parses_dbus_unix_socket_paths_and_percent_escapes() {
        assert_eq!(
            parse_dbus_unix_socket("unix:path=/run/user/1000/bus"),
            Some(PathBuf::from("/run/user/1000/bus"))
        );
        assert_eq!(
            parse_dbus_unix_socket("unix:path=/tmp/my%20bus/sock,guid=1234"),
            Some(PathBuf::from("/tmp/my bus/sock"))
        );
        assert_eq!(parse_dbus_unix_socket("unix:abstract=/tmp/bus"), None);
        assert_eq!(parse_dbus_unix_socket("unix:path=relative/bus"), None);
    }

    #[test]
    fn extracts_email_and_case_insensitive_digest_from_stored_token() {
        let first = br#"{"auth_method":"oauth","id_token_email":"Alice@Example.com","token":{"access_token":"tok","refresh_token":"ref"}}"#;
        let second = br#"{"auth_method":"oauth","id_token_email":"alice@example.com","token":{"refresh_token":"ref2"}}"#;
        let (label_a, id_a) = gemini_token_identity(first).unwrap();
        let (label_b, id_b) = gemini_token_identity(second).unwrap();
        assert_eq!(label_a, "Alice@Example.com");
        assert_eq!(label_b, "alice@example.com");
        assert!(id_a.is_some());
        assert_eq!(id_a, id_b);
        assert!(gemini_token_identity(br#"{"id_token_email":"a@b.c","token":{}}"#).is_err());
    }

    #[test]
    fn default_keyring_lock_probe_never_activates_or_prompts_and_reads_locked_state() {
        let mut called_secrets = false;
        assert!(!default_keyring_collection_locked_with(
            |destination, _, _, member, _| {
                if destination == SECRET_SERVICE {
                    called_secrets = true;
                }
                assert_eq!(member, "NameHasOwner");
                Ok(Message::reply_to(
                    &Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "NameHasOwner"),
                    vec![Value::Bool(false)],
                ))
            }
        ));
        assert!(
            !called_secrets,
            "absent Secret Service must not be D-Bus-activated"
        );

        for (alias, locked, expected) in [
            ("/", true, false),
            ("/org/freedesktop/secrets/collection/login", false, false),
            ("/org/freedesktop/secrets/collection/login", true, true),
        ] {
            let mut seen = Vec::new();
            let actual = default_keyring_collection_locked_with(
                |destination, path, interface, member, _| {
                    seen.push((destination.to_owned(), path.to_owned(), member.to_owned()));
                    let body = match member {
                        "NameHasOwner" => vec![Value::Bool(true)],
                        "ReadAlias" => vec![Value::ObjectPath(alias.to_owned())],
                        "Get" => {
                            assert_eq!(interface, PROPERTIES_INTERFACE);
                            assert_eq!(path, alias);
                            vec![Value::Variant(Box::new(Value::Bool(locked)))]
                        }
                        other => panic!("unexpected non-read-only call {other}"),
                    };
                    Ok(Message::reply_to(
                        &Message::call(destination, path, interface, member),
                        body,
                    ))
                },
            );
            assert_eq!(actual, expected, "alias={alias} locked={locked}");
            assert!(seen.iter().all(|(_, _, member)| matches!(
                member.as_str(),
                "NameHasOwner" | "ReadAlias" | "Get"
            )));
        }
    }
}

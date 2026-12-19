//! Stateless org.freedesktop.secrets client: uses "plain" session (unix socket stays in user's
//! runtime dir between user's own processes) and refuses interactive prompts (prompter draws on the
//! login VT, invisible from this VT; "/" means unlocked). Never sends keyring passwords; locked
//! keyrings return Failure::Locked.

use crate::dbus::{Connection, Error, Message, NoCalls, Value};

pub const SERVICE: &str = "org.freedesktop.secrets";
pub const SERVICE_PATH: &str = "/org/freedesktop/secrets";
pub const SERVICE_INTERFACE: &str = "org.freedesktop.Secret.Service";
pub const COLLECTION_INTERFACE: &str = "org.freedesktop.Secret.Collection";
pub const ITEM_INTERFACE: &str = "org.freedesktop.Secret.Item";
pub const PROMPT_INTERFACE: &str = "org.freedesktop.Secret.Prompt";
pub const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

pub const NO_PROMPT: &str = "/";
pub const DEFAULT_ALIAS: &str = "default";

pub const ITEM_LABEL_PROPERTY: &str = "org.freedesktop.Secret.Item.Label";
pub const ITEM_ATTRIBUTES_PROPERTY: &str = "org.freedesktop.Secret.Item.Attributes";

pub const CONTENT_TYPE: &str = "text/plain";

/// Wipe the exact owned text buffer before a client discards a secret.
/// This is best effort for copies the caller owns, not an allocator or swap
/// guarantee. The application crates cannot depend on the desktop core.
pub fn wipe_text(secret: &mut String) {
    seeddesk_private_text::wipe_text(secret);
}

/// Deliberately closed error set: raw Secret Service D-Bus dotted error names and programmer
/// messages are never surfaced directly to users.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    NoService,
    Locked,
    Unsupported,
    Missing,
    /// Unused by this client (no call sends a password); kept for existing app callers.
    WrongPassword,
    Unreachable,
    Refused,
}

pub type Result<T> = std::result::Result<T, Failure>;

impl Failure {
    /// A complete context-neutral failure, retained explicitly for live locale changes.
    pub fn owned_message(self) -> crate::regional::OwnedMessage {
        crate::localization::owned(
            match self {
                Self::NoService => "keyring.no_service",
                Self::Locked => "keyring.locked",
                Self::Unsupported => "keyring.unsupported",
                Self::Missing => "keyring.missing",
                Self::WrongPassword => "keyring.wrong_password",
                Self::Unreachable => "keyring.unreachable",
                Self::Refused => "keyring.refused",
            },
            &[],
            None,
        )
    }

    /// Formats a user-facing error sentence with next steps; `attempt` must complete "could not …"
    /// (e.g. "delete that item").
    #[must_use]
    pub fn sentence(self, attempt: &str) -> String {
        if crate::regional::preferences().language != crate::regional::Language::English {
            return crate::regional::render_message(&self.owned_message()).unwrap_or_default();
        }
        match self {
            Self::NoService => NO_SERVICE_LINE.to_owned(),
            Self::Locked => {
                format!(
                    "Could not {attempt}: the keyring is locked. Log out and log in again to open it."
                )
            }
            Self::Unsupported => UNSUPPORTED_LINE.to_owned(),
            Self::Missing => format!(
                "Could not {attempt}: it is not in the keyring any more. The list has been read again."
            ),
            Self::WrongPassword => "That is not the password of this keyring.".to_owned(),
            Self::Unreachable => {
                format!("Could not {attempt}: the keyring stopped answering. Try again.")
            }
            Self::Refused => format!("Could not {attempt}: the keyring would not."),
        }
    }
}

pub const NO_SERVICE_LINE: &str =
    "No keyring is available on this machine. Log in to a session that opens one, and this window \
     will show what is in it.";
pub const UNSUPPORTED_LINE: &str =
    "This keyring service does not offer that here. Everything else on this window still works.";

fn classify(error: &Error) -> Failure {
    let Some(name) = error.remote_name() else {
        return Failure::Unreachable;
    };
    match name {
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner"
        | "org.freedesktop.DBus.Error.Spawn.ServiceNotFound" => Failure::NoService,
        "org.freedesktop.DBus.Error.UnknownMethod"
        | "org.freedesktop.DBus.Error.UnknownInterface"
        | "org.freedesktop.DBus.Error.UnknownObject"
        | "org.freedesktop.DBus.Error.NotSupported" => Failure::Unsupported,
        "org.freedesktop.Secret.Error.IsLocked" => Failure::Locked,
        "org.freedesktop.Secret.Error.NoSuchObject" => Failure::Missing,
        _ => Failure::Refused,
    }
}

fn ask(
    connection: &mut Connection,
    path: &str,
    interface: &str,
    member: &str,
    body: Vec<Value>,
) -> Result<Message> {
    connection
        .call(
            Message::call(SERVICE, path, interface, member, body),
            &mut NoCalls,
        )
        .map_err(|error| classify(&error))
}

fn property(connection: &mut Connection, path: &str, interface: &str, name: &str) -> Result<Value> {
    let reply = ask(
        connection,
        path,
        PROPERTIES_INTERFACE,
        "Get",
        vec![
            Value::Str(interface.to_owned()),
            Value::Str(name.to_owned()),
        ],
    )?;
    reply
        .body
        .into_iter()
        .next()
        .ok_or(Failure::Unreachable)
        .map(|value| match value {
            Value::Variant(inner) => *inner,
            other => other,
        })
}

fn set_property(
    connection: &mut Connection,
    path: &str,
    interface: &str,
    name: &str,
    value: Value,
) -> Result<()> {
    ask(
        connection,
        path,
        PROPERTIES_INTERFACE,
        "Set",
        vec![
            Value::Str(interface.to_owned()),
            Value::Str(name.to_owned()),
            Value::Variant(Box::new(value)),
        ],
    )?;
    Ok(())
}

fn paths(value: &Value) -> Vec<String> {
    value
        .as_items()
        .unwrap_or_default()
        .iter()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn path_of(reply: &Message, at: usize) -> Option<String> {
    reply
        .body
        .get(at)
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty() && *path != NO_PROMPT)
        .map(str::to_owned)
}

/// Dismiss prompts so the login session's prompter does not stall invisibly on another VT.
fn refuse_prompt(connection: &mut Connection, reply: &Message, at: usize) -> Result<()> {
    let Some(prompt) = path_of(reply, at) else {
        return Ok(());
    };
    let _ = ask(connection, &prompt, PROMPT_INTERFACE, "Dismiss", Vec::new());
    Err(Failure::Locked)
}

pub fn open_session(connection: &mut Connection) -> Result<String> {
    let reply = ask(
        connection,
        SERVICE_PATH,
        SERVICE_INTERFACE,
        "OpenSession",
        vec![
            Value::Str("plain".to_owned()),
            Value::Variant(Box::new(Value::Str(String::new()))),
        ],
    )?;
    // The first field is the service's own half of an agreement this plain
    // session does not make; the session's path is the second.
    reply
        .body
        .get(1)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(Failure::Unreachable)
}

fn secret_value(session: &str, secret: &str) -> Value {
    secret_bytes(session, secret.as_bytes(), CONTENT_TYPE)
}

/// Extracts UTF-8 secret text from field 2; returns None for non-UTF-8 binary secrets (certs/keys)
/// so lossy decoding cannot cause corrupted writebacks.
fn secret_text(value: &Value) -> Option<String> {
    let bytes = value.as_items()?.get(2)?.as_bytes()?;
    String::from_utf8(bytes).ok()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CollectionFacts {
    pub path: String,
    pub label: String,
    pub locked: bool,
    pub created: i64,
    pub modified: i64,
}

/// One item, as the window lists and shows it. Never its secret: that is one
/// call of its own, made only when somebody asks to see it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemFacts {
    pub path: String,
    pub label: String,
    pub attributes: Vec<(String, String)>,
    pub locked: bool,
    pub created: i64,
    pub modified: i64,
}

pub fn collections(connection: &mut Connection) -> Result<Vec<String>> {
    property(connection, SERVICE_PATH, SERVICE_INTERFACE, "Collections").map(|value| paths(&value))
}

pub fn default_collection(connection: &mut Connection) -> Result<Option<String>> {
    match ask(
        connection,
        SERVICE_PATH,
        SERVICE_INTERFACE,
        "ReadAlias",
        vec![Value::Str(DEFAULT_ALIAS.to_owned())],
    ) {
        Ok(reply) => Ok(path_of(&reply, 0)),
        // A service with no default keyring says so in several ways; none of
        // them is a reason to refuse to list what it does have.
        Err(Failure::Missing | Failure::Refused | Failure::Unsupported) => Ok(None),
        Err(other) => Err(other),
    }
}

pub fn set_default(connection: &mut Connection, collection: &str) -> Result<()> {
    ask(
        connection,
        SERVICE_PATH,
        SERVICE_INTERFACE,
        "SetAlias",
        vec![
            Value::Str(DEFAULT_ALIAS.to_owned()),
            Value::ObjectPath(collection.to_owned()),
        ],
    )?;
    Ok(())
}

pub fn collection_facts(connection: &mut Connection, path: &str) -> Result<CollectionFacts> {
    let reply = ask(
        connection,
        path,
        PROPERTIES_INTERFACE,
        "GetAll",
        vec![Value::Str(COLLECTION_INTERFACE.to_owned())],
    )?;
    let all = reply.body.first().ok_or(Failure::Unreachable)?;
    Ok(CollectionFacts {
        path: path.to_owned(),
        label: all
            .entry("Label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        locked: all
            .entry("Locked")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        created: instant(all.entry("Created")),
        modified: instant(all.entry("Modified")),
    })
}

pub fn items(connection: &mut Connection, collection: &str) -> Result<Vec<String>> {
    property(connection, collection, COLLECTION_INTERFACE, "Items").map(|value| paths(&value))
}

pub fn item_facts(connection: &mut Connection, path: &str) -> Result<ItemFacts> {
    let reply = ask(
        connection,
        path,
        PROPERTIES_INTERFACE,
        "GetAll",
        vec![Value::Str(ITEM_INTERFACE.to_owned())],
    )?;
    let all = reply.body.first().ok_or(Failure::Unreachable)?;
    Ok(ItemFacts {
        path: path.to_owned(),
        label: all
            .entry("Label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        attributes: all
            .entry("Attributes")
            .map(Value::as_pairs)
            .unwrap_or_default(),
        locked: all
            .entry("Locked")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        created: instant(all.entry("Created")),
        modified: instant(all.entry("Modified")),
    })
}

fn instant(value: Option<&Value>) -> i64 {
    value
        .and_then(Value::as_u64)
        .and_then(|seconds| i64::try_from(seconds).ok())
        .unwrap_or(0)
}

pub fn secret(connection: &mut Connection, session: &str, item: &str) -> Result<String> {
    let reply = ask(
        connection,
        item,
        ITEM_INTERFACE,
        "GetSecret",
        vec![Value::ObjectPath(session.to_owned())],
    )?;
    reply
        .body
        .first()
        .and_then(secret_text)
        .ok_or(Failure::Refused)
}

pub fn set_secret(
    connection: &mut Connection,
    session: &str,
    item: &str,
    value: &str,
) -> Result<()> {
    ask(
        connection,
        item,
        ITEM_INTERFACE,
        "SetSecret",
        vec![secret_value(session, value)],
    )?;
    Ok(())
}

pub fn set_item_label(connection: &mut Connection, item: &str, label: &str) -> Result<()> {
    set_property(
        connection,
        item,
        ITEM_INTERFACE,
        "Label",
        Value::Str(label.to_owned()),
    )
}

pub fn set_item_attributes(
    connection: &mut Connection,
    item: &str,
    attributes: &[(String, String)],
) -> Result<()> {
    set_property(
        connection,
        item,
        ITEM_INTERFACE,
        "Attributes",
        Value::pairs(attributes.iter().cloned()),
    )
}

/// Incremental attribute delta: sending only changed keys preserves concurrent attribute edits made
/// by other writers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttributeChange {
    Set {
        key: String,
        value: String,
    },
    /// Add an attribute that must not be stored yet, such as a new or renamed
    /// one: an attribute somebody else stored under that name is never
    /// overwritten by it.
    Add {
        key: String,
        value: String,
    },
    Remove {
        key: String,
    },
}

impl AttributeChange {
    #[must_use]
    pub fn key(&self) -> &str {
        match self {
            Self::Set { key, .. } | Self::Add { key, .. } | Self::Remove { key } => key,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Merged {
    /// Every attribute the item is to hold, in the stored order with new
    /// ones after.
    Attributes(Vec<(String, String)>),
    /// An added attribute's name is already stored, so nothing is written.
    Occupied(String),
}

/// Apply `changes` to the attributes an item holds now. Removals come first,
/// so a renamed attribute can take the name another one just gave up.
#[must_use]
pub fn merge_attributes(current: &[(String, String)], changes: &[AttributeChange]) -> Merged {
    let mut merged = current.to_vec();
    for change in changes {
        if let AttributeChange::Remove { key } = change {
            merged.retain(|(held, _)| held != key);
        }
    }
    for change in changes {
        if let AttributeChange::Set { key, value } = change {
            match merged.iter_mut().find(|(held, _)| held == key) {
                Some(entry) => entry.1.clone_from(value),
                None => merged.push((key.clone(), value.clone())),
            }
        }
    }
    for change in changes {
        if let AttributeChange::Add { key, value } = change {
            if merged.iter().any(|(held, _)| held == key) {
                return Merged::Occupied(key.clone());
            }
            merged.push((key.clone(), value.clone()));
        }
    }
    Merged::Attributes(merged)
}

/// Non-atomic read-modify-write (Secret Service only supports full replacement); concurrent writers
/// on the same item must serialize.
pub fn patch_item_attributes(
    connection: &mut Connection,
    item: &str,
    changes: &[AttributeChange],
) -> Result<Merged> {
    let current = item_facts(connection, item)?.attributes;
    let merged = merge_attributes(&current, changes);
    if let Merged::Attributes(attributes) = &merged {
        if *attributes != current {
            set_item_attributes(connection, item, attributes)?;
        }
    }
    Ok(merged)
}

pub fn create_item(
    connection: &mut Connection,
    collection: &str,
    session: &str,
    label: &str,
    attributes: &[(String, String)],
    value: &str,
) -> Result<String> {
    let properties = Value::options([
        (ITEM_LABEL_PROPERTY.to_owned(), Value::Str(label.to_owned())),
        (
            ITEM_ATTRIBUTES_PROPERTY.to_owned(),
            Value::pairs(attributes.iter().cloned()),
        ),
    ]);
    let reply = ask(
        connection,
        collection,
        COLLECTION_INTERFACE,
        "CreateItem",
        vec![properties, secret_value(session, value), Value::Bool(false)],
    )?;
    refuse_prompt(connection, &reply, 1)?;
    path_of(&reply, 0).ok_or(Failure::Refused)
}

pub fn delete_item(connection: &mut Connection, item: &str) -> Result<()> {
    let reply = ask(connection, item, ITEM_INTERFACE, "Delete", Vec::new())?;
    refuse_prompt(connection, &reply, 0)
}

pub fn delete_collection(connection: &mut Connection, collection: &str) -> Result<()> {
    let reply = ask(
        connection,
        collection,
        COLLECTION_INTERFACE,
        "Delete",
        Vec::new(),
    )?;
    refuse_prompt(connection, &reply, 0)
}

pub fn lock(connection: &mut Connection, collection: &str) -> Result<()> {
    let reply = ask(
        connection,
        SERVICE_PATH,
        SERVICE_INTERFACE,
        "Lock",
        vec![Value::Array {
            element: "o".to_owned(),
            items: vec![Value::ObjectPath(collection.to_owned())],
        }],
    )?;
    refuse_prompt(connection, &reply, 1)
}

#[must_use]
pub fn is_change_signal(interface: &str, member: &str) -> bool {
    matches!(
        (interface, member),
        (
            SERVICE_INTERFACE,
            "CollectionCreated" | "CollectionDeleted" | "CollectionChanged"
        ) | (
            COLLECTION_INTERFACE,
            "ItemCreated" | "ItemDeleted" | "ItemChanged"
        )
    )
}

/// Omit sender from match rules because SeedDesk's keyring bridge uses a different connection name.
#[must_use]
pub fn change_signal_matches() -> [String; 2] {
    [
        format!("type='signal',interface='{SERVICE_INTERFACE}'"),
        format!("type='signal',interface='{COLLECTION_INTERFACE}'"),
    ]
}

/// A secret's stable identity. Schema and key attribute are chosen by the app,
/// never from its directory. Existing schemas can therefore be retained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretId {
    pub schema: String,
    pub key_attribute: String,
    pub key: String,
}

impl SecretId {
    pub fn new(schema: &str, key_attribute: &str, key: &str) -> Self {
        Self {
            schema: schema.to_owned(),
            key_attribute: key_attribute.to_owned(),
            key: key.to_owned(),
        }
    }

    fn attributes(&self, metadata: &[(String, String)]) -> Result<Vec<(String, String)>> {
        if self.schema.is_empty()
            || self.key_attribute.is_empty()
            || self.key_attribute == "xdg:schema"
            || self.key.is_empty()
        {
            return Err(Failure::Refused);
        }
        let mut attributes = vec![
            ("xdg:schema".to_owned(), self.schema.clone()),
            (self.key_attribute.clone(), self.key.clone()),
        ];
        if metadata
            .iter()
            .any(|(name, _)| name == "xdg:schema" || name == &self.key_attribute)
        {
            return Err(Failure::Refused);
        }
        attributes.extend_from_slice(metadata);
        Ok(attributes)
    }
}

/// An application's connection and plain session. All calls are bounded and
/// synchronous; use it on a worker rather than the thread that draws.
pub struct Keyring {
    connection: Connection,
    session: String,
}

pub const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
pub const DEFAULT_ALIAS_PATH: &str = "/org/freedesktop/secrets/aliases/default";

impl Keyring {
    pub fn open() -> Result<Self> {
        Self::on(Connection::session().map_err(|_| Failure::NoService)?)
    }

    pub fn on(mut connection: Connection) -> Result<Self> {
        connection
            .set_read_timeout(CALL_TIMEOUT)
            .map_err(|_| Failure::Unreachable)?;
        let session = open_session(&mut connection)?;
        Ok(Self {
            connection,
            session,
        })
    }

    /// Store bytes, replacing the item with this identity. Metadata is visible
    /// to a managing view and cannot override the identity attributes.
    pub fn store(
        &mut self,
        id: &SecretId,
        label: &str,
        metadata: &[(String, String)],
        bytes: &[u8],
        content_type: &str,
    ) -> Result<()> {
        let attributes = id.attributes(metadata)?;
        let (unlocked, locked) = self.search(id)?;
        if !locked.is_empty() {
            return Err(Failure::Locked);
        }
        if let Some(item) = unlocked.first() {
            // Secret Service's replace flag matches the full attribute set, so match on stable
            // identity first.
            ask(
                &mut self.connection,
                item,
                ITEM_INTERFACE,
                "SetSecret",
                vec![secret_bytes(&self.session, bytes, content_type)],
            )?;
            set_item_label(&mut self.connection, item, label)?;
            set_item_attributes(&mut self.connection, item, &attributes)?;
            return Ok(());
        }
        let collection = default_collection(&mut self.connection)?
            .unwrap_or_else(|| DEFAULT_ALIAS_PATH.to_owned());
        let properties = Value::options([
            (ITEM_LABEL_PROPERTY.to_owned(), Value::Str(label.to_owned())),
            (
                ITEM_ATTRIBUTES_PROPERTY.to_owned(),
                Value::pairs(attributes),
            ),
        ]);
        let value = secret_bytes(&self.session, bytes, content_type);
        let reply = ask(
            &mut self.connection,
            &collection,
            COLLECTION_INTERFACE,
            "CreateItem",
            vec![properties, value, Value::Bool(true)],
        )?;
        refuse_prompt(&mut self.connection, &reply, 1)?;
        path_of(&reply, 0).ok_or(Failure::Unreachable)?;
        Ok(())
    }

    pub fn store_text(
        &mut self,
        id: &SecretId,
        label: &str,
        metadata: &[(String, String)],
        text: &str,
    ) -> Result<()> {
        self.store(id, label, metadata, text.as_bytes(), CONTENT_TYPE)
    }

    pub fn read(&mut self, id: &SecretId) -> Result<Vec<u8>> {
        let (unlocked, locked) = self.search(id)?;
        let item = unlocked.first().ok_or(if locked.is_empty() {
            Failure::Missing
        } else {
            Failure::Locked
        })?;
        let reply = ask(
            &mut self.connection,
            item,
            ITEM_INTERFACE,
            "GetSecret",
            vec![Value::ObjectPath(self.session.clone())],
        )?;
        reply
            .body
            .first()
            .and_then(Value::as_items)
            .and_then(|fields| fields.get(2))
            .and_then(Value::as_bytes)
            .ok_or(Failure::Unreachable)
    }

    pub fn read_text(&mut self, id: &SecretId) -> Result<String> {
        String::from_utf8(self.read(id)?).map_err(|_| Failure::Refused)
    }

    /// Removing a missing secret succeeds. Locked matches prevent a partial
    /// removal from being reported as successful.
    pub fn remove(&mut self, id: &SecretId) -> Result<()> {
        let (unlocked, locked) = self.search(id)?;
        if !locked.is_empty() {
            return Err(Failure::Locked);
        }
        for item in unlocked {
            delete_item(&mut self.connection, &item)?;
        }
        Ok(())
    }

    fn search(&mut self, id: &SecretId) -> Result<(Vec<String>, Vec<String>)> {
        let reply = ask(
            &mut self.connection,
            SERVICE_PATH,
            SERVICE_INTERFACE,
            "SearchItems",
            vec![Value::pairs(id.attributes(&[])?)],
        )?;
        let first = reply
            .body
            .first()
            .and_then(Value::as_items)
            .ok_or(Failure::Unreachable)?;
        let second = reply
            .body
            .get(1)
            .and_then(Value::as_items)
            .ok_or(Failure::Unreachable)?;
        let read = |items: &[Value]| {
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .filter(|path| path.starts_with('/') && *path != NO_PROMPT)
                        .map(str::to_owned)
                        .ok_or(Failure::Unreachable)
                })
                .collect::<Result<Vec<_>>>()
        };
        Ok((read(first)?, read(second)?))
    }
}

fn secret_bytes(session: &str, bytes: &[u8], content_type: &str) -> Value {
    Value::Struct(vec![
        Value::ObjectPath(session.to_owned()),
        Value::bytes(&[]),
        Value::bytes(bytes),
        Value::Str(content_type.to_owned()),
    ])
}

#[cfg(test)]
mod tests {
    #[test]
    fn discarded_text_secret_is_zeroed_before_its_buffer_is_released() {
        let mut secret = String::from("synthetic password");
        let length = secret.len();
        let capacity = secret.capacity();
        super::wipe_text(&mut secret);
        assert!(secret.is_empty());
        assert_eq!(secret.capacity(), capacity);
        // SAFETY: clear preserves the allocation; every byte of this original
        // initialized region was overwritten before the length became zero.
        let erased = unsafe { std::slice::from_raw_parts(secret.as_ptr(), length) };
        assert!(erased.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn public_text_wipe_clears_without_reallocating() {
        let mut secret = String::from("synthetic é 🔒 password");
        let capacity = secret.capacity();
        let allocation = secret.as_ptr();
        super::wipe_text(&mut secret);
        assert!(secret.is_empty());
        assert_eq!(secret.capacity(), capacity);
        assert_eq!(secret.as_ptr(), allocation);
    }

    use super::{
        classify, instant, is_change_signal, path_of, secret_text, secret_value, Failure, NO_PROMPT,
    };
    use crate::dbus::{Error, Message, Value, MESSAGE_TYPE_METHOD_RETURN};

    fn reply(body: Vec<Value>) -> Message {
        Message {
            kind: MESSAGE_TYPE_METHOD_RETURN,
            flags: 0,
            serial: 1,
            path: None,
            interface: None,
            member: None,
            error_name: None,
            reply_serial: Some(1),
            destination: None,
            sender: None,
            body,
        }
    }

    fn remote(name: &str) -> Error {
        Error::Remote {
            name: name.to_owned(),
            text: "a sentence written for a programmer".to_owned(),
        }
    }

    #[test]
    fn a_failure_is_a_sentence_with_no_machine_names_in_it() {
        for failure in [
            Failure::NoService,
            Failure::Locked,
            Failure::Unsupported,
            Failure::Missing,
            Failure::WrongPassword,
            Failure::Unreachable,
            Failure::Refused,
        ] {
            let sentence = failure.sentence("delete that item");
            assert!(!sentence.is_empty());
            for forbidden in [
                "org.freedesktop",
                "org.gnome",
                "D-Bus",
                "dbus",
                "/org/",
                "Error.",
            ] {
                assert!(
                    !sentence.contains(forbidden),
                    "{failure:?} says {sentence:?}"
                );
            }
        }
        assert!(Failure::Locked
            .sentence("delete that item")
            .contains("Log out and log in again"));
    }

    #[test]
    fn each_refusal_is_read_as_the_thing_that_went_wrong() {
        assert_eq!(
            classify(&remote("org.freedesktop.DBus.Error.ServiceUnknown")),
            Failure::NoService
        );
        assert_eq!(
            classify(&remote("org.freedesktop.DBus.Error.UnknownMethod")),
            Failure::Unsupported
        );
        assert_eq!(
            classify(&remote("org.freedesktop.DBus.Error.UnknownInterface")),
            Failure::Unsupported
        );
        assert_eq!(
            classify(&remote("org.freedesktop.Secret.Error.IsLocked")),
            Failure::Locked
        );
        assert_eq!(
            classify(&remote("org.freedesktop.Secret.Error.NoSuchObject")),
            Failure::Missing
        );
        assert_eq!(classify(&remote("org.example.Something")), Failure::Refused);
        assert_eq!(
            classify(&Error::Transport("the socket closed".to_owned())),
            Failure::Unreachable
        );
        assert_eq!(
            classify(&Error::Protocol("a value made no sense".to_owned())),
            Failure::Unreachable
        );
    }

    #[test]
    fn a_secret_is_four_fields_and_its_text_is_the_third() {
        let secret = secret_value("/org/freedesktop/secrets/session/1", "hunter2");
        assert_eq!(secret.signature(), "(oayays)");
        assert_eq!(secret_text(&secret).as_deref(), Some("hunter2"));

        let fields = secret.as_items().expect("its fields");
        assert_eq!(
            fields[0].as_str(),
            Some("/org/freedesktop/secrets/session/1")
        );
        assert_eq!(
            fields[1].as_bytes(),
            Some(Vec::new()),
            "a plain session agrees on nothing, so it sends no parameters"
        );
        assert_eq!(fields[3].as_str(), Some("text/plain"));

        let binary = Value::Struct(vec![
            Value::ObjectPath("/s".to_owned()),
            Value::bytes(&[]),
            Value::bytes(&[0xff, 0xfe]),
            Value::Str("application/octet-stream".to_owned()),
        ]);
        assert_eq!(secret_text(&binary), None);
    }

    #[test]
    fn only_a_real_prompt_path_is_a_prompt() {
        assert_eq!(
            path_of(&reply(vec![Value::ObjectPath(NO_PROMPT.to_owned())]), 0),
            None
        );
        assert_eq!(
            path_of(&reply(vec![Value::ObjectPath(String::new())]), 0),
            None
        );
        assert_eq!(path_of(&reply(Vec::new()), 0), None);
        assert_eq!(
            path_of(
                &reply(vec![Value::ObjectPath(
                    "/org/freedesktop/secrets/prompt/p1".to_owned()
                )]),
                0
            )
            .as_deref(),
            Some("/org/freedesktop/secrets/prompt/p1")
        );
    }

    #[test]
    fn a_time_property_is_seconds_since_the_epoch() {
        assert_eq!(
            instant(Some(&Value::Variant(Box::new(Value::U64(1_756_000_000))))),
            1_756_000_000
        );
        assert_eq!(instant(Some(&Value::U64(7))), 7);
        assert_eq!(instant(None), 0);
        assert_eq!(instant(Some(&Value::Str("noon".to_owned()))), 0);
    }

    #[test]
    fn the_signals_that_mean_a_change_are_the_six_the_window_waits_for() {
        for member in [
            "CollectionCreated",
            "CollectionDeleted",
            "CollectionChanged",
        ] {
            assert!(is_change_signal(super::SERVICE_INTERFACE, member));
        }
        for member in ["ItemCreated", "ItemDeleted", "ItemChanged"] {
            assert!(is_change_signal(super::COLLECTION_INTERFACE, member));
        }
        assert!(!is_change_signal(super::SERVICE_INTERFACE, "ItemCreated"));
        assert!(!is_change_signal(
            "org.freedesktop.DBus",
            "NameOwnerChanged"
        ));
        assert!(!is_change_signal(super::ITEM_INTERFACE, "ItemChanged"));

        let rules = super::change_signal_matches();
        assert!(rules[0].contains(super::SERVICE_INTERFACE));
        assert!(rules[1].contains(super::COLLECTION_INTERFACE));
        assert!(
            rules.iter().all(|rule| rule.starts_with("type='signal'")),
            "a match rule that named a sender would name the bridge, not the keyring"
        );
    }
}

#[cfg(test)]
mod merge_tests {
    use super::{merge_attributes, AttributeChange, Merged};

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn a_change_keeps_every_attribute_it_does_not_name() {
        let current = pairs(&[
            ("service", "mail.example.com"),
            ("username", "newer"),
            ("port", "993"),
        ]);
        let changes = [AttributeChange::Set {
            key: "service".into(),
            value: "imap.example.com".into(),
        }];
        assert_eq!(
            merge_attributes(&current, &changes),
            Merged::Attributes(pairs(&[
                ("service", "imap.example.com"),
                ("username", "newer"),
                ("port", "993"),
            ]))
        );
    }

    #[test]
    fn removals_renames_and_raw_values_merge_without_touching_the_rest() {
        let current = pairs(&[
            ("multiline\nkey", "raw\nvalue"),
            ("old", "1"),
            ("keep", "k"),
        ]);
        let changes = [
            AttributeChange::Remove { key: "old".into() },
            AttributeChange::Add {
                key: "new".into(),
                value: "1".into(),
            },
            AttributeChange::Remove {
                key: "gone already".into(),
            },
        ];
        assert_eq!(
            merge_attributes(&current, &changes),
            Merged::Attributes(pairs(&[
                ("multiline\nkey", "raw\nvalue"),
                ("keep", "k"),
                ("new", "1")
            ]))
        );
        // A rename may take a name another change gives up in the same save.
        let swap = [
            AttributeChange::Remove { key: "keep".into() },
            AttributeChange::Add {
                key: "keep".into(),
                value: "again".into(),
            },
        ];
        assert_eq!(
            merge_attributes(&current, &swap),
            Merged::Attributes(pairs(&[
                ("multiline\nkey", "raw\nvalue"),
                ("old", "1"),
                ("keep", "again")
            ]))
        );
        // A set attribute somebody else removed is stored again: the person
        // asked for that value.
        assert_eq!(
            merge_attributes(
                &[],
                &[AttributeChange::Set {
                    key: "host".into(),
                    value: "h".into()
                }]
            ),
            Merged::Attributes(pairs(&[("host", "h")]))
        );
    }

    #[test]
    fn an_added_name_already_stored_writes_nothing() {
        let current = pairs(&[("host", "theirs")]);
        let changes = [
            AttributeChange::Remove { key: "user".into() },
            AttributeChange::Add {
                key: "host".into(),
                value: "mine".into(),
            },
        ];
        assert_eq!(
            merge_attributes(&current, &changes),
            Merged::Occupied("host".into())
        );
        assert_eq!(changes[1].key(), "host");
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    #[test]
    fn metadata_cannot_override_an_apps_secret_identity() {
        let id = SecretId::new("org.example.Calendar", "account", "one");
        assert_eq!(
            id.attributes(&[]).unwrap(),
            vec![
                ("xdg:schema".to_owned(), "org.example.Calendar".to_owned()),
                ("account".to_owned(), "one".to_owned())
            ]
        );
        for key in ["xdg:schema", "account"] {
            assert_eq!(
                id.attributes(&[(key.to_owned(), "other".to_owned())]),
                Err(Failure::Refused)
            );
        }
        assert_ne!(
            id.attributes(&[]),
            SecretId::new("org.example.Storage", "account", "one").attributes(&[])
        );
        assert!(SecretId::new("", "account", "one").attributes(&[]).is_err());
        assert!(SecretId::new("org.example", "xdg:schema", "one")
            .attributes(&[])
            .is_err());
    }
    #[test]
    fn binary_secrets_keep_their_bytes_and_content_type() {
        let value = secret_bytes("/session", &[0, 255, 254], "application/octet-stream");
        assert_eq!(value.signature(), "(oayays)");
        let fields = value.as_items().unwrap();
        assert_eq!(fields[2].as_bytes().unwrap(), [0, 255, 254]);
        assert_eq!(fields[3].as_str(), Some("application/octet-stream"));
        assert_eq!(secret_text(&value), None);
    }
}

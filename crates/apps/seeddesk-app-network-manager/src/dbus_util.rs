//! Shared internal D-Bus message, dictionary, validation, and error helpers.
use crate::nm;
use seeddesk_app_services::dbus::{Message, Value};
use std::{collections::BTreeSet, fs::File, path::Path};

pub const DBUS_SERVICE: &str = "org.freedesktop.DBus";
pub const DBUS_PATH: &str = "/org/freedesktop/DBus";
pub const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
pub const SETTINGS_INTERFACE: &str = "org.freedesktop.NetworkManager.Settings";

pub fn name_owner_msg(service: &str) -> Message {
    Message::call(
        DBUS_SERVICE,
        DBUS_PATH,
        DBUS_SERVICE,
        "GetNameOwner",
        vec![Value::Str(service.into())],
    )
}

pub fn managed_objects_msg(dest: &str, path: &str) -> Message {
    Message::call(
        dest,
        path,
        nm::OBJECT_MANAGER_INTERFACE,
        "GetManagedObjects",
        Vec::new(),
    )
}

pub fn get_all_msg(dest: &str, path: &str, interface: &str) -> Message {
    Message::call(
        dest,
        path,
        nm::PROPERTIES_INTERFACE,
        "GetAll",
        vec![Value::Str(interface.into())],
    )
}

pub fn get_prop_msg(dest: &str, path: &str, interface: &str, name: &str) -> Message {
    Message::call(
        dest,
        path,
        nm::PROPERTIES_INTERFACE,
        "Get",
        vec![Value::Str(interface.into()), Value::Str(name.into())],
    )
}

pub fn set_prop_msg(dest: &str, path: &str, interface: &str, name: &str, value: Value) -> Message {
    Message::call(
        dest,
        path,
        nm::PROPERTIES_INTERFACE,
        "Set",
        vec![
            Value::Str(interface.into()),
            Value::Str(name.into()),
            Value::Variant(Box::new(value)),
        ],
    )
}

pub fn reply_unique_owner(reply: &Message) -> Option<String> {
    reply
        .body
        .first()
        .and_then(Value::as_str)
        .filter(|s| s.starts_with(':'))
        .map(str::to_owned)
}

pub fn reply_object_path(reply: &Message, index: usize) -> Option<String> {
    reply
        .body
        .get(index)
        .and_then(Value::as_str)
        .filter(|p| *p != nm::NO_OBJECT)
        .map(str::to_owned)
}

pub fn props<'a>(entries: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    Value::options(entries.into_iter().map(|(k, v)| (k.to_owned(), v)))
}

pub fn sections<'a>(entries: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    Value::Array {
        element: "{sa{sv}}".into(),
        items: entries
            .into_iter()
            .map(|(k, v)| Value::DictEntry(Box::new(Value::Str(k.into())), Box::new(v)))
            .collect(),
    }
}

pub fn dict_array(items: Vec<Value>) -> Value {
    Value::Array {
        element: "a{sv}".into(),
        items,
    }
}

pub fn str_array<S: Into<String>>(items: impl IntoIterator<Item = S>) -> Value {
    Value::Array {
        element: "s".into(),
        items: items.into_iter().map(|s| Value::Str(s.into())).collect(),
    }
}

pub fn set_props<'a>(section: &mut Value, entries: impl IntoIterator<Item = (&'a str, Value)>) {
    for (key, value) in entries {
        crate::enterprise::replace(section, key, value, true);
    }
}

pub fn update_section(settings: &mut Value, name: &str, update: impl FnOnce(&mut Value)) {
    let mut section = settings
        .entry(name)
        .cloned()
        .unwrap_or_else(Value::empty_options);
    update(&mut section);
    crate::enterprise::replace(settings, name, section, false);
}

pub fn update_section_props<'a>(
    settings: &mut Value,
    name: &str,
    entries: impl IntoIterator<Item = (&'a str, Value)>,
) {
    update_section(settings, name, |section| set_props(section, entries));
}

pub fn section_text(settings: &Value, section: &str, key: &str) -> String {
    settings
        .entry(section)
        .map(|s| nm::text(s, key))
        .unwrap_or_default()
}

pub fn section_bytes(settings: &Value, section: &str, key: &str) -> Vec<u8> {
    settings
        .entry(section)
        .map(|s| nm::bytes(s, key))
        .unwrap_or_default()
}

pub fn section_flag(settings: &Value, section: &str, key: &str) -> Option<bool> {
    settings.entry(section).and_then(|s| nm::flag(s, key))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegularFileError {
    Unreadable,
    NotAFile,
}

/// Open a regular file without blocking on FIFOs or device nodes.
pub fn open_regular_file(path: &Path) -> Result<File, RegularFileError> {
    let fd = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|_| RegularFileError::Unreadable)?;
    let file = File::from(fd);
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(RegularFileError::NotAFile);
    }
    Ok(file)
}

pub fn is_valid_dict(v: &Value, element_type: &str, valid_val: impl Fn(&Value) -> bool) -> bool {
    let Value::Array { element, items } = v else {
        return false;
    };
    if element != element_type {
        return false;
    }
    let mut keys = BTreeSet::new();
    items.iter().all(|e| match e {
        Value::DictEntry(k, val) => match k.as_ref() {
            Value::Str(k) => keys.insert(k.as_str()) && valid_val(val),
            _ => false,
        },
        _ => false,
    })
}

pub fn is_permission_denied(name: &str) -> bool {
    name.contains("PermissionDenied")
        || name.ends_with("AccessDenied")
        || name.ends_with("NotAuthorized")
}

pub fn is_service_absent(name: &str) -> bool {
    name.ends_with("ServiceUnknown") || name.ends_with("NameHasNoOwner")
}

pub fn numbered_path(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

pub fn uuid_valid(uuid: &str) -> bool {
    uuid.len() == 36
        && uuid.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

pub fn valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

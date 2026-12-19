//! Shared test-only D-Bus value builders for `seeddesk-app-network-manager`.

use seeddesk_app_services::dbus::Value;

pub(crate) fn text(value: &str) -> Value {
    Value::Str(value.into())
}

pub(crate) fn path(value: &str) -> Value {
    Value::ObjectPath(value.into())
}

pub(crate) fn props(entries: &[(&str, Value)]) -> Value {
    Value::options(entries.iter().map(|(k, v)| ((*k).into(), v.clone())))
}

pub(crate) fn sections(entries: &[(&str, Value)]) -> Value {
    Value::Array {
        element: "{sa{sv}}".into(),
        items: entries
            .iter()
            .map(|(name, value)| Value::DictEntry(Box::new(text(name)), Box::new(value.clone())))
            .collect(),
    }
}

pub(crate) fn object(pathname: &str, entries: &[(&str, Value)]) -> Value {
    Value::DictEntry(Box::new(path(pathname)), Box::new(sections(entries)))
}

pub(crate) fn objects(items: Vec<Value>) -> Value {
    Value::Array {
        element: "{oa{sa{sv}}}".into(),
        items,
    }
}

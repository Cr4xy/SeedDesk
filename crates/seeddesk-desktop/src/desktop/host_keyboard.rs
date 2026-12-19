//! The machine's keyboard default, sampled once per generation, before Hello.
//! Explicit XKB launch configuration, Debian's keyboard file, localed and the
//! console-only fallback normalize into the same validated declaration.
use super::*;
#[cfg(not(test))]
use crate::dbus::{Connection, Message, Value, PROPERTIES_INTERFACE};

pub(super) fn keyboard() -> KeyboardPolicy {
    #[cfg(test)]
    {
        KeyboardPolicy {
            layout: "de".into(),
            ..DesktopPolicy::default().keyboard
        }
    }
    #[cfg(not(test))]
    {
        static KEYBOARD: OnceLock<KeyboardPolicy> = OnceLock::new();
        KEYBOARD.get_or_init(discover).clone()
    }
}

#[cfg(not(test))]
fn discover() -> KeyboardPolicy {
    #[cfg(feature = "fault-injection")]
    if let Some(path) = std::env::var_os("SEEDDESK_TEST_HOST_KEYBOARD") {
        let document: serde_json::Value =
            serde_json::from_slice(&fs::read(path).expect("read harness host keyboard"))
                .expect("decode harness host keyboard");
        if let Some(root) = document.get("root").and_then(serde_json::Value::as_str) {
            return from_host_files(Path::new(root))
                .filter(compiles)
                .unwrap_or_else(|| DesktopPolicy::default().keyboard);
        }
        return serde_json::from_value(document).expect("decode harness keyboard policy");
    }
    let environment = |name: &str| std::env::var(name).ok();
    let explicit = environment("XKB_DEFAULT_LAYOUT").map(|layout| KeyboardPolicy {
        rules: environment("XKB_DEFAULT_RULES").unwrap_or_else(|| "evdev".into()),
        model: environment("XKB_DEFAULT_MODEL").unwrap_or_else(|| "pc105".into()),
        layout,
        variant: environment("XKB_DEFAULT_VARIANT").unwrap_or_default(),
        options: environment("XKB_DEFAULT_OPTIONS").unwrap_or_default(),
        ..DesktopPolicy::default().keyboard
    });
    let file = fs::read_to_string("/etc/default/keyboard")
        .ok()
        .and_then(|text| from_assignments(&text));
    let selected = explicit.or(file).or_else(|| {
        // An empty X11Layout is how localed describes a console-only setup.
        from_localed()
            .filter(compiles)
            .or_else(|| from_host_files(Path::new("/")))
    });
    selected.filter(compiles).unwrap_or_else(|| {
        eprintln!("keyboard_default_unavailable fallback=us");
        DesktopPolicy::default().keyboard
    })
}

/// Parse data, never source a shell file or execute its assignments.
pub(super) fn from_assignments(text: &str) -> Option<KeyboardPolicy> {
    let values = assignments(text)?;
    let mut keyboard = DesktopPolicy::default().keyboard;
    keyboard.layout = values.get("XKBLAYOUT")?.to_string();
    if let Some(model) = values.get("XKBMODEL").filter(|model| !model.is_empty()) {
        keyboard.model = (*model).to_owned();
    }
    keyboard.variant = values.get("XKBVARIANT").copied().unwrap_or_default().into();
    keyboard.options = values.get("XKBOPTIONS").copied().unwrap_or_default().into();
    shaped(&keyboard).then_some(keyboard)
}

fn assignments(text: &str) -> Option<BTreeMap<&str, &str>> {
    let mut values = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let value = if value.starts_with('"') || value.starts_with('\'') {
            let quote = value.chars().next()?;
            let end = value[1..].find(quote)? + 1;
            if !value[end + 1..].trim().is_empty() && !value[end + 1..].trim().starts_with('#') {
                return None;
            }
            &value[1..end]
        } else {
            value.split('#').next()?.trim()
        };
        values.insert(key.trim(), value);
    }
    Some(values)
}

/// Read localed's durable X11 configuration when the bus is unavailable, then
/// convert a console-only default using the installed systemd mapping table.
/// Never interpret a console keymap name as an XKB layout name.
pub(super) fn from_host_files(root: &Path) -> Option<KeyboardPolicy> {
    let read = |path: &str| fs::read_to_string(root.join(path)).ok();
    if let Some(keyboard) = read("etc/default/keyboard").and_then(|text| from_assignments(&text)) {
        return Some(keyboard);
    }
    if let Some(keyboard) =
        read("etc/X11/xorg.conf.d/00-keyboard.conf").and_then(|text| from_xorg(&text))
    {
        return Some(keyboard);
    }
    let console = read("etc/vconsole.conf")?;
    // Newer localed may also keep explicit XKB fields in vconsole.conf.
    if let Some(keyboard) = from_assignments(&console) {
        return Some(keyboard);
    }
    let values = assignments(&console)?;
    let keymap = *values.get("KEYMAP")?;
    let mapping = read("usr/share/systemd/kbd-model-map")?;
    from_console_mapping(keymap, &mapping)
}

fn from_console_mapping(keymap: &str, mapping: &str) -> Option<KeyboardPolicy> {
    mapping.lines().find_map(|line| {
        let columns = line
            .split('#')
            .next()?
            .split_whitespace()
            .collect::<Vec<_>>();
        let [console, layout, model, variant, options] = columns.as_slice() else {
            return None;
        };
        if *console != keymap {
            return None;
        }
        let mut keyboard = DesktopPolicy::default().keyboard;
        keyboard.layout = (*layout).into();
        if *model != "-" {
            keyboard.model = (*model).into();
        }
        if *variant != "-" {
            keyboard.variant = (*variant).into();
        }
        if *options != "-" {
            keyboard.options = (*options).into();
        }
        shaped(&keyboard).then_some(keyboard)
    })
}

fn from_xorg(text: &str) -> Option<KeyboardPolicy> {
    let mut in_section = false;
    let mut assignments = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line == "Section \"InputClass\"" {
            in_section = true;
        }
        if line == "EndSection" {
            in_section = false;
        }
        if !in_section {
            continue;
        }
        let Some(rest) = line
            .strip_prefix("Option")
            .filter(|rest| rest.starts_with(char::is_whitespace))
        else {
            continue;
        };
        let mut quoted = rest.trim().split('"');
        let (Some(""), Some(name), Some(space), Some(value), Some(trailing), None) = (
            quoted.next(),
            quoted.next(),
            quoted.next(),
            quoted.next(),
            quoted.next(),
            quoted.next(),
        ) else {
            continue;
        };
        if !space.chars().all(char::is_whitespace)
            || (!trailing.trim().is_empty() && !trailing.trim().starts_with('#'))
        {
            continue;
        }
        let name = match name {
            "XkbLayout" => "XKBLAYOUT",
            "XkbModel" => "XKBMODEL",
            "XkbVariant" => "XKBVARIANT",
            "XkbOptions" => "XKBOPTIONS",
            _ => continue,
        };
        assignments.push_str(&format!("{name}=\"{value}\"\n"));
    }
    from_assignments(&assignments)
}

fn shaped(keyboard: &KeyboardPolicy) -> bool {
    seeddesk_core::desktop_protocol::validate_keyboard_policy(keyboard).is_ok()
        && validated_keyboard_choice(&keyboard.layout, &keyboard.variant, &keyboard.options).is_ok()
        && keyboard
            .rules
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
        && keyboard
            .model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_+-".contains(c))
}

#[cfg(not(test))]
fn compiles(keyboard: &KeyboardPolicy) -> bool {
    shaped(keyboard)
        && xkbcommon::xkb::Keymap::new_from_names(
            &xkbcommon::xkb::Context::new(xkbcommon::xkb::CONTEXT_NO_FLAGS),
            &keyboard.rules,
            &keyboard.model,
            &keyboard.layout,
            &keyboard.variant,
            Some(keyboard.options.clone()),
            xkbcommon::xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .is_some()
}

#[cfg(not(test))]
fn from_localed() -> Option<KeyboardPolicy> {
    let mut bus = Connection::open(Path::new("/run/dbus/system_bus_socket"), unsafe {
        libc::getuid()
    })
    .ok()?;
    let mut call = Message::call(
        "org.freedesktop.locale1",
        "/org/freedesktop/locale1",
        PROPERTIES_INTERFACE,
        "GetAll",
    );
    call.body = vec![Value::Str("org.freedesktop.locale1".into())];
    let serial = bus.send(call).ok()?;
    let answer = bus.await_reply(serial).ok()?;
    let properties = answer.body.first()?;
    let read = |name| {
        properties
            .entry(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let model = read("X11Model");
    Some(KeyboardPolicy {
        layout: read("X11Layout"),
        model: if model.is_empty() {
            "pc105".into()
        } else {
            model
        },
        variant: read("X11Variant"),
        options: read("X11Options"),
        ..DesktopPolicy::default().keyboard
    })
}

#[cfg(test)]
#[path = "../tests/host_keyboard.rs"]
mod tests;

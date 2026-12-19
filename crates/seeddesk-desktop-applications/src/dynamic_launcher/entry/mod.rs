//! Strict syntax validation for untrusted DynamicLauncher input, never an application catalog or
//! executable authority.
//! Callers must match parsed syntax against an authenticated, frozen launch recipe before
//! installing or launching.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Component, Path},
};

mod exec;
pub use exec::ExecTemplate;

pub const MAX_ENTRY_BYTES: usize = 64 * 1024;
pub const MAX_NAME_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldCode {
    File,
    Files,
    Uri,
    Uris,
    Icon,
    Name,
    DesktopFile,
    Deprecated(char),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecPart {
    Literal(String),
    Field(FieldCode),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecArgument {
    pub parts: Vec<ExecPart>,
}

/// Trusted substitutions supplied by the caller; no value is reparsed as
/// command syntax. A launch with no resource supplies empty files and uris.
#[cfg(test)]
pub struct Expansion<'a> {
    pub name: &'a str,
    pub icon_path: &'a Path,
    pub desktop_file: Option<&'a Path>,
    pub files: &'a [&'a str],
    pub uris: &'a [&'a str],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryError {
    TooLarge,
    InvalidUtf8,
    Malformed(&'static str),
    DuplicateKey(String),
    UnsupportedKey(String),
    InvalidExec(&'static str),
    ApprovedMetadata(&'static str),
}

impl fmt::Display for EntryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("The launcher entry is too large."),
            Self::InvalidUtf8 => f.write_str("The launcher entry is not valid UTF-8."),
            Self::Malformed(detail)
            | Self::InvalidExec(detail)
            | Self::ApprovedMetadata(detail) => f.write_str(detail),
            Self::DuplicateKey(key) => write!(f, "The launcher repeats the {key} key."),
            Self::UnsupportedKey(key) => {
                write!(f, "This launcher uses the unsupported {key} key.")
            }
        }
    }
}

impl std::error::Error for EntryError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedEntry {
    exec: ExecTemplate,
    // Validated, canonical wire values; unapproved Name/Icon never enter this map.
    fields: BTreeMap<String, String>,
    try_exec: Option<String>,
}

impl ValidatedEntry {
    /// Normalize a policy-selected command head to an absolute pathname. The
    /// caller must first authenticate/pin that image and validate the original
    /// command and TryExec against its frozen recipe. This does no IO.
    #[cfg(test)]
    pub fn with_executable(&self, executable: &Path) -> Result<Self, EntryError> {
        let executable = executable.to_str().ok_or(EntryError::InvalidExec(
            "The bound executable path must be ASCII text.",
        ))?;
        let mut bound = self.clone();
        bound.exec = self.exec.with_executable(executable)?;
        if bound.try_exec.is_some() {
            bound.try_exec = Some(executable.to_owned());
            bound
                .fields
                .insert("TryExec".to_owned(), escape(executable, false));
        }
        Ok(bound)
    }

    pub fn exec(&self) -> &ExecTemplate {
        &self.exec
    }

    pub fn declares_resource_associations(&self) -> bool {
        self.fields
            .get("MimeType")
            .is_some_and(|value| !value.is_empty())
    }

    /// Replace an already-authorized incoming command with the generation's
    /// literal durable activation frontend. This is syntax only; the caller
    /// must bind the incoming Exec/source first and validate the selector.
    pub fn with_literal_command(&self, command: &[String]) -> Result<Self, EntryError> {
        let mut bound = self.clone();
        bound.exec = ExecTemplate::from_literals(command)?;
        if bound.try_exec.is_some() {
            bound.try_exec = Some(command[0].clone());
            bound
                .fields
                .insert("TryExec".into(), escape(&command[0], false));
        }
        Ok(bound)
    }

    /// The Desktop Entry wire value, including its two escape stages.
    pub fn command_source(&self) -> &str {
        self.exec.command_source()
    }

    /// Availability hint only; this never grants executable authority.
    pub fn try_exec(&self) -> Option<&str> {
        self.try_exec.as_deref()
    }

    /// No filesystem lookup occurs. The caller must supply its owned store's
    /// exact immutable PNG path, never an Install caller's Icon value.
    pub fn render(&self, approved_name: &str, icon_path: &Path) -> Result<String, EntryError> {
        validate_name(approved_name)?;
        let icon = validate_icon_path(icon_path)?;
        let mut text = format!(
            "[Desktop Entry]\nType=Application\nName={}\nIcon={}\nExec={}\n",
            escape(approved_name, false),
            escape(icon, false),
            self.command_source(),
        );
        for (key, value) in &self.fields {
            text.push_str(key);
            text.push('=');
            text.push_str(value);
            text.push('\n');
        }
        if text.len() > MAX_ENTRY_BYTES {
            return Err(EntryError::TooLarge);
        }
        Ok(text)
    }
}

/// Parses one Application group; Name/Icon (and localized variants) are validated then discarded.
pub fn parse(bytes: &[u8]) -> Result<ValidatedEntry, EntryError> {
    if bytes.len() > MAX_ENTRY_BYTES {
        return Err(EntryError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| EntryError::InvalidUtf8)?;
    let mut group = false;
    let mut seen = BTreeSet::new();
    let mut values = BTreeMap::new();
    for raw_line in text.split_inclusive('\n') {
        let line = if let Some(line) = raw_line.strip_suffix('\n') {
            line.strip_suffix('\r').unwrap_or(line)
        } else {
            raw_line
        };
        if line.chars().any(char::is_control) {
            return Err(EntryError::Malformed(
                "The launcher entry contains control characters.",
            ));
        }
        let line = line.trim_matches(' ');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            if group || line != "[Desktop Entry]" {
                return Err(EntryError::Malformed(
                    "Only one Desktop Entry group is supported.",
                ));
            }
            group = true;
            continue;
        }
        if !group {
            return Err(EntryError::Malformed(
                "The launcher must begin with a Desktop Entry group.",
            ));
        }
        let (key, value) = line.split_once('=').ok_or(EntryError::Malformed(
            "A launcher entry line is missing its equals sign.",
        ))?;
        let key = key.trim_matches(' ');
        key_parts(key)?;
        if !seen.insert(key.to_owned()) {
            return Err(EntryError::DuplicateKey(key.to_owned()));
        }
        values.insert(key.to_owned(), value.trim_matches(' ').to_owned());
    }
    if !group || values.get("Type").map(String::as_str) != Some("Application") {
        return Err(EntryError::Malformed(
            "The launcher must declare Type=Application.",
        ));
    }
    let exec = exec::parse_exec(values.get("Exec").ok_or(EntryError::InvalidExec(
        "The launcher must supply an Exec command.",
    ))?)?;
    let mut fields = BTreeMap::new();
    let mut try_exec = None;
    let mut only = None;
    let mut not = None;
    for (key, value) in values {
        let (base, localized) = key_parts(&key)?;
        match base {
            "Exec" | "Type" if !localized => {}
            "Name" | "Icon" => {
                let decoded = unescape(&value, false)?;
                clean_text(&decoded, false)?;
            }
            "GenericName" | "Comment" => {
                let decoded = unescape(&value, false)?;
                clean_text(&decoded, false)?;
                fields.insert(key, escape(&decoded, false));
            }
            "Keywords" => {
                let items = parse_list(&value, false)?;
                fields.insert(key, render_list(&items));
            }
            "Categories" | "MimeType" | "OnlyShowIn" | "NotShowIn" if !localized => {
                let items = parse_list(&value, true)?;
                if matches!(base, "OnlyShowIn" | "NotShowIn") {
                    if items
                        .iter()
                        .any(|item| item.is_empty() || item.contains(' '))
                    {
                        return Err(EntryError::Malformed(
                            "A desktop visibility list contains an invalid name.",
                        ));
                    }
                    if base == "OnlyShowIn" {
                        only = Some(items.clone());
                    } else {
                        not = Some(items.clone());
                    }
                }
                fields.insert(key, render_list(&items));
            }
            "Hidden" | "NoDisplay" | "StartupNotify" | "Terminal" | "DBusActivatable"
                if !localized =>
            {
                if value != "true" && value != "false" {
                    return Err(EntryError::Malformed(
                        "A launcher boolean must be true or false.",
                    ));
                }
                if matches!(base, "Terminal" | "DBusActivatable") && value == "true" {
                    return Err(EntryError::UnsupportedKey(key));
                }
                fields.insert(key, value);
            }
            "TryExec" if !localized => {
                let decoded = unescape(&value, false)?;
                validate_executable(&decoded)?;
                try_exec = Some(decoded.clone());
                fields.insert(key, escape(&decoded, false));
            }
            "Version" | "StartupWMClass" if !localized => {
                let decoded = unescape(&value, false)?;
                clean_text(&decoded, true)?;
                fields.insert(key, escape(&decoded, false));
            }
            // Unknown extensions may change execution in other consumers. V1
            // fails explicitly instead of preserving such keys by accident.
            _ => return Err(EntryError::UnsupportedKey(key)),
        }
    }
    if only.as_ref().is_some_and(|only| {
        not.as_ref()
            .is_some_and(|not| only.iter().any(|name| not.contains(name)))
    }) {
        return Err(EntryError::Malformed(
            "The desktop visibility lists contradict each other.",
        ));
    }
    Ok(ValidatedEntry {
        exec,
        fields,
        try_exec,
    })
}

fn key_parts(key: &str) -> Result<(&str, bool), EntryError> {
    let (base, localized) = match key.split_once('[') {
        Some((base, locale)) => {
            let locale = locale.strip_suffix(']').ok_or(EntryError::Malformed(
                "A localized launcher key is malformed.",
            ))?;
            if locale.is_empty()
                || !locale
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-.@".contains(&c))
            {
                return Err(EntryError::Malformed(
                    "A localized launcher key is malformed.",
                ));
            }
            (base, true)
        }
        None => (key, false),
    };
    if base.is_empty() || !base.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return Err(EntryError::Malformed("A launcher key is malformed."));
    }
    Ok((base, localized))
}

fn clean_text(value: &str, ascii: bool) -> Result<(), EntryError> {
    if value.chars().any(char::is_control) || (ascii && !value.is_ascii()) {
        return Err(EntryError::Malformed(
            "A launcher value contains unsupported characters.",
        ));
    }
    Ok(())
}

fn unescape(value: &str, list: bool) -> Result<String, EntryError> {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' {
            unescape_character(chars.next(), list)?
        } else {
            c
        });
    }
    Ok(out)
}

fn unescape_character(character: Option<char>, list: bool) -> Result<char, EntryError> {
    match character {
        Some('s') => Ok(' '),
        Some('n') => Ok('\n'),
        Some('t') => Ok('\t'),
        Some('r') => Ok('\r'),
        Some('\\') => Ok('\\'),
        Some(';') if list => Ok(';'),
        _ => Err(EntryError::Malformed(
            "A launcher value has a malformed desktop escape.",
        )),
    }
}

fn parse_list(value: &str, ascii: bool) -> Result<Vec<String>, EntryError> {
    let mut items = Vec::new();
    let mut item = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            ';' => items.push(std::mem::take(&mut item)),
            '\\' => {
                item.push(unescape_character(chars.next(), true)?);
            }
            _ => item.push(c),
        }
    }
    if !item.is_empty() {
        items.push(item);
    }
    for item in &items {
        clean_text(item, ascii)?;
    }
    Ok(items)
}

fn escape(value: &str, list: bool) -> String {
    let mut out = String::new();
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ' ' => out.push_str("\\s"),
            ';' if list => out.push_str("\\;"),
            _ => out.push(c),
        }
    }
    out
}

fn render_list(items: &[String]) -> String {
    items
        .iter()
        .map(|item| format!("{};", escape(item, true)))
        .collect()
}

pub fn validate_name(name: &str) -> Result<(), EntryError> {
    if name.trim().is_empty() || name.len() > MAX_NAME_BYTES || name.chars().any(char::is_control) {
        return Err(EntryError::ApprovedMetadata(
            "The approved launcher name is empty, too large, or contains control characters.",
        ));
    }
    Ok(())
}

fn validate_icon_path(path: &Path) -> Result<&str, EntryError> {
    let valid = path.is_absolute()
        && path.extension().is_some_and(|extension| extension == "png")
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)));
    path.to_str()
        .filter(|path| valid && !path.chars().any(char::is_control))
        .ok_or(EntryError::ApprovedMetadata(
            "The approved icon must be an absolute PNG path chosen by the launcher store.",
        ))
}

fn validate_executable(executable: &str) -> Result<(), EntryError> {
    clean_text(executable, true)?;
    if executable.is_empty()
        || executable.contains('=')
        || (executable.contains('/') && !executable.starts_with('/'))
    {
        return Err(EntryError::InvalidExec(
            "The executable must be a name or absolute path without an equals sign.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;

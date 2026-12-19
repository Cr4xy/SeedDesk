//! Login autostart has its own eligibility rules; menu visibility is irrelevant.
use super::*;
use crate::autostart_observation::text::Text;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

pub const MAX_ENTRIES: usize = 256;
pub const MAX_FILE: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupEntry {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub command: Vec<String>,
    pub dbus_name: Option<String>,
    pub terminal: bool,
    pub directory: Option<PathBuf>,
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_text: Option<Text>,
}

pub fn directories(
    home: &Path,
    config_home: Option<&str>,
    config_dirs: Option<&str>,
) -> Vec<PathBuf> {
    let user = config_home
        .filter(|s| Path::new(s).is_absolute())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    std::iter::once(user)
        .chain(
            config_dirs
                .filter(|s| !s.is_empty())
                .unwrap_or("/etc/xdg")
                .split(':')
                .filter(|s| Path::new(s).is_absolute())
                .map(PathBuf::from),
        )
        // Retain one excess directory so the scan reports the bound instead
        // of silently presenting a partial XDG search as complete.
        .take(33)
        .map(|p| p.join("autostart"))
        .collect()
}

pub fn search_path(home: &Path) -> Vec<PathBuf> {
    std::iter::once(home.join(".local/bin"))
        .chain(PROGRAM_SEARCH_PATH.iter().map(PathBuf::from))
        .collect()
}

pub fn executable(name: &str, search: &[PathBuf]) -> Option<PathBuf> {
    if name.is_empty() || name.contains('=') {
        return None;
    }
    let candidates = if Path::new(name).is_absolute() {
        vec![PathBuf::from(name)]
    } else if name.contains('/') {
        return None;
    } else {
        search.iter().map(|p| p.join(name)).collect()
    };
    candidates.into_iter().find(|p| executable_file(p))
}

/// The common eligibility predicate for catalog and login launchers.
pub fn executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        && std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|path| {
            // Both workers run as the session user; mode bits alone miss ACLs.
            unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
        })
}

/// Nonblocking open also keeps a misplaced FIFO out of the scan worker.
pub fn read_bounded(path: &Path, max: usize) -> std::io::Result<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(std::io::Error::other("file exceeds the reading limit"));
    }
    Ok(bytes)
}

#[cfg(test)]
pub fn scan(directories: &[PathBuf], search: &[PathBuf]) -> (Vec<StartupEntry>, Option<String>) {
    let (entries, error) = scan_owned(directories, search);
    (entries, error.map(|error| error.english()))
}
pub fn scan_owned(
    directories: &[PathBuf],
    search: &[PathBuf],
) -> (Vec<StartupEntry>, Option<Text>) {
    if directories.len() > 32 {
        return (Vec::new(), Some(Text::TooManyDirectories));
    }
    let mut entries = BTreeMap::new();
    let mut error = None;
    let mut budget = 4096usize;
    for directory in directories {
        let listing = match fs::read_dir(directory) {
            Ok(listing) => listing,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                error = Some(Text::CannotReadDirectory(directory.display().to_string()));
                break;
            }
        };
        for item in listing {
            if budget == 0 {
                error = Some(Text::TooManyFiles);
                break;
            }
            budget -= 1;
            let Ok(item) = item else {
                error = Some(Text::DirectoryIncomplete);
                break;
            };
            let Some(id) = item
                .file_name()
                .to_str()
                .filter(|s| s.ends_with(".desktop") && s.len() <= 255)
                .map(str::to_owned)
            else {
                continue;
            };
            if entries.contains_key(&id) {
                continue;
            }
            if entries.len() == MAX_ENTRIES {
                error = Some(Text::TooManyEntries);
                break;
            }
            let path = item.path();
            let entry = match read_bounded(&path, MAX_FILE)
                .and_then(|b| String::from_utf8(b).map_err(std::io::Error::other))
            {
                Ok(text) => parse_startup(&id, &path, &text, search),
                Err(_) => invalid(&id, &path, Some(Text::FileUnreadable)),
            };
            // Reserve the filename even for unreadable or Hidden overrides.
            entries.insert(id, entry);
        }
        if error.is_some() {
            break;
        }
    }
    (entries.into_values().collect(), error)
}

fn invalid(id: &str, path: &Path, reason: Option<Text>) -> StartupEntry {
    StartupEntry {
        id: id.into(),
        name: id.into(),
        path: path.into(),
        command: vec![],
        dbus_name: None,
        terminal: false,
        directory: None,
        reason: reason.as_ref().map(Text::english),
        reason_text: reason,
    }
}

fn value(text: &str, key: &str) -> Option<String> {
    let mut main = false;
    text.lines().find_map(|line| {
        let line = line.trim();
        if line.starts_with('[') {
            main = line == "[Desktop Entry]";
        }
        if !main {
            return None;
        }
        let (k, v) = line.split_once('=')?;
        (k.trim() == key).then(|| v.trim().to_owned())
    })
}

pub fn parse_startup(id: &str, path: &Path, text: &str, search: &[PathBuf]) -> StartupEntry {
    let Some((entry, _)) = parse(text) else {
        return invalid(id, path, Some(Text::InvalidDesktopEntry));
    };
    let mut result = invalid(id, path, None);
    result.name = entry
        .name
        .clone()
        .filter(|n| !n.is_empty())
        .and_then(|n| unescape(&n).ok())
        .unwrap_or_else(|| id.into())
        .chars()
        .take(256)
        .collect();
    result.terminal = entry.terminal;
    let reason = if entry.hidden {
        Some(Text::Hidden)
    } else if value(text, "Type").as_deref() != Some("Application") {
        Some(Text::InvalidType)
    } else if entry.visibility_malformed
        || (entry.only_show_in.is_some() && entry.not_show_in.is_some())
    {
        Some(Text::InvalidAudience)
    } else if !entry_visible_on_seeddesk(&entry) {
        Some(Text::ExcludedDesktop)
    } else if entry.name.as_ref().is_none_or(|s| s.is_empty()) {
        Some(Text::MissingName)
    } else if entry.name.as_ref().is_some_and(|s| unescape(s).is_err()) {
        Some(Text::InvalidNameEscaping)
    } else if entry.name.as_ref().is_some_and(|s| s.chars().count() > 256) {
        Some(Text::NameTooLong)
    } else if entry.try_exec.as_deref().is_some_and(|s| {
        unescape(s)
            .ok()
            .and_then(|s| executable(&s, search))
            .is_none()
    }) {
        Some(Text::TryExecUnavailable)
    } else {
        None
    };
    if let Some(reason) = reason {
        result.reason = Some(reason.english());
        result.reason_text = Some(reason);
        return result;
    }
    result.dbus_name = entry
        .dbus_activatable
        .then(|| id.strip_suffix(".desktop").unwrap_or(id))
        .filter(|name| valid_dbus_application_name(name))
        .map(str::to_owned);
    result.directory = value(text, "Path")
        .filter(|s| !s.is_empty())
        .and_then(|s| unescape(&s).ok())
        .map(PathBuf::from);
    if value(text, "Path").is_some_and(|s| !s.is_empty())
        && result.directory.as_ref().is_none_or(|p| !p.is_absolute())
    {
        result.reason = Some(Text::InvalidDirectory.english());
        result.reason_text = Some(Text::InvalidDirectory);
        return result;
    }
    match startup_arguments(
        entry.exec.as_deref().unwrap_or(""),
        &result.name,
        entry.icon.as_deref().unwrap_or(""),
        path,
    ) {
        Ok(mut command) if !command.is_empty() => {
            if let Some(exe) = executable(&command[0], search) {
                command[0] = exe.to_string_lossy().into_owned();
            } else if result.dbus_name.is_none() {
                result.reason = Some(Text::CommandUnavailable.english());
                result.reason_text = Some(Text::CommandUnavailable);
                return result;
            }
            result.command = command;
        }
        _ if result.dbus_name.is_some() => {}
        _ => {
            result.reason = Some(Text::InvalidExec.english());
            result.reason_text = Some(Text::InvalidExec);
            return result;
        }
    }
    result.reason = None;
    result.reason_text = None;
    result
}

/// Desktop Entry quoting and field expansion, with no shell evaluation.
pub(super) fn startup_arguments(
    exec: &str,
    name: &str,
    icon: &str,
    path: &Path,
) -> Result<Vec<String>, ()> {
    let decoded = unescape(exec)?;
    let mut chars = decoded.chars();
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quoted = false;
    let mut closed_quote = false;
    let mut started = false;
    while let Some(c) = chars.next() {
        if closed_quote && !c.is_whitespace() {
            return Err(());
        }
        match c {
            '"' => {
                if quoted {
                    quoted = false;
                    closed_quote = true;
                } else {
                    if started {
                        return Err(());
                    }
                    quoted = true;
                }
                started = true;
            }
            '%' if quoted => {
                if chars.next() != Some('%') {
                    return Err(());
                }
                token.push_str("%%");
            }
            '$' | '`' if quoted => return Err(()),
            '\\' if quoted => match chars.next() {
                Some(c @ ('"' | '`' | '$' | '\\')) => {
                    token.push(c);
                    started = true;
                }
                _ => return Err(()),
            },
            c if c.is_whitespace() && !quoted => {
                if started {
                    tokens.push(std::mem::take(&mut token));
                    started = false;
                }
                closed_quote = false;
            }
            '\'' | '\\' | '>' | '<' | '~' | '|' | '&' | ';' | '$' | '*' | '?' | '#' | '(' | ')'
            | '`'
                if !quoted =>
            {
                return Err(())
            }
            c => {
                token.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return Err(());
    }
    if started {
        tokens.push(token);
    }
    let mut result = Vec::new();
    let mut files = 0;
    for token in tokens {
        if token == "%i" {
            result.extend(exec_icon_arguments(icon)?);
            continue;
        }
        let mut expanded = String::new();
        let mut chars = token.chars();
        let mut removed = false;
        while let Some(c) = chars.next() {
            if c != '%' {
                expanded.push(c);
                continue;
            }
            match chars.next() {
                Some('%') => expanded.push('%'),
                Some('c') => expanded.push_str(name),
                Some('k') => expanded.push_str(&desktop_file_location(Some(path))),
                Some(code @ ('f' | 'F' | 'u' | 'U')) => {
                    if matches!(code, 'F' | 'U') && token != format!("%{code}") {
                        return Err(());
                    }
                    files += 1;
                    removed = true;
                    if files > 1 {
                        return Err(());
                    }
                }
                Some('d' | 'D' | 'n' | 'N' | 'v' | 'm') => removed = true,
                _ => return Err(()),
            }
        }
        if !expanded.is_empty() || !removed {
            result.push(expanded);
        }
    }
    if result.len() > 256 || result.iter().map(String::len).sum::<usize>() > 8192 {
        return Err(());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn body(extra: &str) -> String {
        format!("[Desktop Entry]\nType=Application\nName=Startup fixture\nExec=/bin/true\n{extra}")
    }
    #[test]
    fn xdg_precedence_is_case_sensitive_and_reserves_hidden_and_unreadable_overrides() {
        let root = tempfile::tempdir().unwrap();
        let user = root.path().join("user");
        let system = root.path().join("system");
        fs::create_dir(&user).unwrap();
        fs::create_dir(&system).unwrap();
        seeddesk_atomic_file::write(system.join("same.desktop"), body("")).unwrap();
        seeddesk_atomic_file::write(user.join("same.desktop"), "[Desktop Entry]\nHidden=true\n")
            .unwrap();
        seeddesk_atomic_file::write(system.join("broken.desktop"), body("")).unwrap();
        fs::create_dir(user.join("broken.desktop")).unwrap();
        seeddesk_atomic_file::write(system.join("Same.desktop"), body("NoDisplay=true\n")).unwrap();
        let (rows, error) = scan(&[user, system], &[]);
        assert!(error.is_none());
        assert_eq!(rows.len(), 3);
        assert!(rows
            .iter()
            .find(|r| r.id == "same.desktop")
            .unwrap()
            .reason
            .as_ref()
            .unwrap()
            .contains("Hidden"));
        assert!(rows
            .iter()
            .find(|r| r.id == "broken.desktop")
            .unwrap()
            .reason
            .as_ref()
            .unwrap()
            .contains("Cannot read"));
        assert!(rows
            .iter()
            .find(|r| r.id == "Same.desktop")
            .unwrap()
            .reason
            .is_none());
    }
    #[test]
    fn startup_audience_tryexec_and_nodisplay_are_not_menu_rules() {
        let entry = |extra: &str| {
            parse_startup(
                "fixture.desktop",
                Path::new("/config/fixture.desktop"),
                &body(extra),
                &[PathBuf::from("/bin")],
            )
        };
        for extra in [
            "NoDisplay=true\n",
            "OnlyShowIn=SeedDesk;\n",
            "NotShowIn=GNOME;\n",
            "TryExec=true\n",
        ] {
            assert!(entry(extra).reason.is_none(), "{extra}");
        }
        for extra in [
            "OnlyShowIn=seeddesk;\n",
            "NotShowIn=SeedDesk;\n",
            "OnlyShowIn=SeedDesk;\nNotShowIn=Other;\n",
            "TryExec=/definitely/missing\n",
            "TryExec=relative/true\n",
            "OnlyShowIn=SeedDesk\\q;\n",
        ] {
            assert!(entry(extra).reason.is_some(), "{extra}");
        }
        let dir = tempfile::tempdir().unwrap();
        let nonexec = dir.path().join("noexec");
        seeddesk_atomic_file::write(&nonexec, "data").unwrap();
        assert!(entry(&format!("TryExec={}\n", nonexec.display()))
            .reason
            .is_some());
        fs::set_permissions(&nonexec, fs::Permissions::from_mode(0o010)).unwrap();
        assert_eq!(
            entry(&format!("TryExec={}\n", nonexec.display()))
                .reason
                .is_none(),
            unsafe { libc::getuid() } == 0,
            "a group execute bit does not grant its owner execute access"
        );
    }
    #[test]
    fn xdg_locations_ignore_relative_values_and_keep_search_order() {
        let too_many = directories(Path::new("/home/a"), None, Some(&["/system"; 33].join(":")));
        assert!(scan(&too_many, &[])
            .1
            .unwrap()
            .contains("32 startup directories"));
        assert_eq!(
            directories(
                Path::new("/home/a"),
                Some("relative"),
                Some("/first:relative:/last")
            ),
            vec![
                PathBuf::from("/home/a/.config/autostart"),
                PathBuf::from("/first/autostart"),
                PathBuf::from("/last/autostart")
            ]
        );
        assert_eq!(
            directories(Path::new("/home/a"), Some("/custom"), None)[0],
            PathBuf::from("/custom/autostart")
        );
    }
    #[test]
    fn launch_fields_keep_argv_working_directory_terminal_and_dbus_identity() {
        assert_eq!(
            startup_arguments(
                "/bin/true %i %c %k %U %% \"two words\" \"\"",
                "A name",
                "an-icon",
                Path::new("/config/a.desktop")
            )
            .unwrap(),
            vec![
                "/bin/true",
                "--icon",
                "an-icon",
                "A name",
                "/config/a.desktop",
                "%",
                "two words",
                ""
            ]
        );
        assert!(startup_arguments("/bin/true %Q", "a", "", Path::new("/a")).is_err());
        assert!(startup_arguments("/bin/true \"unclosed", "a", "", Path::new("/a")).is_err());
        for invalid in [
            "/bin/true prefix%U",
            "/bin/true \"%c\"",
            "/bin/true 'two words'",
            "/bin/true \"$HOME\"",
            "/bin/true \"partial\"quote",
        ] {
            assert!(
                startup_arguments(invalid, "a", "", Path::new("/a")).is_err(),
                "{invalid}"
            );
        }
        assert_eq!(
            startup_arguments(r#"/bin/true "\\$HOME \\\\ %%""#, "a", "", Path::new("/a")).unwrap(),
            vec!["/bin/true", "$HOME \\ %"]
        );
        let entry=parse_startup("org.example.Startup.desktop",Path::new("/config/a.desktop"),"[Desktop Entry]\nType=Application\nName=A\nDBusActivatable=true\nTerminal=true\nPath=/some\\splace\n",&[]);
        assert!(entry.reason.is_none());
        assert_eq!(entry.dbus_name.as_deref(), Some("org.example.Startup"));
        assert!(entry.terminal);
        assert_eq!(entry.directory, Some(PathBuf::from("/some place")));
    }
}

//! Authoritative launcher and autologin consumers; advisory discovery is account-only.
use super::*;
use std::collections::BTreeMap;

const SOCKET: &str = "seeddesk-launcher.socket";

pub(super) const UNIT_DIRECTORIES: &[&str] = &[
    "/etc/systemd/system",
    "/run/systemd/system",
    "/usr/lib/systemd/system",
    "/usr/local/lib/systemd/system",
    "/lib/systemd/system",
    "/run/systemd/generator",
    "/run/systemd/generator.early",
    "/run/systemd/generator.late",
    "/run/systemd/transient",
];

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Reference {
    pub(super) object: &'static str,
    pub(super) breaking: bool,
    pub(super) description: String,
}
pub(super) fn unit_reference(text: &str) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || "@_.:-%\\".contains(ch)))
        .any(|word| {
            word == SOCKET
                || ((word.starts_with("seeddesk-launcher@") || word.starts_with("seeddesk-login@"))
                    && word.ends_with(".service"))
        })
}
pub(super) fn own_unit(unit: &str) -> bool {
    matches!(
        unit,
        SOCKET
            | "seeddesk-launcher@.service"
            | "seeddesk.service"
            | "seeddesk-login.service"
            | "seeddesk-background-work.service"
            | "seeddesk-restart.service"
    ) || ((unit.starts_with("seeddesk-launcher@") || unit.starts_with("seeddesk-login@"))
        && unit.ends_with(".service"))
}
fn reference(object: &'static str, breaking: bool, description: String) -> Reference {
    Reference {
        object,
        breaking,
        description,
    }
}

/// Walk configuration without following directory links. Leaf links are
/// reported independently (not a licence to walk out of a scratch root).
pub(super) fn files(root: &Root<'_>, absolute: &str, result: &mut Vec<String>) -> Result<()> {
    ensure!(
        result.len() < 8192 && Path::new(absolute).components().count() < 48,
        "configuration tree exceeds its inspection limit"
    );
    let Some(_parent) = root.directory(
        Path::new(absolute)
            .parent()
            .context("configuration has no parent")?
            .to_str()
            .context("invalid configuration parent")?,
    )?
    else {
        return Ok(());
    };
    let path = root.at(absolute)?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect dependent configuration {absolute}"))
        }
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        let Some(directory) = root.directory(absolute)? else {
            return Ok(());
        };
        let mut children = fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<Result<Vec<_>>>()?;
        children.sort();
        for child in children {
            let child = format!(
                "{absolute}/{}",
                child
                    .to_str()
                    .context("configuration filename is not UTF-8")?
            );
            files(root, &child, result)?;
        }
    } else {
        result.push(absolute.to_owned());
    }
    Ok(())
}
fn text(root: &Root<'_>, absolute: &str) -> Result<Option<String>> {
    utf8(root.regular(absolute, CONFIG_LIMIT)?, absolute)
}
fn utf8(bytes: Option<Vec<u8>>, absolute: &str) -> Result<Option<String>> {
    bytes
        .map(|bytes| {
            String::from_utf8(bytes)
                .map_err(|_| anyhow::anyhow!("{absolute} is not readable UTF-8 text"))
        })
        .transpose()
}

// Resolve leaf unit links ourselves, inside the scratch root as well as on
// the host. Parent directories and the final descriptor remain no-follow and
// protected; canonicalize/open on the original link could escape those fences.
pub(super) fn unit_path(root: &Root<'_>, path: &Path) -> Result<String> {
    let mut normalized = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => normalized.push(name),
            Component::ParentDir => {
                // Do not erase a directory symlink with lexical "..": the
                // actual target may escape even if the normalized path does not.
                if root
                    .directory(
                        normalized
                            .to_str()
                            .context("unit link target is not UTF-8")?,
                    )?
                    .is_none()
                {
                    return normalized
                        .to_str()
                        .map(str::to_owned)
                        .context("unit link target is not UTF-8");
                }
                normalized.pop();
            }
            _ => anyhow::bail!("invalid unit link target"),
        }
    }
    // Distribution unit links still name /lib on merged-/usr hosts. Accept
    // only this exact root-owned compatibility link, never arbitrary parents.
    if normalized.starts_with("/lib/systemd/system") {
        match fs::symlink_metadata(root.at("/lib")?) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                ensure!(
                    (root.owner)(metadata.uid()),
                    "/lib is not a root-owned compatibility link"
                );
                let target = match fs::read_link(root.at("/lib")?) {
                    Ok(target) => target,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        return Ok(normalized
                            .to_str()
                            .context("unit path is not UTF-8")?
                            .to_owned())
                    }
                    Err(error) => {
                        return Err(error).context("read the system unit compatibility link")
                    }
                };
                ensure!(
                    matches!(target.to_str(), Some("usr/lib" | "/usr/lib")),
                    "/lib does not name the system unit directory"
                );
                normalized = Path::new("/usr/lib").join(normalized.strip_prefix("/lib")?);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).context("inspect the system unit compatibility directory")
            }
        }
    }
    normalized
        .to_str()
        .map(str::to_owned)
        .context("unit link target is not UTF-8")
}

pub(super) enum UnitConfig {
    Text(String),
    LauncherAlias(String),
}

pub(super) fn unit_text(root: &Root<'_>, absolute: &str) -> Result<Option<UnitConfig>> {
    unit_text_guarded(root, absolute, &mut |_| Ok(()))
}

pub(super) fn unit_text_guarded(
    root: &Root<'_>,
    absolute: &str,
    inspect: &mut impl FnMut(&Path) -> Result<()>,
) -> Result<Option<UnitConfig>> {
    inspect(Path::new(absolute))?;
    let mut path = unit_path(root, Path::new(absolute))?;
    let mut visited = BTreeSet::new();
    loop {
        // Check raw targets before normalization can inspect parents, and the
        // resolved path before access: merged-/usr can add a component.
        inspect(Path::new(&path))?;
        // A mask is not a unit file and has no configuration to inspect.
        if path == "/dev/null" {
            return Ok(None);
        }
        ensure!(
            UNIT_DIRECTORIES
                .iter()
                .any(|dir| Path::new(&path).starts_with(dir)),
            "unit link leaves the systemd unit directories; it could hide a launcher reference"
        );
        ensure!(
            visited.len() < 40 && visited.insert(path.clone()),
            "unit link is cyclic or exceeds the inspection limit"
        );
        if !root.fence(&path)? {
            return Ok(None);
        }
        let metadata = match fs::symlink_metadata(root.at(&path)?) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("inspect a possible launcher consumer"),
        };
        if path != absolute
            && Path::new(&path)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(own_unit)
        {
            return Ok(Some(UnitConfig::LauncherAlias(path)));
        }
        if !metadata.file_type().is_symlink() {
            return Ok(
                utf8(root.read_regular(&path, CONFIG_LIMIT, true)?, &path)?.map(UnitConfig::Text)
            );
        }
        ensure!(
            (root.owner)(metadata.uid()),
            "unit link is not root-owned; it could hide a launcher reference"
        );
        let target = match fs::read_link(root.at(&path)?) {
            Ok(target) => target,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("read a possible launcher alias"),
        };
        let target = if target.is_absolute() {
            target
        } else {
            Path::new(&path).parent().unwrap().join(target)
        };
        inspect(&target)?;
        path = unit_path(root, &target)?;
    }
}
pub(super) fn could_not_check(
    result: &mut BTreeSet<Reference>,
    object: &'static str,
    breaking: bool,
    path: &str,
    error: &anyhow::Error,
) {
    result.insert(reference(object, breaking, format!("Could not check {path}: {error:#}. {}", if breaking {
        if object == "session" { "This could hide autologin into SeedDesk. Make this configuration readable as a bounded regular file or turn autologin off before uninstalling." }
        else { "This could hide a hard dependency on SeedDesk's launcher. Make the unit configuration readable before uninstalling." }
    } else {
        match object {
            "launcher" => "This unit configuration could contain a launcher reference. The file is kept; inspect it yourself if needed.",
            "session" => "This file could remember SeedDesk as a login session. The file is kept; inspect it yourself if needed.",
            "pam" => "This PAM policy could include SeedDesk's legacy service. The file is kept; inspect it yourself if needed.",
            _ => "This rule could name SeedDesk's restart action. The file is kept; inspect it yourself if needed.",
        }
    })));
}
fn checked_text(
    root: &Root<'_>,
    path: &str,
    object: &'static str,
    breaking: bool,
    result: &mut BTreeSet<Reference>,
) -> Option<String> {
    match text(root, path) {
        Ok(contents) => contents,
        Err(error) => {
            could_not_check(result, object, breaking, path, &error);
            None
        }
    }
}
fn gather(
    root: &Root<'_>,
    path: &str,
    paths: &mut Vec<String>,
    object: &'static str,
    breaking: bool,
    result: &mut BTreeSet<Reference>,
) {
    if let Err(error) = files(root, path, paths) {
        could_not_check(result, object, breaking, path, &error);
    }
}
pub(super) fn seeddesk_session(value: &str) -> bool {
    value.eq_ignore_ascii_case("seeddesk")
        || value.eq_ignore_ascii_case("seeddesk.desktop")
        || (Path::new(value).is_absolute()
            && Path::new(value)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("seeddesk.desktop")))
        || value.contains(concat!(
            crate::seeddesk_location!(SESSION_PROGRAM_DIRECTORY),
            "/"
        ))
}
fn keyfile_true(value: &str) -> bool {
    // GDM parses the string itself; AccountsService writes "True".
    value.eq_ignore_ascii_case("true") || value == "1"
}
pub(super) fn uncommented(contents: &str) -> String {
    contents
        .lines()
        .filter(|line| !matches!(line.trim().chars().next(), Some('#' | ';')))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn sddm_values(contents: &str, wanted_section: &str) -> BTreeMap<String, String> {
    let mut section = "";
    let mut values = BTreeMap::new();
    for line in contents.lines() {
        // SDDM's ConfigReader strips inline # comments, uses exact key/section
        // names and overwrites earlier values, including an empty string.
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some((key, value)) = line.split_once('=') {
            if section == wanted_section {
                values.insert(key.trim().to_owned(), value.trim().to_owned());
            }
        } else if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = name;
        }
    }
    values
}

fn sddm(root: &Root<'_>, result: &mut BTreeSet<Reference>) {
    let mut effective = BTreeMap::new();
    for location in [
        "/usr/lib/sddm/sddm.conf.d",
        "/etc/sddm.conf.d",
        "/etc/sddm.conf",
    ] {
        let paths = match sddm_paths(root, location) {
            Ok(paths) => paths,
            Err(error) => {
                could_not_check(result, "session", true, location, &error);
                continue;
            }
        };
        for path in paths {
            if let Some(contents) = checked_text(root, &path, "session", true, result) {
                for (key, value) in sddm_values(&contents, "Autologin") {
                    effective.insert(key, (value, path.clone()));
                }
            }
        }
    }
    let automatic = effective
        .get("User")
        .is_some_and(|(user, _)| !user.is_empty());
    let session = effective.get("Session");
    let fallback = automatic && session.is_none_or(|(value, _)| value.is_empty());
    if let Some((value, path)) = session.filter(|(value, _)| automatic && seeddesk_session(value)) {
        result.insert(reference("session", true, format!("{path} selects SeedDesk in SDDM's effective Autologin Session ({value}). Choose another SDDM autologin session or turn autologin off before uninstalling.")));
    }
    if !fallback {
        return;
    }
    let path = "/var/lib/sddm/state.conf";
    if let Some(contents) = checked_text(root, path, "session", true, result) {
        if sddm_values(&contents, "Last")
            .get("Session")
            .is_some_and(|value| seeddesk_session(value))
        {
            result.insert(reference("session", true, format!("{path} remembers SeedDesk for SDDM. Autologin has an empty Session and uses this selection. Select another SDDM autologin session or disable autologin before uninstalling.")));
        }
    }
}

fn sddm_paths(root: &Root<'_>, location: &str) -> Result<Vec<String>> {
    if location == "/etc/sddm.conf" {
        return Ok(vec![location.to_owned()]);
    }
    let Some(directory) = root.directory(location)? else {
        return Ok(Vec::new());
    };
    let mut paths = Vec::new();
    // SDDM enumerates only immediate files, not subdirectories. An unrelated
    // nested tree must not consume this inspection budget or cause a refusal.
    for entry in fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))? {
        let entry = entry?;
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("inspect an SDDM configuration entry"),
        };
        if kind.is_dir() {
            continue;
        }
        ensure!(
            paths.len() < 8192,
            "SDDM configuration exceeds its inspection limit"
        );
        let name = entry.file_name();
        paths.push(format!(
            "{location}/{}",
            name.to_str()
                .context("SDDM configuration filename is not UTF-8")?
        ));
    }
    paths.sort();
    Ok(paths)
}

pub(super) fn scan_unit(
    root: &Root<'_>,
    path: &str,
    result: &mut BTreeSet<Reference>,
) -> Result<()> {
    let leaf = Path::new(path).file_name().unwrap().to_string_lossy();
    let parent = Path::new(path)
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy();
    let unit = if let Some(unit) = parent.strip_suffix(".d") {
        unit
    } else {
        &leaf
    };
    let metadata = match fs::symlink_metadata(root.at(path)?) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            could_not_check(result, "launcher", false, path, &error.into());
            return Ok(());
        }
    };
    let enablement = parent.ends_with(".wants") || parent.ends_with(".requires");
    if metadata.file_type().is_symlink() && enablement {
        if parent.ends_with(".wants") {
            return Ok(());
        }
        let target = match fs::read_link(root.at(path)?) {
            Ok(target) => target,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                could_not_check(result, "launcher", false, path, &error.into());
                return Ok(());
            }
        };
        if target == Path::new("/dev/null") {
            return Ok(());
        }
        if unit_reference(&leaf) || unit_reference(&target.to_string_lossy()) {
            if path == crate::locations::LAUNCHER_ENABLEMENT_PATH {
                return Ok(());
            }
            result.insert(reference("launcher", true, format!("Enablement link {path} names SeedDesk's launcher or console login. Hard dependencies must be removed. Review that link yourself, then run sudo systemctl daemon-reload if you change it.")));
        }
        return Ok(());
    }
    if own_unit(unit) {
        return Ok(());
    }
    let contents = match unit_text(root, path) {
        Ok(Some(UnitConfig::Text(contents))) => contents,
        Ok(Some(UnitConfig::LauncherAlias(target))) => {
            result.insert(reference("launcher", true, format!("Unit alias {path} selects SeedDesk's launcher or console login at {target}. Remove this alias yourself and run sudo systemctl daemon-reload before uninstalling.")));
            return Ok(());
        }
        Ok(None) => return Ok(()),
        Err(error) => {
            could_not_check(result, "launcher", false, path, &error);
            return Ok(());
        }
    };
    let contents = uncommented(&contents).replace("\\\n", " ");
    // Only hard dependencies break when the launcher disappears.
    for line in contents.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        if matches!(key.trim(), "Requires" | "Requisite" | "BindsTo") && unit_reference(value) {
            result.insert(reference("launcher", true, format!("{path} names SeedDesk's launcher or console login in {}. Remove that dependency from this unit or drop-in and run sudo systemctl daemon-reload before uninstalling.", key.trim())));
        }
    }

    Ok(())
}

/// The display managers' own configuration that can select an autologin
/// session. GDM reads one keyfile, `custom.conf` (Debian builds it as
/// `daemon.conf`); the rest of its directory is scripts it runs, such as
/// Fedora's `Xsession` link and `PreSession/Default`, never configuration.
pub(super) fn display_manager_files(
    root: &Root<'_>,
    result: &mut BTreeSet<Reference>,
) -> Vec<String> {
    let mut paths = Vec::new();
    for path in [
        "/etc/lightdm",
        "/etc/xdg/lightdm/lightdm.conf.d",
        "/usr/share/lightdm/lightdm.conf.d",
        "/etc/gdm3/custom.conf",
        "/etc/gdm3/daemon.conf",
        "/etc/gdm/custom.conf",
        "/etc/gdm/daemon.conf",
        "/etc/lxdm",
        "/etc/greetd",
    ] {
        gather(root, path, &mut paths, "session", true, result);
    }
    paths
}
pub(super) fn discover(root: &Root<'_>, host: &mut impl Host) -> Result<Vec<Reference>> {
    let mut result = BTreeSet::new();
    // A template has no running unit of its own. Query the socket and every
    // manager-listed instance; the file scan below covers unloaded templates.
    let mut units = BTreeSet::from([SOCKET.to_owned()]);
    let instances = host.command(
        crate::SYSTEMCTL_PATH,
        &[
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
            "seeddesk-launcher@*.service",
            "seeddesk-login@*.service",
        ],
        false,
    )?;
    for line in instances.lines() {
        let name = line
            .split_whitespace()
            .next()
            .context("systemd could not name a launcher instance")?;
        ensure!(
            own_unit(name),
            "systemd returned an unexpected launcher instance"
        );
        units.insert(name.to_owned());
    }
    for unit in units {
        let reverse = host.command(
            crate::SYSTEMCTL_PATH,
            &[
                "list-dependencies",
                "--reverse",
                "--all",
                "--plain",
                "--no-pager",
                &unit,
            ],
            false,
        )?;
        // Only reverse dependency candidates. The socket's implicit Before
        // (sockets.target, shutdown.target) is not dependency evidence.
        let candidates: BTreeSet<_> = reverse
            .lines()
            .map(|line| line.trim().trim_start_matches(['●', '○']).trim())
            .filter(|name| !name.is_empty())
            .collect();
        for name in candidates {
            if name == unit {
                continue;
            }
            if own_unit(name) {
                continue;
            }
            // Reverse listings include transitive targets. Ask each candidate
            // whether it directly names a launcher before refusing its removal.
            let properties = host.command(
                crate::SYSTEMCTL_PATH,
                &[
                    "show",
                    "--property=Requires",
                    "--property=Requisite",
                    "--property=BindsTo",
                    "--no-pager",
                    "--",
                    name,
                ],
                false,
            )?;
            let breaking = properties.lines().any(|line| {
                line.split_once('=').is_some_and(|(key, value)| {
                    matches!(key, "Requires" | "Requisite" | "BindsTo") && unit_reference(value)
                })
            });
            if breaking {
                result.insert(reference("launcher", true, format!("Unit {name} depends directly on {unit}. Remove that dependency from the unit or its drop-in and run sudo systemctl daemon-reload before uninstalling.")));
            }
        }
    }
    let mut scanned = BTreeSet::new();
    for directory in UNIT_DIRECTORIES {
        let directory = match unit_path(root, Path::new(directory)) {
            Ok(path) => path,
            Err(error) => {
                could_not_check(&mut result, "launcher", false, directory, &error);
                continue;
            }
        };
        if !scanned.insert(directory.clone()) {
            continue;
        }
        let mut paths = Vec::new();
        gather(root, &directory, &mut paths, "launcher", false, &mut result);
        for path in paths {
            scan_unit(root, &path, &mut result)?;
        }
    }
    let dm_files = display_manager_files(root, &mut result);
    let mut automatic_accounts = BTreeSet::new();
    let mut default_seeddesk = Vec::new();
    sddm(root, &mut result);
    for path in dm_files {
        let Some(contents) = checked_text(root, &path, "session", true, &mut result) else {
            continue;
        };
        let mut gdm_auto = None;
        let mut gdm_timed = None;
        let mut gdm_auto_enabled = false;
        let mut gdm_timed_enabled = false;
        let mut section = String::new();
        for line in uncommented(&contents).lines() {
            let line = line.trim();
            if line.starts_with('[') {
                section = line.to_ascii_lowercase();
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().trim_matches(['\'', '"']);
            if matches!(key.as_str(), "autologin-user" | "autologin") && !value.is_empty() {
                automatic_accounts.insert(value.to_owned());
            }
            if key == "automaticlogin" {
                gdm_auto = Some(value.to_owned());
            }
            if key == "timedlogin" {
                gdm_timed = Some(value.to_owned());
            }
            if key == "automaticloginenable" {
                gdm_auto_enabled = keyfile_true(value);
            }
            if key == "timedloginenable" {
                gdm_timed_enabled = keyfile_true(value);
            }
            if !seeddesk_session(value) {
                continue;
            }
            let explicit_auto = matches!(
                key.as_str(),
                "autologin-session" | "automaticloginsession" | "timedloginsession"
            ) || section == "[autologin]"
                || (path.contains("/greetd/") && section == "[initial_session]");
            if matches!(key.as_str(), "user-session" | "defaultsession" | "session") {
                default_seeddesk.push(path.clone());
            }
            if explicit_auto {
                result.insert(reference("session", true, format!("{path} selects SeedDesk in {key}. Choose another autologin session or turn autologin off in this configuration before uninstalling.")));
            }
        }
        // GDM's autologin commonly uses AccountsService's remembered session; each
        // candidate keyfile is evaluated on its own so an inactive alternative
        // spelling cannot clear an active autologin from another keyfile.
        if gdm_auto_enabled {
            if let Some(user) = gdm_auto.filter(|user| !user.is_empty()) {
                automatic_accounts.insert(user);
            }
        }
        if gdm_timed_enabled {
            if let Some(user) = gdm_timed.filter(|user| !user.is_empty()) {
                automatic_accounts.insert(user);
            }
        }
    }
    let automatic_user = !automatic_accounts.is_empty();
    let mut selections = Vec::new();
    for user in &automatic_accounts {
        // Autologin configuration is root-observed, never an account reply.
        // A selected name must be one leaf before using it in AccountsService.
        if user.contains('/') || matches!(user.as_str(), "" | "." | "..") {
            could_not_check(
                &mut result,
                "session",
                true,
                "the autologin account name",
                &anyhow!("not a single account name"),
            );
            continue;
        }
        gather(
            root,
            &format!("/var/lib/AccountsService/users/{user}"),
            &mut selections,
            "session",
            true,
            &mut result,
        );
    }
    if let Some(passwd) = automatic_user
        .then(|| checked_text(root, "/etc/passwd", "session", true, &mut result))
        .flatten()
    {
        for account in passwd.lines() {
            let fields: Vec<_> = account.split(':').collect();
            // Explicitly selected service accounts need the same check.
            if !automatic_accounts.contains(fields[0]) {
                continue;
            }
            if let Some(home) = fields
                .get(5)
                .filter(|home| home.starts_with('/') && **home != "/")
            {
                for suffix in ["/.dmrc", "/.config/desktop-session"] {
                    let path = format!("{home}{suffix}");
                    gather(root, &path, &mut selections, "session", true, &mut result);
                }
            }
        }
    }
    for path in selections {
        let Some(contents) = checked_text(root, &path, "session", true, &mut result) else {
            continue;
        };
        if uncommented(&contents).lines().any(|line| {
            line.split_once('=').is_some_and(|(key, value)| {
                matches!(key.trim(), "Session" | "XSession") && seeddesk_session(value.trim())
            })
        }) {
            result.insert(reference("session", true, format!("{path} remembers the seeddesk session. An enabled display-manager autologin can use this selection. Choose another session for autologin or turn autologin off before uninstalling.")));
        }
    }
    if automatic_user {
        for path in default_seeddesk {
            result.insert(reference("session", true, format!("{path} selects SeedDesk as a default while display-manager autologin is configured. Select another session or disable autologin before uninstalling.")));
        }
    }
    Ok(result.into_iter().collect())
}

//! Account-only observations. Nothing here returns removal authority to root.
use super::{dependents as syntax, Root, CONFIG_LIMIT, SOCKET};
use anyhow::{ensure, Context, Result};
use std::{collections::BTreeSet, fs, io::Write, os::fd::AsRawFd, path::Path};

const ENTRY_LIMIT: usize = 8192;
const OUTPUT_LIMIT: usize = CONFIG_LIMIT as usize;
const INCOMPLETE: &str = "  Advisory discovery is incomplete; remaining sources were not checked. All referenced files are kept.\n";

fn inspect_path(entries: &mut usize, path: &Path) -> Result<()> {
    ensure!(
        *entries > 0,
        "configuration exceeds the 8192-entry inspection limit"
    );
    *entries -= 1;
    ensure!(
        path.components().count() < 48,
        "configuration exceeds its depth limit"
    );
    Ok(())
}

struct Scan<'a, 'b, W> {
    root: &'a Root<'a>,
    output: &'b mut W,
    entries: usize,
    bytes: usize,
    stopped: bool,
}

impl<W: Write> Scan<'_, '_, W> {
    fn emit(&mut self, message: &str) {
        if self.stopped {
            return;
        }
        // Escape control characters from filenames and file-derived values.
        let message: String = message
            .chars()
            .map(|ch| {
                if ch.is_control() {
                    ch.escape_debug().to_string()
                } else {
                    ch.to_string()
                }
            })
            .collect();
        let line = format!("  Advisory: {message}\n");
        if line.len() > self.bytes {
            let _ = self.output.write_all(INCOMPLETE.as_bytes());
            self.stopped = true;
        } else {
            self.bytes -= line.len();
            if self.output.write_all(line.as_bytes()).is_err() {
                self.stopped = true;
            }
        }
    }

    fn incomplete(&mut self, path: &str, error: &anyhow::Error) {
        self.emit(&format!("Could not check {path}: {error:#}. This source is incomplete; its possible references are kept for manual review."));
    }

    fn text(&mut self, path: &str) -> Option<String> {
        if self.stopped {
            return None;
        }
        if self.entries == 0 {
            self.incomplete(
                path,
                &anyhow::anyhow!("configuration exceeds the 8192-entry inspection limit"),
            );
            let _ = self.output.write_all(INCOMPLETE.as_bytes());
            self.stopped = true;
            return None;
        }
        let result = inspect_path(&mut self.entries, Path::new(path))
            .and_then(|()| self.root.regular(path, CONFIG_LIMIT))
            .and_then(|bytes| {
                bytes
                    .map(|bytes| String::from_utf8(bytes).context("not readable UTF-8 text"))
                    .transpose()
            });
        match result {
            Ok(text) => text,
            Err(error) => {
                self.incomplete(path, &error);
                None
            }
        }
    }

    fn names(&mut self, path: &str) -> Result<Vec<String>> {
        if self.stopped {
            return Ok(Vec::new());
        }
        let Some(directory) = self.root.directory(path)? else {
            return Ok(Vec::new());
        };
        let mut names = Vec::new();
        // descriptor-path: in-process lists this process's own pinned directory
        for entry in fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))? {
            // Charge every entry, including directories, before allocating it.
            ensure!(
                self.entries > 0,
                "configuration exceeds the 8192-entry inspection limit"
            );
            self.entries -= 1;
            let name = entry?.file_name();
            names.push(format!(
                "{path}/{}",
                name.to_str()
                    .context("configuration filename is not UTF-8")?
            ));
        }
        names.sort();
        Ok(names)
    }

    fn walk(&mut self, path: &str, paths: &mut Vec<String>) -> Result<()> {
        ensure!(
            Path::new(path).components().count() < 48,
            "configuration exceeds its depth limit"
        );
        let Some(_) = self.root.directory(
            Path::new(path)
                .parent()
                .context("configuration has no parent")?
                .to_str()
                .context("invalid parent")?,
        )?
        else {
            return Ok(());
        };
        let metadata = match fs::symlink_metadata(self.root.at(path)?) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            for child in self.names(path)? {
                self.walk(&child, paths)?;
            }
        } else {
            paths.push(path.to_owned());
        }
        Ok(())
    }

    fn paths(&mut self, path: &str) -> Vec<String> {
        let mut paths = Vec::new();
        if !self.stopped {
            if let Err(error) = self.walk(path, &mut paths) {
                self.incomplete(path, &error);
            }
        }
        paths
    }

    fn unit(&mut self, path: &str) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        let path_object = Path::new(path);
        inspect_path(&mut self.entries, path_object)?;
        let leaf = path_object
            .file_name()
            .context("unit has no name")?
            .to_string_lossy();
        let parent = path_object
            .parent()
            .and_then(Path::file_name)
            .context("unit has no parent")?
            .to_string_lossy();
        if (parent.ends_with(".wants") || parent.ends_with(".requires"))
            && fs::symlink_metadata(self.root.at(path)?)?
                .file_type()
                .is_symlink()
        {
            if parent.ends_with(".wants") && path != seeddesk::locations::LAUNCHER_ENABLEMENT_PATH {
                let target = fs::read_link(self.root.at(path)?)?;
                if target != Path::new("/dev/null")
                    && (syntax::unit_reference(&leaf)
                        || syntax::unit_reference(&target.to_string_lossy()))
                {
                    self.emit(&format!("Enablement link {path} names SeedDesk's launcher or console login. Wants links are kept; review this link yourself."));
                }
            }
            return Ok(());
        }
        let unit = parent.strip_suffix(".d").unwrap_or(&leaf);
        if syntax::own_unit(unit) {
            return Ok(());
        }
        let Some(syntax::UnitConfig::Text(text)) =
            syntax::unit_text_guarded(self.root, path, &mut |target| {
                inspect_path(&mut self.entries, target)
            })?
        else {
            return Ok(());
        };
        for line in syntax::uncommented(&text).replace("\\\n", " ").lines() {
            let Some((key, value)) = line.trim().split_once('=') else {
                continue;
            };
            if !matches!(key.trim(), "Requires" | "Requisite" | "BindsTo")
                && syntax::unit_reference(value)
            {
                self.emit(&format!("{path} names SeedDesk's launcher or console login in {}. Review this reference; uninstall leaves it unchanged.", key.trim()));
            }
        }
        Ok(())
    }

    fn manager(&mut self, command: &mut impl FnMut(&[&str]) -> Result<String>) -> Result<()> {
        let instances = command(&[
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
            "seeddesk-launcher@*.service",
            "seeddesk-login@*.service",
        ])?;
        let mut units = BTreeSet::from([SOCKET.to_owned()]);
        for line in instances.lines() {
            ensure!(
                self.entries > 0,
                "systemd instances exceed the inspection limit"
            );
            self.entries -= 1;
            let name = line
                .split_whitespace()
                .next()
                .context("systemd did not name a launcher instance")?;
            ensure!(
                syntax::own_unit(name),
                "systemd returned an unexpected launcher instance"
            );
            units.insert(name.to_owned());
        }
        for unit in units {
            if self.stopped {
                break;
            }
            let reverse = command(&[
                "list-dependencies",
                "--reverse",
                "--all",
                "--plain",
                "--no-pager",
                &unit,
            ])?;
            let candidates: BTreeSet<_> = reverse
                .lines()
                .map(|line| line.trim().trim_start_matches(['●', '○']).trim())
                .filter(|name| !name.is_empty())
                .collect();
            for name in candidates {
                ensure!(
                    self.entries > 0,
                    "systemd references exceed the inspection limit"
                );
                self.entries -= 1;
                if self.stopped {
                    break;
                }
                if name == unit {
                    continue;
                }
                if syntax::own_unit(name) {
                    self.emit(&format!("SeedDesk's own unit {name} refers to {unit}; this relationship is handled by the same uninstall plan."));
                    continue;
                }
                let properties = command(&[
                    "show",
                    "--property=Requires",
                    "--property=Requisite",
                    "--property=BindsTo",
                    "--no-pager",
                    "--",
                    name,
                ])?;
                let breaking = properties.lines().any(|line| {
                    line.split_once('=').is_some_and(|(key, value)| {
                        matches!(key, "Requires" | "Requisite" | "BindsTo")
                            && syntax::unit_reference(value)
                    })
                });
                if !breaking {
                    self.emit(&format!("Unit {name} is listed indirectly behind {unit}. This indirect reference is harmless once SeedDesk's own enablement is removed; the unit is left unchanged."));
                }
            }
        }
        Ok(())
    }

    fn remembered(&mut self, path: &str) {
        if let Some(text) = self.text(path) {
            if syntax::uncommented(&text).lines().any(|line| {
                let line = line.trim();
                !line.is_empty() && !line.starts_with('[') && !line.contains('=')
            }) {
                self.incomplete(
                    path,
                    &anyhow::anyhow!("malformed remembered-session record"),
                );
            }
            if syntax::uncommented(&text).lines().any(|line| {
                line.split_once('=').is_some_and(|(key, value)| {
                    matches!(key.trim(), "Session" | "XSession")
                        && syntax::seeddesk_session(value.trim())
                })
            }) {
                self.emit(&format!("{path} remembers the seeddesk session. Choose another session at next login; the file is kept. Root checks autologin separately."));
            }
        }
    }

    fn sessions(&mut self) {
        for directory in [
            "/etc/lightdm",
            "/etc/xdg/lightdm/lightdm.conf.d",
            "/usr/share/lightdm/lightdm.conf.d",
            "/etc/gdm3",
            "/etc/gdm",
            "/etc/lxdm",
            "/etc/greetd",
        ] {
            for path in self.paths(directory) {
                let Some(text) = self.text(&path) else {
                    continue;
                };
                let mut section = String::new();
                for line in syntax::uncommented(&text).lines() {
                    let line = line.trim();
                    if line.starts_with('[') {
                        section = line.to_ascii_lowercase();
                    }
                    if let Some((key, value)) = line.split_once('=') {
                        let key = key.trim().to_ascii_lowercase();
                        let explicit_auto = matches!(
                            key.as_str(),
                            "autologin-session" | "automaticloginsession" | "timedloginsession"
                        ) || section == "[autologin]"
                            || (path.contains("/greetd/") && section == "[initial_session]");
                        if !explicit_auto
                            && syntax::seeddesk_session(value.trim().trim_matches(['\'', '"']))
                        {
                            self.emit(&format!("{path} selects SeedDesk in {key}. This remembered/default selection is kept; root checks autologin separately."));
                        }
                    }
                }
            }
        }
        let mut effective = std::collections::BTreeMap::new();
        for location in [
            "/usr/lib/sddm/sddm.conf.d",
            "/etc/sddm.conf.d",
            "/etc/sddm.conf",
        ] {
            let paths = if location.ends_with(".conf") {
                vec![location.to_owned()]
            } else {
                match self.names(location) {
                    Ok(paths) => paths,
                    Err(error) => {
                        self.incomplete(location, &error);
                        continue;
                    }
                }
            };
            for path in paths {
                match fs::symlink_metadata(self.root.at(&path).unwrap()) {
                    Ok(metadata) if metadata.is_dir() => continue,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        self.incomplete(&path, &error.into());
                        continue;
                    }
                    Ok(_) => {}
                }
                if let Some(text) = self.text(&path) {
                    for (key, value) in syntax::sddm_values(&text, "Autologin") {
                        effective.insert(key, (value, path.clone()));
                    }
                }
            }
        }
        if effective
            .get("User")
            .is_none_or(|(value, _)| value.is_empty())
        {
            if let Some((value, path)) = effective
                .get("Session")
                .filter(|(value, _)| syntax::seeddesk_session(value))
            {
                self.emit(&format!("{path} selects SeedDesk in SDDM's effective Autologin Session ({value}). The account observation has no SDDM autologin User; the selection is kept. Root checks autologin separately."));
            }
        }
        let path = "/var/lib/sddm/state.conf";
        if let Some(text) = self.text(path) {
            if syntax::sddm_values(&text, "Last")
                .get("Session")
                .is_some_and(|value| syntax::seeddesk_session(value))
            {
                self.emit(&format!("{path} remembers SeedDesk for SDDM. Choose another session at next login; the file is kept. Root checks autologin separately."));
            }
        }
        // No account answer says whether one of these choices can authorize
        // autologin. Root independently inspects every selected account.
        for path in self.paths("/var/lib/AccountsService/users") {
            self.remembered(&path);
        }
        if let Some(passwd) = self.text("/etc/passwd") {
            for line in passwd.lines() {
                let fields: Vec<_> = line.split(':').collect();
                if fields.len() != 7 {
                    self.incomplete("/etc/passwd", &anyhow::anyhow!("malformed account record"));
                    continue;
                }
                if Path::new(fields[6])
                    .file_name()
                    .is_some_and(|name| matches!(name.to_str(), Some("nologin" | "false" | "sync")))
                {
                    continue;
                }
                if fields[5].starts_with('/') && fields[5] != "/" {
                    for suffix in ["/.dmrc", "/.config/desktop-session"] {
                        self.remembered(&format!("{}{suffix}", fields[5]));
                    }
                }
            }
        }
    }

    fn policies(&mut self) {
        for (directories, needle) in [
            (
                &[
                    "/etc/polkit-1/rules.d",
                    "/usr/share/polkit-1/rules.d",
                    "/etc/polkit-1/localauthority",
                    "/var/lib/polkit-1/localauthority",
                ][..],
                "org.seeddesk.restart",
            ),
            (&["/etc/pam.d", "/usr/lib/pam.d"][..], "seeddesk-unlock"),
            (&["/etc/apparmor.d"][..], "seeddesk-userns"),
        ] {
            for directory in directories {
                for path in self.paths(directory) {
                    if path.ends_with("/seeddesk-unlock")
                        || path == crate::user_namespaces::PROFILE_PATH
                    {
                        continue;
                    }
                    if let Some(text) = self.text(&path) {
                        if syntax::uncommented(&text).contains(needle) {
                            self.emit(&format!("{path} refers to {needle}. This reference is reported and kept; review it yourself once SeedDesk is gone."));
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn scan(
    root: &Root<'_>,
    output: &mut impl Write,
    command: &mut impl FnMut(&[&str]) -> Result<String>,
) {
    let mut scan = Scan {
        root,
        output,
        entries: ENTRY_LIMIT,
        bytes: OUTPUT_LIMIT,
        stopped: false,
    };
    scan.emit("Account observations only; they never authorize root removal. Unreadable sources are incomplete.");
    if let Err(error) = scan.manager(command) {
        scan.incomplete("systemd reverse dependencies", &error);
    }
    let mut scanned = BTreeSet::new();
    for directory in syntax::UNIT_DIRECTORIES {
        if scan.stopped {
            break;
        }
        match inspect_path(&mut scan.entries, Path::new(directory))
            .and_then(|()| syntax::unit_path(root, Path::new(directory)))
        {
            Ok(directory) if scanned.insert(directory.clone()) => {
                for path in scan.paths(&directory) {
                    if let Err(error) = scan.unit(&path) {
                        if !error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                        {
                            scan.incomplete(&path, &error);
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(error) => scan.incomplete(directory, &error),
        }
    }
    scan.sessions();
    scan.policies();
}

pub(crate) fn print(output: &mut impl Write) {
    // Also enforce the boundary here: future callers cannot accidentally run
    // the scanner before account_bridge's credential check.
    if let Err(error) = super::account::account_credentials() {
        let _ = writeln!(
            output,
            "Account advisory discovery refused before reading configuration: {error:#}"
        );
        return;
    }
    let root = Root {
        path: Path::new("/"),
        owner: seeddesk::owner_is_immutable_root,
    };
    scan(&root, output, &mut |arguments| {
        let mut command = std::process::Command::new(seeddesk::SYSTEMCTL_PATH);
        command
            .args(arguments)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .current_dir("/");
        let output = crate::process::bounded_command_output(
            &mut command,
            "observe advisory systemd references",
            std::time::Duration::from_secs(30),
            CONFIG_LIMIT as usize,
            CONFIG_LIMIT as usize,
            None,
        )?;
        String::from_utf8(output.stdout).context("systemd returned unreadable text")
    });
}

#[cfg(test)]
#[path = "advisory_tests.rs"]
mod tests;

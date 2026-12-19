//! The facts the private-terms check (`scripts/private_terms_check.py`)
//! holds a tree to, read for a sandbox by its trusted host.
//!
//! The check refuses every file of the tree that names a private detail of
//! the computer it is developed on: the account's home, the host name, the
//! Git user's address, the configured asset repositories and Gate Runner
//! Servers, and whatever the owner listed in
//! `$XDG_CONFIG_HOME/seeddesk/private-terms.json`. It is off unless that list
//! exists: on anyone else's computer the derived terms are ordinary words the
//! published tree holds. Inside a chat's sandbox, and inside the Merge
//! Manager's validation of a landing, those files are out of reach, so the
//! Mutator and the Merge Manager read them here, as the person, and hand what
//! they read as one file named by [`ENVIRONMENT`], mounted read-only at
//! [`MOUNT`]. Outside a sandbox the check reads the same facts itself; the
//! Python side turns either into the terms, so only the facts cross this
//! boundary, never the files they came from, and a gate decides exactly as a
//! terminal run does. `private_terms_fixture.json` beside this file holds the
//! two sides to one format.
//!
//! Without the list nothing else is read: the facts say it is
//! [`ListState::Absent`] and the check is off. A list that exists but cannot
//! be read is [`ListState::Unusable`], never absent: its problem goes into
//! the facts' `problems`, as does whatever else cannot be read, and the check
//! fails on each of them.

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// The variable naming the facts file (`ENVIRONMENT` in the check).
pub const ENVIRONMENT: &str = "SEEDDESK_PRIVATE_TERMS";
/// Where a sandbox sees the directory holding the facts.
pub const MOUNT: &str = "/run/seeddesk/private-terms";
pub const FILE: &str = "facts.json";
/// The format of the facts (`FACTS_SCHEMA` in the check).
pub const SCHEMA: u32 = 1;
/// The largest configuration file read whole (`MAX_BYTES` in the check).
pub const MAX_BYTES: u64 = 1024 * 1024;
/// The owner's list, the server list and the repository list, below their
/// configuration directories, and the clones below the home.
pub const LIST_FILE: &str = "seeddesk/private-terms.json";
pub const SERVERS_FILE: &str = "seeddesk/gate-runner-servers.json";
pub const REPOSITORIES_FILE: &str = ".config/seeddesk/app-repositories.json";
pub const CLONES_DIRECTORY: &str = ".local/share/seeddesk/app-repositories";
/// What marks an app directory of a clone.
pub const APP_MANIFEST: &str = "seeddesk-app.toml";

/// Whether the owner's list exists: the check is on unless it is absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ListState {
    /// No list: the check is off.
    Absent,
    Read,
    /// The list exists but cannot be read: the check fails.
    Unusable,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Repository {
    pub name: String,
    pub url: Option<String>,
    pub apps: Vec<String>,
}

/// One Gate Runner Server and what SSH resolves its alias to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Server {
    pub alias: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Facts {
    pub schema: u32,
    /// Whether the owner's list exists (`list` in the check).
    pub list: ListState,
    /// Where the owner's list is, for the check's advice and problems.
    pub list_path: Option<String>,
    pub account: Option<String>,
    pub home: Option<String>,
    pub host: Option<String>,
    pub emails: Vec<String>,
    pub repositories: Vec<Repository>,
    pub servers: Vec<Server>,
    pub hand_list: Option<Value>,
    pub problems: Vec<String>,
}

/// Where the facts are read from: the person's account, home and
/// configuration directory, and the programs that answer for SSH and Git.
pub struct Sources<'a> {
    pub account: Option<String>,
    /// The account's home as the system records it: the derived term.
    pub account_home: Option<String>,
    /// Where the configuration is read: the process's own `$HOME`.
    pub home: PathBuf,
    pub config: PathBuf,
    pub host: Option<String>,
    pub run: &'a dyn Fn(&str, &[&str]) -> io::Result<Output>,
}

pub fn run_program(program: &str, arguments: &[&str]) -> io::Result<Output> {
    Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configuration {
    pub home: PathBuf,
    /// `$XDG_CONFIG_HOME`, by default `$HOME/.config`.
    pub config: PathBuf,
}

impl Configuration {
    /// This process's own home and configuration directory. `None` without
    /// an absolute home.
    pub fn of_this_user() -> Option<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())?;
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|config| config.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        Some(Self { home, config })
    }
}

impl Sources<'static> {
    /// This process's own account, home and configuration directory, as the
    /// person who runs the Mutator. `None` without an absolute home.
    pub fn of_this_user() -> Option<Self> {
        Configuration::of_this_user().map(|configuration| Self::of_this_user_in(&configuration))
    }

    pub fn of_this_user_in(configuration: &Configuration) -> Self {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let (account, account_home) = match seeddesk_core::authentication::identity::by_uid(uid) {
            Ok(account) => (Some(account.user), account.home.to_str().map(str::to_owned)),
            Err(_) => (None, None),
        };
        #[allow(clippy::disallowed_methods)]
        // host-open: procfs, where no sandbox and no tested code can put a pipe or a link
        let host = fs::read_to_string("/proc/sys/kernel/hostname")
            .ok()
            .map(|host| host.trim().to_owned())
            .filter(|host| !host.is_empty());
        Self {
            account,
            account_home,
            home: configuration.home.clone(),
            config: configuration.config.clone(),
            host,
            run: &run_program,
        }
    }
}

/// A configuration file's JSON value, `None` when it does not exist; a file
/// that cannot be used adds a problem.
fn read_json(path: &Path, what: &str, problems: &mut Vec<String>) -> Option<Value> {
    let mut data = Vec::new();
    #[allow(clippy::disallowed_methods)]
    // host-open: the person's configuration below HOME, which no sandbox can write
    match fs::File::open(path) {
        Ok(file) => {
            if let Err(error) = file.take(MAX_BYTES + 1).read_to_end(&mut data) {
                problems.push(format!(
                    "{what} ({}) cannot be read: {error}",
                    path.display()
                ));
                return None;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            problems.push(format!(
                "{what} ({}) cannot be read: {error}",
                path.display()
            ));
            return None;
        }
    }
    if data.len() as u64 > MAX_BYTES {
        problems.push(format!(
            "{what} ({}) is larger than {MAX_BYTES} bytes",
            path.display()
        ));
        return None;
    }
    match serde_json::from_slice(&data) {
        Ok(value) => Some(value),
        Err(error) => {
            problems.push(format!("{what} ({}) is no JSON: {error}", path.display()));
            None
        }
    }
}

fn text(output: &[u8]) -> String {
    String::from_utf8_lossy(output)
        .trim()
        .chars()
        .take(300)
        .collect()
}

/// What `ssh -G` resolves `alias` to. It reads the SSH configuration and
/// connects nowhere.
fn resolved(sources: &Sources<'_>, alias: &str, problems: &mut Vec<String>) -> Server {
    let mut server = Server {
        alias: alias.to_owned(),
        ..Server::default()
    };
    match (sources.run)("ssh", &["-G", "--", alias]) {
        Ok(output) if output.status.success() => {
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                match line.split_once(' ') {
                    Some(("hostname", value)) if !value.trim().is_empty() => {
                        server.host_name = Some(value.trim().to_owned());
                    }
                    Some(("user", value)) if !value.trim().is_empty() => {
                        server.user = Some(value.trim().to_owned());
                    }
                    _ => {}
                }
            }
        }
        Ok(output) => problems.push(format!(
            "ssh -G {alias} failed, so the server's host name is unknown: {}",
            text(&output.stderr)
        )),
        Err(error) => problems.push(format!(
            "ssh -G {alias} did not answer, so the server's host name is unknown: {error}"
        )),
    }
    server
}

/// The app directories of a clone: those holding an app manifest, by name.
fn apps(clone: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(clone) else {
        return Vec::new();
    };
    let mut apps: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join(APP_MANIFEST).is_file())
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .collect();
    apps.sort();
    apps
}

fn read_list(config: &Path, problems: &mut Vec<String>) -> (ListState, Option<Value>) {
    let path = config.join(LIST_FILE);
    let before = problems.len();
    let hand_list = read_json(&path, "the owner's list", problems);
    if problems.len() > before {
        (ListState::Unusable, None)
    } else if hand_list.is_some() {
        // A list holding JSON `null` is read as `Value::Null`, which the
        // check refuses as no list of the schema.
        (ListState::Read, hand_list)
    } else {
        (ListState::Absent, None)
    }
}

/// Read every fact from `sources`; without the owner's list, nothing else.
pub fn gather(sources: &Sources<'_>) -> Facts {
    let mut problems = Vec::new();
    let (list, hand_list) = read_list(&sources.config, &mut problems);
    let list_path = sources.config.join(LIST_FILE).to_str().map(str::to_owned);
    if list == ListState::Absent {
        return Facts {
            schema: SCHEMA,
            list,
            list_path,
            account: None,
            home: None,
            host: None,
            emails: Vec::new(),
            repositories: Vec::new(),
            servers: Vec::new(),
            hand_list: None,
            problems,
        };
    }
    let emails = match (sources.run)("git", &["config", "--global", "--get-all", "user.email"]) {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
        // Git answers 1 when no address is set.
        Ok(output) if output.status.code() == Some(1) => Vec::new(),
        Ok(output) => {
            problems.push(format!(
                "git config --global user.email failed: {}",
                text(&output.stderr)
            ));
            Vec::new()
        }
        Err(error) => {
            problems.push(format!(
                "git config --global user.email did not answer: {error}"
            ));
            Vec::new()
        }
    };
    let mut repositories = Vec::new();
    if let Some(listed) = read_json(
        &sources.home.join(REPOSITORIES_FILE),
        "the asset repository list",
        &mut problems,
    ) {
        match listed.get("repositories").and_then(Value::as_array) {
            Some(entries) => {
                for entry in entries {
                    let Some(name) = entry.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    repositories.push(Repository {
                        name: name.to_owned(),
                        url: entry.get("url").and_then(Value::as_str).map(str::to_owned),
                        apps: apps(&sources.home.join(CLONES_DIRECTORY).join(name)),
                    });
                }
            }
            None => {
                problems.push("the asset repository list names no repositories list".to_owned())
            }
        }
    }
    let mut servers = Vec::new();
    if let Some(listed) = read_json(
        &sources.config.join(SERVERS_FILE),
        "the Gate Runner Server list",
        &mut problems,
    ) {
        for entry in listed
            .get("servers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(alias) = entry
                .get("alias")
                .and_then(Value::as_str)
                .filter(|alias| !alias.is_empty())
            {
                servers.push(resolved(sources, alias, &mut problems));
            }
        }
    }
    Facts {
        schema: SCHEMA,
        list,
        list_path,
        account: sources.account.clone(),
        home: sources.account_home.clone(),
        host: sources.host.clone(),
        emails,
        repositories,
        servers,
        hand_list,
        problems,
    }
}

pub fn write(directory: &Path, facts: &Facts) -> Result<PathBuf> {
    fs::create_dir_all(directory).with_context(|| format!("create {}", directory.display()))?;
    let file = directory.join(FILE);
    let mut bytes = serde_json::to_vec_pretty(facts).context("encode the private-term facts")?;
    bytes.push(b'\n');
    seeddesk_atomic_file::write(&file, &bytes)
        .with_context(|| format!("write {}", file.display()))?;
    Ok(file)
}

#[cfg(test)]
mod tests;

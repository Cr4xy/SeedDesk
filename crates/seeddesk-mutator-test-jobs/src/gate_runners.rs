//! SDScheduler owns all SSH connections; the window edits
//! $XDG_CONFIG_HOME/seeddesk/gate-runner-servers.json (must match loadServersConfigFile in
//! sdscheduler/src/config.cpp) and queries live state over its socket.
//! All readers here perform blocking I/O and must run on a background or filesystem worker thread,
//! never the window thread.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    publish_lock_context, CrossProcessLockPurpose, HeldFlock, LockMode, LockProvenance,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Must match sdscheduler/src/config.cpp.
pub const SCHEMA: u64 = 1;
/// The most a record may hold (`MAX_RECORD_BYTES`); a larger one is
/// unavailable rather than read.
pub const MAX_RECORD_BYTES: u64 = 256 * 1024;
pub const MAX_SERVERS: usize = 32;
/// The longest SSH host alias the scheduler accepts (`validServerAlias` in
/// `sdscheduler/src/config.cpp`).
pub const MAX_ALIAS_BYTES: usize = 255;
pub const MIN_CPU_TARGET_PERCENT: u8 =
    seeddesk_workflow::gate_slots::MIN_TEST_WORKER_CPU_TARGET_PERCENT;
pub const DEFAULT_CPU_TARGET_PERCENT: u8 = 100;
pub const CPU_TARGET_STEP_PERCENT: u8 = 5;
pub const LOCAL_VENUE: &str = "local";
/// How long the window waits for `SDScheduler`'s answer, which it gives from
/// memory: anything slower is a scheduler in trouble.
pub const SERVICE_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locations {
    pub list: PathBuf,
    pub socket: PathBuf,
}

impl Locations {
    /// Where the server list and `SDScheduler` socket live for this user,
    /// beside the repository's `shared_state_directory`. `None` without a home
    /// to resolve `$XDG_CONFIG_HOME` in.
    pub fn of_this_user(shared_state_directory: &Path) -> Option<Self> {
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from);
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".config")))?;
        Some(Self {
            list: config.join("seeddesk/gate-runner-servers.json"),
            socket: seeddesk_workflow::sdscheduler_ipc::repo_socket_path(shared_state_directory),
        })
    }
}

/// Must match SDScheduler's canonicalAsciiJson (Python json.dumps with ensure_ascii=True).
pub fn digest(value: &str) -> String {
    let mut canonical = String::with_capacity(value.len() + 2);
    canonical.push('"');
    for character in value.chars() {
        match character {
            '"' => canonical.push_str("\\\""),
            '\\' => canonical.push_str("\\\\"),
            '\n' => canonical.push_str("\\n"),
            '\r' => canonical.push_str("\\r"),
            '\t' => canonical.push_str("\\t"),
            '\u{8}' => canonical.push_str("\\b"),
            '\u{c}' => canonical.push_str("\\f"),
            ' '..='~' => canonical.push(character),
            other => {
                let mut units = [0_u16; 2];
                for unit in other.encode_utf16(&mut units) {
                    canonical.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    canonical.push('"');
    seeddesk_core::digest::hex(Sha256::digest(canonical.as_bytes()))
}

pub fn venue(alias: &str) -> String {
    format!("server:{}", digest(alias))
}

/// Must match validServerAlias in sdscheduler/src/config.cpp: 1..=MAX_ALIAS_BYTES, ASCII alnum
/// start, ASCII alnum/_.@- body, never "local", and no "..".
pub fn valid_alias(alias: &str) -> bool {
    let bytes = alias.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_ALIAS_BYTES
        && alias != LOCAL_VENUE
        && !alias.contains("..")
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.@-".contains(byte))
}

pub fn valid_cpu_target(percent: u8) -> bool {
    (MIN_CPU_TARGET_PERCENT..=100).contains(&percent)
}

/// One server of the list: its SSH host alias and working directory, which
/// name it, and the person's choices for it. Fields a newer Mutator added are
/// kept as they were when this one rewrites the list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListedServer {
    pub alias: String,
    #[serde(default)]
    pub directory: Option<String>,
    /// Whether it takes new jobs. A server written before Settings could
    /// turn one off does.
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default = "default_cpu_target")]
    pub cpu_target_percent: u8,
    #[serde(flatten)]
    pub unknown: serde_json::Map<String, serde_json::Value>,
}

const fn enabled_by_default() -> bool {
    true
}

const fn default_cpu_target() -> u8 {
    DEFAULT_CPU_TARGET_PERCENT
}

impl ListedServer {
    pub fn new(alias: &str) -> Self {
        Self {
            alias: alias.to_owned(),
            directory: None,
            enabled: true,
            cpu_target_percent: DEFAULT_CPU_TARGET_PERCENT,
            unknown: serde_json::Map::new(),
        }
    }

    pub fn venue(&self) -> String {
        venue(&self.alias)
    }
}

#[derive(Serialize, Deserialize)]
struct ListFile {
    schema: u64,
    servers: Vec<ListedServer>,
    #[serde(flatten)]
    unknown: serde_json::Map<String, serde_json::Value>,
}

impl ListFile {
    fn listed(self) -> ServerList {
        ServerList {
            servers: self.servers,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerList {
    pub servers: Vec<ListedServer>,
}

/// The list as it stands; an empty one where nobody wrote it yet. A list this
/// window cannot read is an error, never an empty list, so nothing writes over
/// it.
pub fn read_list(locations: &Locations) -> Result<ServerList> {
    Ok(read_list_file(&locations.list)?.map_or_else(
        || ServerList {
            servers: Vec::new(),
        },
        ListFile::listed,
    ))
}

/// The list as this window reads it, through a link as well: a list kept
/// elsewhere and linked here is the person's choice. `SDScheduler` refuses a
/// linked list (`readOwnedRegularFile` in `sdscheduler/src/config.cpp`).
fn read_list_file(path: &Path) -> Result<Option<ListFile>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("open the server list {}", path.display()))
        }
    };
    let raw = bounded(file, MAX_RECORD_BYTES)
        .with_context(|| format!("read the server list {}", path.display()))?;
    let document: serde_json::Value = serde_json::from_slice(&raw)
        .with_context(|| format!("The server list {} is not valid JSON", path.display()))?;
    ensure!(
        document.get("schema").and_then(serde_json::Value::as_u64) == Some(SCHEMA),
        "The server list {} was written by another version of SeedDesk, so this window leaves it alone",
        path.display()
    );
    let file: ListFile = serde_json::from_value(document)
        .with_context(|| format!("The server list {} cannot be read", path.display()))?;
    validate(&file.servers)
        .with_context(|| format!("The server list {} cannot be used", path.display()))?;
    Ok(Some(file))
}

fn validate(servers: &[ListedServer]) -> Result<()> {
    ensure!(
        servers.len() <= MAX_SERVERS,
        "it names more than {MAX_SERVERS} servers"
    );
    for (index, server) in servers.iter().enumerate() {
        ensure!(
            valid_alias(&server.alias),
            "{:?} is not one SSH host alias",
            server.alias
        );
        ensure!(
            server
                .directory
                .as_deref()
                .is_none_or(|directory| directory.starts_with('/')),
            "the working directory of {} is not absolute",
            server.alias
        );
        ensure!(
            valid_cpu_target(server.cpu_target_percent),
            "the CPU target of {} is outside {MIN_CPU_TARGET_PERCENT} to 100 percent",
            server.alias
        );
        ensure!(
            !servers[..index]
                .iter()
                .any(|earlier| earlier.alias == server.alias),
            "it names {} twice",
            server.alias
        );
    }
    Ok(())
}

/// Change the list's servers under its lock and publish the result whole:
/// read, change and write are one act, so two windows editing at once both
/// keep their change. A list this window cannot read is never written over.
pub fn edit_list(
    locations: &Locations,
    change: impl FnOnce(&mut Vec<ListedServer>) -> Result<()>,
) -> Result<ServerList> {
    edit_list_file(locations, |file| change(&mut file.servers))
}

fn edit_list_file(
    locations: &Locations,
    change: impl FnOnce(&mut ListFile) -> Result<()>,
) -> Result<ServerList> {
    let _lock = lock_list(&locations.list)?;
    // Publishing the list whole replaces whatever stands at its name, which
    // for a link is the link itself and not the file it names.
    if std::fs::symlink_metadata(&locations.list).is_ok_and(|metadata| metadata.is_symlink()) {
        bail!(
            "The server list {} is a link to another file, and SeedDesk only edits a list it can \
             replace whole. Edit the file the link names, or put the list itself in its place.",
            locations.list.display()
        );
    }
    let mut file = read_list_file(&locations.list)?.unwrap_or(ListFile {
        schema: SCHEMA,
        servers: Vec::new(),
        unknown: serde_json::Map::new(),
    });
    change(&mut file)?;
    validate(&file.servers)?;
    let mut contents = serde_json::to_vec_pretty(&file).context("encode the server list")?;
    contents.push(b'\n');
    let mut replacing = seeddesk_atomic_file::Replacing::create_with_parent_directories(
        &locations.list,
        Some(std::os::unix::fs::PermissionsExt::from_mode(0o700)),
        true,
    )
    .with_context(|| format!("stage the server list {}", locations.list.display()))?;
    replacing
        .write_all(&contents)
        .with_context(|| format!("write the server list {}", locations.list.display()))?;
    replacing
        .commit_synced()
        .with_context(|| format!("save the server list {}", locations.list.display()))?;
    Ok(file.listed())
}

/// The list's own lock, beside it. It serializes this user's Mutator windows
/// as Mutator Settings' own lock serializes a repository's: the list is one
/// of those settings, kept where `SDScheduler` reads it.
pub fn lock_list(list: &Path) -> Result<HeldFlock> {
    let parent = list.parent().context("the server list has a directory")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("create the settings directory {}", parent.display()))?;
    let path = parent.join(".gate-runner-servers.lock");
    let purpose = CrossProcessLockPurpose::MutatorSettingsWrite;
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("open the server list's lock {}", path.display()))?;
    loop {
        match HeldFlock::acquire(file, LockMode::Exclusive, false, purpose)
            .context("lock the server list")?
        {
            Ok(lock) => {
                publish_lock_context(
                    lock.file(),
                    purpose,
                    LockMode::Exclusive,
                    LockProvenance::ExclusiveAcquisition,
                )
                .context("publish the server list's lock acquisition")?;
                return Ok(lock);
            }
            Err((returned, _)) => file = returned,
        }
    }
}

pub fn add_server(locations: &Locations, alias: &str) -> Result<ServerList> {
    let alias = alias.trim();
    if !valid_alias(alias) {
        bail!(
            "Enter one SSH host alias from your SSH configuration: letters, digits and _ . @ -, \
             without spaces, options, .. or the reserved name local."
        );
    }
    edit_list(locations, |servers| {
        ensure!(
            !servers.iter().any(|server| server.alias == alias),
            "{alias} is already listed."
        );
        ensure!(
            servers.len() < MAX_SERVERS,
            "At most {MAX_SERVERS} servers can be listed."
        );
        servers.push(ListedServer::new(alias));
        Ok(())
    })
}

/// Take `alias` off the list. Jobs it is running finish there; it takes no
/// new one.
pub fn remove_server(locations: &Locations, alias: &str) -> Result<ServerList> {
    edit_list(locations, |servers| {
        let before = servers.len();
        servers.retain(|server| server.alias != alias);
        ensure!(servers.len() < before, "{alias} is no longer listed.");
        Ok(())
    })
}

pub fn set_enabled(locations: &Locations, alias: &str, enabled: bool) -> Result<ServerList> {
    edit_list(locations, |servers| {
        listed(servers, alias)?.enabled = enabled;
        Ok(())
    })
}

pub fn set_cpu_target(locations: &Locations, alias: &str, percent: u8) -> Result<ServerList> {
    let percent = percent.clamp(MIN_CPU_TARGET_PERCENT, 100);
    edit_list(locations, |servers| {
        listed(servers, alias)?.cpu_target_percent = percent;
        Ok(())
    })
}

/// The longest working directory the list keeps for one server: the same
/// ceiling Mutator Settings holds every other path to.
pub const MAX_DIRECTORY_BYTES: usize = 4096;

/// Sets the remote working directory (or None for SSH home default); unlike CPU target, changing it
/// triggers re-verification before the server takes jobs.
pub fn set_directory(
    locations: &Locations,
    alias: &str,
    directory: Option<&str>,
) -> Result<ServerList> {
    let directory = directory.map(str::trim).filter(|text| !text.is_empty());
    valid_directory(directory)?;
    edit_list(locations, |servers| {
        listed(servers, alias)?.directory = directory.map(str::to_owned);
        Ok(())
    })
}

pub fn valid_directory(directory: Option<&str>) -> Result<()> {
    if let Some(directory) = directory {
        ensure!(
            directory.starts_with('/')
                && directory.len() <= MAX_DIRECTORY_BYTES
                && !directory.chars().any(char::is_control),
            "Enter the folder on the server as a full path starting with /, or leave the field \
             empty to use the default folder."
        );
    }
    Ok(())
}

fn listed<'a>(servers: &'a mut [ListedServer], alias: &str) -> Result<&'a mut ListedServer> {
    servers
        .iter_mut()
        .find(|server| server.alias == alias)
        .with_context(|| format!("{alias} is no longer listed."))
}

pub fn stepped_cpu_target(percent: u8, steps: i32) -> u8 {
    let step = i32::from(CPU_TARGET_STEP_PERCENT);
    let current = i32::from(percent);
    let aligned = if steps > 0 {
        current - current % step + steps * step
    } else {
        current - (current - 1).rem_euclid(step) - 1 + (steps + 1) * step
    };
    u8::try_from(aligned.clamp(i32::from(MIN_CPU_TARGET_PERCENT), 100)).unwrap_or(100)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerState {
    Ready,
    /// Tailscale SSH requires interactive browser login before non-interactive SSH works.
    NeedsSshLogin,
    Unreachable,
}

impl ServerState {
    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [Self; 3] = [Self::Ready, Self::NeedsSshLogin, Self::Unreachable];

    pub fn words(self) -> &'static str {
        match self {
            Self::Ready => "Ready to run Test Jobs",
            Self::NeedsSshLogin => "Needs SSH login",
            Self::Unreachable => "Cannot be reached over SSH",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Readiness {
    pub state: ServerState,
    pub checked_unix: i64,
    /// Only while ready, and only where KVM works there.
    pub vm_jobs: bool,
    pub cpus: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub free_disk_bytes: Option<u64>,
}

fn bounded(file: File, limit: u64) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    file.take(limit + 1).read_to_end(&mut raw)?;
    ensure!(
        raw.len() as u64 <= limit,
        "it holds more than {limit} bytes"
    );
    Ok(raw)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Details {
    pub root_command: String,
    pub problems: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DetailsAnswer {
    Known(Details),
    NotYet,
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerRow {
    pub listed: ListedServer,
    pub readiness: Option<Readiness>,
    pub details: DetailsAnswer,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServersReading {
    pub rows: Vec<ServerRow>,
    /// Why the list could not be read; the page then changes nothing.
    pub list_error: Option<String>,
}

pub fn read_servers(locations: &Locations) -> ServersReading {
    let ServerList { servers: listed } = match read_list(locations) {
        Ok(listed) => listed,
        Err(error) => {
            return ServersReading {
                rows: Vec::new(),
                list_error: Some(format!("{error:#}")),
            };
        }
    };
    let (sds_machines, sds_error): (
        std::collections::HashMap<String, seeddesk_workflow::sdscheduler_ipc::MachineStatus>,
        Option<String>,
    ) = match seeddesk_workflow::sdscheduler_ipc::status(&locations.socket, SERVICE_WAIT) {
        Ok(status) => (
            status
                .machines
                .into_iter()
                .map(|machine| (machine.runner.clone(), machine))
                .collect(),
            None,
        ),
        Err(error) => {
            let message = if seeddesk_workflow::sdscheduler_ipc::is_connection_absent(&error) {
                "the scheduler service is not running".to_owned()
            } else {
                format!("{error:#}")
            };
            (std::collections::HashMap::new(), Some(message))
        }
    };
    let now_unix = seeddesk_core::clock::wall_since_epoch().as_secs() as i64;
    let rows = listed
        .into_iter()
        .map(|listed| {
            let (readiness, details) = match sds_machines.get(&listed.alias) {
                Some(machine) => {
                    let mut problems = Vec::new();
                    let mut notes = Vec::new();
                    let mut root_command = String::new();
                    let state = match machine.state.as_str() {
                        "online" => ServerState::Ready,
                        "draining" => {
                            notes.push("Draining running jobs; no new jobs will start.".to_owned());
                            ServerState::Ready
                        }
                        "disabled" => {
                            notes.push(
                                "Disabled in Mutator Settings; no new jobs will start.".to_owned(),
                            );
                            ServerState::Ready
                        }
                        _ => {
                            if let Some(url) = &machine.login_url {
                                root_command = format!("ssh {} true", listed.alias);
                                problems.push(format!("SSH login required: {url}"));
                                ServerState::NeedsSshLogin
                            } else {
                                if let Some(reason) = &machine.reason {
                                    problems.push(reason.clone());
                                }
                                ServerState::Unreachable
                            }
                        }
                    };
                    let readiness = Readiness {
                        state,
                        checked_unix: now_unix,
                        vm_jobs: machine.vm_jobs.unwrap_or(false),
                        cpus: machine.free.as_ref().map(|f| f.cpu_count),
                        memory_bytes: machine.free.as_ref().map(|f| f.ram_total.unwrap_or(f.ram)),
                        free_disk_bytes: machine
                            .free
                            .as_ref()
                            .and_then(|f| f.disks.values().copied().max()),
                    };
                    let details = DetailsAnswer::Known(Details {
                        root_command,
                        problems,
                        notes,
                    });
                    (Some(readiness), details)
                }
                None => {
                    let details = match &sds_error {
                        Some(error) => DetailsAnswer::Unavailable(error.clone()),
                        None => DetailsAnswer::NotYet,
                    };
                    (None, details)
                }
            };
            ServerRow {
                readiness,
                details,
                listed,
            }
        })
        .collect();
    ServersReading {
        rows,
        list_error: None,
    }
}

#[cfg(test)]
mod tests;

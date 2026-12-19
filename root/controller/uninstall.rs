// Plan and confirm host removal without taking the person's desktop down.
use crate::footprint::{self, Kind, Origin, WriteState, FOOTPRINT, RECORD_PATH};
use crate::locations::MAINTENANCE_CONTROLLER_PATH as TRUSTED_CONTROLLER_PATH;
use crate::lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode};
use anyhow::{anyhow, ensure, Context, Result};
use clap::Args;
use packages::ClaimRemoval;
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "uninstall/dependencies.rs"]
mod dependencies;
#[path = "uninstall/dependents.rs"]
mod dependents;
#[path = "uninstall/packages.rs"]
mod packages;
#[path = "uninstall/providers.rs"]
mod providers;

const PRIVATE: &str = crate::locations::PRIVATE_ROOT;
const LOCK: &str = crate::locations::LAUNCH_OPERATION_LOCK_PATH;
const CLAIMS: &[&str] = &["seeddesk-host-development", "seeddesk-host-install"];
const CONFIG_LIMIT: u64 = 1024 * 1024;
const STOP_FIRST: &str = "SeedDesk or one of its logins is still running. Stop it first from another desktop or text console with sudo /var/lib/seeddesk/maintenance/seeddeskctl stop. Uninstall never stops your desktop for you.";

#[derive(Args, Clone, Debug, Default)]
pub(crate) struct Options {
    /// Print the complete plan without changing anything.
    #[arg(long)]
    dry_run: bool,
    /// Only remove SeedDesk from the login screen and turn off its launcher.
    #[arg(long, conflicts_with = "purge")]
    disable: bool,
    /// Also remove the person's desktop state under /var/lib/seeddesk.
    #[arg(long, conflicts_with = "disable")]
    purge: bool,
    /// Retain the host dependency claim packages.
    #[arg(long)]
    keep_packages: bool,
    /// Confirm the printed plan without a terminal prompt.
    #[arg(long)]
    yes: bool,
}

impl Options {
    pub(crate) fn account_arguments(&self, dry_run: bool) -> Vec<&'static str> {
        let mut arguments = vec!["--yes"];
        if dry_run {
            arguments.push("--dry-run");
        }
        if self.disable {
            arguments.push("--disable");
        }
        if self.purge {
            arguments.push("--purge");
        }
        arguments
    }
}

/// Both observations and changes use the same command model in scratch tests.
trait Host {
    fn command(&mut self, program: &str, arguments: &[&str], changes: bool) -> Result<String>;
    fn controller(&self) -> Result<&'static str> {
        Ok(TRUSTED_CONTROLLER_PATH)
    }
}
struct SystemHost;
impl Host for SystemHost {
    fn controller(&self) -> Result<&'static str> {
        crate::trust::running_root_controller()
    }
    fn command(&mut self, program: &str, arguments: &[&str], _changes: bool) -> Result<String> {
        let mut command = if let Some(command) = packages::native_command(program, arguments)? {
            command
        } else {
            let executable = if program == crate::system_executables::APPARMOR_PARSER_PATH {
                crate::system_executables::resolved_system_executable(program, "AppArmor parser")?
            } else {
                PathBuf::from(program)
            };
            let mut command = Command::new(executable);
            command
                .args(arguments)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("LC_ALL", "C")
                .env("DEBIAN_FRONTEND", "noninteractive")
                .current_dir("/")
                .stdin(Stdio::null());
            command
        };
        // Retain Rust's exec-error pipe until exec, then leave only stdio.
        // The root operation lock and any caller-supplied descriptors stay here.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                if libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let output = command
            .output()
            .with_context(|| format!("run {program} {}", arguments.join(" ")))?;
        ensure!(
            output.status.success(),
            "{program} {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        String::from_utf8(output.stdout).context("a host command returned unreadable text")
    }
}

/// Open one leaf of a pinned directory; the caller's flags refuse links.
fn open_at(parent: &File, name: &std::ffi::CStr, flags: OFlags) -> io::Result<File> {
    Ok(rustix::fs::openat(parent, name, flags, Mode::empty())?.into())
}

struct Root<'a> {
    path: &'a Path,
    owner: fn(u32) -> bool,
}
impl Root<'_> {
    // Pin every parent without following links, including untrusted home
    // directories. NONBLOCK prevents a substituted FIFO from blocking open.
    fn directory(&self, absolute: &str) -> Result<Option<File>> {
        self.at(absolute)?;
        let mut directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.path)?;
        for part in Path::new(absolute).strip_prefix("/")?.components() {
            let name = std::ffi::CString::new(part.as_os_str().as_bytes())?;
            directory = match open_at(
                &directory,
                &name,
                OFlags::RDONLY
                    | OFlags::DIRECTORY
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CLOEXEC,
            ) {
                Ok(directory) => directory,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("open directory {absolute} without following links")
                    })
                }
            };
        }
        Ok(Some(directory))
    }
    fn regular(&self, absolute: &str, limit: u64) -> Result<Option<Vec<u8>>> {
        self.read_regular(absolute, limit, false)
    }
    fn read_regular(&self, absolute: &str, limit: u64, protected: bool) -> Result<Option<Vec<u8>>> {
        if protected && !self.fence(absolute)? {
            return Ok(None);
        }
        let path = Path::new(absolute);
        self.at(absolute)?;
        let Some(parent) = self.directory(
            path.parent()
                .context("file has no parent")?
                .to_str()
                .context("invalid parent")?,
        )?
        else {
            return Ok(None);
        };
        let name =
            std::ffi::CString::new(path.file_name().context("file has no name")?.as_bytes())?;
        let file = match open_at(
            &parent,
            &name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        ) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("read {absolute} without following links"))
            }
        };
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "{absolute} is not a regular file");
        if protected {
            ensure!(
                (self.owner)(metadata.uid()) && metadata.mode() & 0o022 == 0,
                "{absolute} is not a protected root-owned unit file"
            );
        }
        ensure!(
            metadata.len() <= limit,
            "{absolute} exceeds the inspection size limit"
        );
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= limit,
            "{absolute} exceeds the inspection size limit"
        );
        Ok(Some(bytes))
    }
    fn at(&self, absolute: &str) -> Result<PathBuf> {
        let path = Path::new(absolute);
        ensure!(
            path.is_absolute()
                && path
                    .components()
                    .all(|part| matches!(part, Component::RootDir | Component::Normal(_))),
            "cannot inspect an invalid absolute path: {absolute}"
        );
        Ok(self.path.join(path.strip_prefix("/")?))
    }
    fn fence(&self, absolute: &str) -> Result<bool> {
        footprint::check_directory(
            self.path,
            Path::new(absolute)
                .parent()
                .context("path has no parent")?
                .to_str()
                .context("path is not readable")?,
            self.owner,
            false,
        )
    }
    fn object(&self, absolute: &str) -> Result<Option<Object>> {
        if !self.fence(absolute)? {
            return Ok(None);
        }
        let path = self.at(absolute)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(value) => value,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("inspect {absolute}")),
        };
        let contents = if metadata.file_type().is_symlink() {
            Contents::Link(fs::read_link(&path)?.as_os_str().as_bytes().to_vec())
        } else if metadata.is_file() {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(&path)?;
            let pinned = file.metadata()?;
            ensure!(
                pinned.is_file()
                    && pinned.dev() == metadata.dev()
                    && pinned.ino() == metadata.ino(),
                "{absolute} changed while being inspected; retry uninstall"
            );
            ensure!(
                pinned.len() <= CONFIG_LIMIT,
                "{absolute} exceeds the inspection size limit"
            );
            let mut bytes = Vec::new();
            file.take(CONFIG_LIMIT + 1)
                .read_to_end(&mut bytes)
                .with_context(|| format!("read {absolute}"))?;
            ensure!(
                bytes.len() as u64 <= CONFIG_LIMIT,
                "{absolute} exceeds the inspection size limit"
            );
            Contents::File(bytes)
        } else if metadata.is_dir() {
            Contents::Directory
        } else {
            Contents::Other
        };
        Ok(Some(Object {
            contents,
            device: metadata.dev(),
            inode: metadata.ino(),
        }))
    }
    fn children(&self, absolute: &str) -> Result<Vec<String>> {
        let mut result = fs::read_dir(self.at(absolute)?)?
            .map(|entry| {
                Ok(format!(
                    "{absolute}/{}",
                    entry?
                        .file_name()
                        .to_str()
                        .context("a SeedDesk path cannot be printed")?
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        result.sort();
        Ok(result)
    }
    fn exists(&self, absolute: &str) -> Result<bool> {
        // Unknown record paths are never followed or removed. Existence is
        // needed only to decide whether their provenance can be discarded.
        if absolute != LOCK && !self.fence(absolute)? {
            return Ok(false);
        }
        match fs::symlink_metadata(self.at(absolute)?) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| format!("inspect {absolute}")),
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
enum Contents {
    File(Vec<u8>),
    Link(Vec<u8>),
    Directory,
    Other,
}
#[derive(Debug, PartialEq, Eq)]
struct Object {
    contents: Contents,
    device: u64,
    inode: u64,
}
impl Object {
    fn bytes(&self) -> Option<&[u8]> {
        match &self.contents {
            Contents::File(bytes) | Contents::Link(bytes) => Some(bytes),
            _ => None,
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
struct Row {
    path: String,
    remove: bool,
    reason: String,
    // Keep the exact observed object for a second read after confirmation.
    observed: Option<Object>,
}
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    rows: Vec<Row>,
    references: Vec<dependents::Reference>,
    claims: Vec<String>,
    packages: Option<packages::Inventory>,
    dependencies: dependencies::Plan,
    group_removals: Vec<crate::device_groups::Entry>,
    keep_group_record: bool,
    keep_fix_record: bool,
    restore_provider: Option<providers::Replacement>,
    record_can_go: bool,
    refusals: Vec<String>,
    notes: Vec<String>,
}
impl Plan {
    fn empty(options: &Options) -> Self {
        Self {
            rows: Vec::new(),
            references: Vec::new(),
            claims: Vec::new(),
            packages: None,
            dependencies: dependencies::Plan::default(),
            group_removals: Vec::new(),
            keep_group_record: false,
            keep_fix_record: false,
            restore_provider: None,
            record_can_go: !options.disable,
            refusals: Vec::new(),
            notes: Vec::new(),
        }
    }
    fn print(&self, output: &mut impl Write) -> Result<()> {
        writeln!(output, "SeedDesk uninstall plan:")?;
        for row in &self.rows {
            let action = if row.path == PRIVATE && row.reason.starts_with("remove its contents") {
                "Remove selected contents of"
            } else if row.remove {
                "Remove"
            } else {
                "Keep / leave alone"
            };
            writeln!(output, "  {action} {}: {}", row.path, row.reason)?;
        }
        for reference in &self.references {
            writeln!(output, "  Reference: {}", reference.description)?;
        }
        for note in &self.notes {
            writeln!(output, "  {note}")?;
        }
        for refusal in &self.refusals {
            writeln!(output, "  Cannot proceed: {refusal}")?;
        }
        Ok(())
    }
    fn ready(&self) -> Result<()> {
        ensure!(self.refusals.is_empty(), "{}", self.refusals.join("\n"));
        Ok(())
    }
}

fn running(root: &Root<'_>, host: &mut impl Host) -> Result<bool> {
    let recorded_scope = root
        .object(crate::locations::LOGIN_SESSION_PATH)?
        .and_then(|object| {
            object
                .bytes()
                .map(|bytes| String::from_utf8_lossy(bytes).trim().to_owned())
        });
    let recorded_id = recorded_scope
        .as_deref()
        .and_then(crate::session::recorded_login_session_scope)
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
    running_logins(host, recorded_id.as_deref())
}

// The unprivileged account phase must not try to read the root-private legacy
// login record. Systemd and logind still prove that no SeedDesk login is open.
fn running_logins(host: &mut impl Host, recorded_id: Option<&str>) -> Result<bool> {
    let state = host.command(
        crate::SYSTEMCTL_PATH,
        &[
            "show",
            "--property=ActiveState",
            "--value",
            "--",
            "seeddesk-background-work.service",
        ],
        false,
    )?;
    if !matches!(state.trim(), "inactive" | "failed") {
        return Ok(true);
    }
    let logins = host.command(
        crate::SYSTEMCTL_PATH,
        &[
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
            "seeddesk-login@*.service",
        ],
        false,
    )?;
    for line in logins.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(
            fields.len() >= 4
                && fields[0].starts_with("seeddesk-login@")
                && fields[0].ends_with(".service"),
            "systemd could not describe a SeedDesk login"
        );
        if !matches!(fields[2], "inactive" | "failed") {
            return Ok(true);
        }
    }
    let sessions = host.command(
        crate::LOGINCTL_PATH,
        &["list-sessions", "--no-legend", "--no-pager"],
        false,
    )?;
    for line in sessions.lines() {
        let id = line
            .split_whitespace()
            .next()
            .context("logind could not describe a login")?;
        ensure!(
            crate::session::valid_session_id(id),
            "logind returned an invalid login name"
        );
        if recorded_id == Some(format!("session-{id}.scope").as_str()) {
            return Ok(true);
        }
        let detail = host.command(
            crate::LOGINCTL_PATH,
            &[
                "show-session",
                id,
                "--property=Desktop",
                "--property=Service",
                "--no-pager",
            ],
            false,
        )?;
        if detail.lines().any(|line| {
            line.strip_prefix("Desktop=").is_some_and(|desktop| {
                desktop
                    .split(':')
                    .any(|name| name.eq_ignore_ascii_case("seeddesk"))
            }) || line == "Service=seeddesk-login"
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn shell_path(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

fn retained_private(path: &str) -> bool {
    [
        "state",
        "reports",
        "crash-reports",
        "performance",
        "session-provenance",
        "application-crashes",
        "legacy-copy-snapshots-v1",
    ]
    .iter()
    .any(|name| Path::new(path).starts_with(format!("{PRIVATE}/{name}")))
        || Path::new(path)
            .strip_prefix(PRIVATE)
            .ok()
            .and_then(|relative| relative.components().next())
            .is_some_and(|part| {
                part.as_os_str().to_str().is_some_and(|name| {
                    name.starts_with(crate::locations::LEGACY_DATA_SNAPSHOT_PREFIX)
                })
            })
}

/// Launch deliberately tolerates future fields. Removal needs the exact v1
/// schema, without changing the frozen shared structs used by launch/rollback.
fn strict_record(root: &Root<'_>) -> Result<footprint::InstallRecord> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Record {
        version: u32,
        entries: std::collections::BTreeMap<String, Entry>,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        origin: Origin,
        state: WriteState,
        sha256: Option<String>,
        build: String,
    }
    let tolerant = footprint::read_install_record(root.path, root.owner)?;
    ensure!(tolerant.version == 1, "unsupported install record version");
    let Some(bytes) = root.regular(RECORD_PATH, CONFIG_LIMIT)? else {
        return Ok(tolerant);
    };
    let strict: Record = serde_json::from_slice(&bytes).context("The install record contains damaged or unknown fields; keep it and inspect it before uninstalling")?;
    ensure!(strict.version == 1, "unsupported install record version");
    Ok(footprint::InstallRecord {
        version: strict.version,
        entries: strict
            .entries
            .into_iter()
            .map(|(path, entry)| {
                (
                    path,
                    footprint::RecordedEntry {
                        origin: entry.origin,
                        state: entry.state,
                        sha256: entry.sha256,
                        build: entry.build,
                    },
                )
            })
            .collect(),
    })
}

/// NSS is the source of account/group identity. A missing or reused name does
/// not authorize changing its replacement, even with a completed old record.
fn group_is_still_added(host: &mut impl Host, entry: &crate::device_groups::Entry) -> Result<bool> {
    let uid = entry.uid.to_string();
    let passwd = host.command(crate::device_groups::GETENT, &["passwd", &uid], false)?;
    let fields: Vec<_> = passwd.trim().split(':').collect();
    ensure!(
        fields.len() == 7 && fields[0] == entry.user && fields[2].parse::<u32>()? == entry.uid,
        "the recorded account changed identity"
    );
    let group = host.command(
        crate::device_groups::GETENT,
        &["group", &entry.group],
        false,
    )?;
    let fields: Vec<_> = group.trim().split(':').collect();
    ensure!(
        fields.len() == 4 && fields[0] == entry.group && fields[2].parse::<u32>()? == entry.gid,
        "the recorded group changed identity"
    );
    // Never remove a primary group, even if somebody changed it after setup.
    let passwd_fields: Vec<_> = passwd.trim().split(':').collect();
    ensure!(
        passwd_fields[3].parse::<u32>()? != entry.gid,
        "the recorded supplementary group is now the account's primary group"
    );
    Ok(fields[3].split(',').any(|member| member == entry.user))
}

fn plan_device_groups(
    root: &Root<'_>,
    options: &Options,
    host: &mut impl Host,
    plan: &mut Plan,
) -> Result<()> {
    let Some(record) = crate::device_groups::read_record(root.path, root.owner)? else {
        plan.notes.push("No sound/render membership record: leave all unrecorded or pre-existing memberships unchanged.".to_owned());
        return Ok(());
    };
    for entry in record.entries {
        let reason = if options.disable {
            plan.keep_group_record = true;
            "keep membership with the disabled installation".to_owned()
        } else if entry.state == crate::device_groups::State::Pending {
            plan.keep_group_record = true;
            "keep uncertain membership and its record; an interrupted setup does not prove SeedDesk added it".to_owned()
        } else {
            match group_is_still_added(host, &entry) {
                Ok(true) => {
                    plan.group_removals.push(entry.clone());
                    "remove the supplementary membership SeedDesk added; existing processes retain their groups until they end".to_owned()
                }
                Ok(false) => {
                    "membership is already absent; discard its completed provenance".to_owned()
                }
                Err(error) => {
                    plan.keep_group_record = true;
                    format!("keep membership and provenance because its current identity cannot be established: {error:#}")
                }
            }
        };
        plan.notes.push(format!(
            "Account {} (UID {}) in {} (GID {}): {reason}.",
            entry.user, entry.uid, entry.group, entry.gid
        ));
    }
    Ok(())
}

/// The drop-ins explicit setup published for the account's hardware fixes,
/// from its record: each is removed only while its bytes are the recorded
/// ones, and kept at --disable level with the rest of the installation.
fn plan_hardware_fixes(root: &Root<'_>, options: &Options, plan: &mut Plan) -> Result<()> {
    let Some(bytes) = root.regular(footprint::HARDWARE_FIXES_RECORD, 256 * 1024)? else {
        return Ok(());
    };
    let record: serde_json::Value =
        serde_json::from_slice(&bytes).context("read the hardware-fix record")?;
    let applied = record
        .get("applied")
        .and_then(serde_json::Value::as_object)
        .context("the hardware-fix record lists no applied fixes")?;
    let mut rows = Vec::new();
    let mut keep_fix_record = false;
    for (name, entry) in applied {
        ensure!(
            !name.is_empty()
                && name.len() <= 48
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
            "the hardware-fix record names an invalid fix"
        );
        let allowed = [
            format!("etc/modprobe.d/seeddesk-fix-{name}.conf"),
            format!("etc/udev/rules.d/90-seeddesk-fix-{name}.rules"),
        ];
        let files = entry
            .get("files")
            .and_then(serde_json::Value::as_object)
            .context("the hardware-fix record lists no files")?;
        for (relative, digest) in files {
            ensure!(
                allowed.contains(relative),
                "the hardware-fix record names a file that is not a fix drop-in"
            );
            let path = format!("/{relative}");
            let observed = root.object(&path)?;
            let unchanged = observed.as_ref().is_some_and(|object| {
                matches!(object.contents, Contents::File(_))
                    && object.bytes().is_some_and(|bytes| {
                        digest.as_str() == Some(footprint::sha256(bytes).as_str())
                    })
            });
            let (remove, reason) = match observed {
                None => (false, "already absent"),
                Some(_) if options.disable => {
                    keep_fix_record = true;
                    (false, "keep hardware fix with the disabled installation")
                }
                Some(_) if unchanged => (
                    true,
                    "hardware fix drop-in written by setup; its bytes match the record",
                ),
                Some(_) => {
                    keep_fix_record = true;
                    (
                        false,
                        "its bytes changed since setup wrote it; keep the administrator's changes",
                    )
                }
            };
            rows.push(Row {
                path,
                remove,
                reason: reason.to_owned(),
                observed,
            });
        }
    }
    plan.rows.extend(rows);
    plan.keep_fix_record |= keep_fix_record;
    Ok(())
}

fn plan(root: &Root<'_>, options: &Options, host: &mut impl Host) -> Result<Plan> {
    let mut plan = Plan::empty(options);
    // Preserve and print the evidence collected before a planning error. Each
    // independent check can add its own reason rather than hiding the plan.
    if let Err(error) = plan_into(root, options, host, &mut plan) {
        plan.refusals
            .push(format!("Could not finish checking the plan: {error:#}"));
    }
    Ok(plan)
}

fn plan_into(
    root: &Root<'_>,
    options: &Options,
    host: &mut impl Host,
    plan: &mut Plan,
) -> Result<()> {
    match running(root, host) {
        Ok(true) => plan.refusals.push(STOP_FIRST.to_owned()),
        Ok(false) => {}
        Err(error) => plan
            .refusals
            .push(format!("Could not check whether SeedDesk runs: {error:#}")),
    }
    let record = match strict_record(root) {
        Ok(record) => record,
        Err(error) => {
            plan.refusals.push(format!(
                "The install record cannot authorize removal: {error:#}"
            ));
            plan.record_can_go = false;
            footprint::InstallRecord {
                version: 1,
                entries: Default::default(),
            }
        }
    };
    if let Err(error) = plan_device_groups(root, options, host, plan) {
        plan.keep_group_record = true;
        plan.notes.push(format!(
            "Keep sound/render membership and its damaged record for review: {error:#}. Other uninstall work can continue."
        ));
    }
    if let Err(error) = plan_hardware_fixes(root, options, plan) {
        plan.keep_fix_record = true;
        plan.notes.push(format!(
            "Keep the hardware-fix drop-ins and their record for review: {error:#}. Other uninstall work can continue."
        ));
    }
    for entry in FOOTPRINT {
        match entry.kind {
            Kind::PrivateRoot => {
                let observed = root.object(entry.path)?;
                plan.rows.push(Row { path: entry.path.to_owned(), remove: false, reason: if options.disable { "keep the installed runtime and desktop state" } else { "remove its contents at the selected level, then remove the empty private directory" }.to_owned(), observed });
                if root.exists(PRIVATE)? {
                    ensure!(
                        matches!(
                            root.object(PRIVATE)?.map(|o| o.contents),
                            Some(Contents::Directory)
                        ),
                        "SeedDesk's private root is not a directory"
                    );
                    for path in root.children(PRIVATE)? {
                        if path == RECORD_PATH {
                            continue;
                        }
                        let backup = Path::new(&path).file_name().is_some_and(|name| {
                            name.as_bytes()
                                .starts_with(footprint::CORRUPT_PREFIX.as_bytes())
                        });
                        if backup {
                            plan.refusals.push(format!("Damaged install record backup {path} needs inspection. After inspecting it, remove it with sudo rm -- {} and retry uninstall.", shell_path(&path)));
                        }
                        let is_root_state_record = path == crate::locations::ROOT_STATES_DIRECTORY
                            || path == crate::locations::CURRENT_ROOT_STATE_ID_PATH
                            || path == crate::locations::ROOT_STATE_HEARTBEATS_DIRECTORY;
                        let keep = backup
                            || options.disable
                            || (path == crate::device_groups::RECORD && plan.keep_group_record)
                            || (path == footprint::HARDWARE_FIXES_RECORD && plan.keep_fix_record)
                            || (path == providers::RECORD && options.keep_packages)
                            || (path == dependencies::RECORD && options.keep_packages)
                            || (is_root_state_record && options.keep_packages)
                            || (!options.purge && retained_private(&path));
                        let reason =
                            if path == crate::device_groups::RECORD && plan.keep_group_record {
                                "retain uncertain device-group provenance for review"
                            } else if path == footprint::HARDWARE_FIXES_RECORD
                                && plan.keep_fix_record
                            {
                                "retain hardware-fix provenance for kept drop-ins or review"
                            } else if path == providers::RECORD && options.keep_packages {
                                "retain crash-handler restoration evidence with the kept packages"
                            } else if is_root_state_record && options.keep_packages {
                                "retain saved host root-state archives and state records with the kept packages"
                            } else if keep {
                                "retain desktop state, reports, history, or a disabled installation"
                            } else {
                                "SeedDesk's private contents"
                            };
                        plan.rows.push(Row {
                            observed: root.object(&path)?,
                            path,
                            remove: !keep,
                            reason: reason.to_owned(),
                        });
                    }
                }
            }
            // Record-driven: plan_hardware_fixes expands these placeholder rows.
            Kind::OwnedDropIn => {}
            Kind::PrivateRecord => {} // The private-root walk owns this separate installer record.
            Kind::HostPackage => plan.rows.push(Row {
                path: entry.path.to_owned(), remove: false,
                reason: "Owned by seeddesk-host-install; retain it unless its installed claim is selected for package removal.".to_owned(),
                observed: None,
            }),
            Kind::SharedSettingOnlyRaised => plan.rows.push(Row {
                path: entry.path.to_owned(),
                remove: false,
                reason: "retain the user's brightness choice and systemd-backlight state"
                    .to_owned(),
                observed: None,
            }),
            Kind::VolatileRuntime => {
                if (entry.path == crate::locations::PRIVILEGED_SERVICE_RUNTIME_DIRECTORY || entry.path == crate::locations::NETWORK_SERVICE_RUNTIME_DIRECTORY) && (options.keep_packages || options.disable) {
                    plan.rows.push(Row { path: entry.path.to_owned(), remove: false,
                        reason: "Retain the fixed service socket with its host package at the requested retention level.".to_owned(), observed: None });
                    continue;
                }
                if entry.path
                    == concat!(
                        "/",
                        crate::seeddesk_location!(HOST_DDC_STATE_RELATIVE_DIRECTORY)
                    )
                {
                    plan.rows.push(Row {
                        path: entry.path.to_owned(),
                        remove: false,
                        reason: entry.dependents.to_owned(),
                        observed: None,
                    });
                    continue;
                }
                if entry.path == LOCK {
                    plan.rows.push(Row { path: entry.path.to_owned(), remove: !options.disable, observed: None, reason: if options.disable { "keep the controller operation lock for the retained installation" } else { "remove the leftover controller operation lock at the very end, while holding it against concurrent installation" }.to_owned() });
                    continue;
                }
                let filesystem_path = entry.path.starts_with("/run/") && entry.path != LOCK;
                plan.rows.push(Row { path: entry.path.to_owned(), remove: filesystem_path && !options.disable && root.exists(entry.path)?, reason: if options.disable { "retain runtime records at --disable level" } else if filesystem_path { "remove SeedDesk's leftover runtime object once nothing runs" } else { "kernel/systemd bookkeeping is retired by stopping SeedDesk or by reboot; never recursively delete cgroups or another login" }.to_owned(), observed: if filesystem_path { root.object(entry.path)? } else { None } });
            }
        }
    }
    // Every record row gets its own explanation, including retired/unknown paths.
    for (path, item) in &record.entries {
        let removable = plan.rows.iter().any(|row| row.remove && row.path == *path);
        let gone = !root.exists(path)?;
        let private_removed = (path == PRIVATE || path.starts_with(&format!("{PRIVATE}/")))
            && !options.disable
            && (options.purge || !retained_private(path));
        if !gone && !removable && !private_removed {
            plan.record_can_go = false;
        }
        plan.notes.push(format!(
            "Install record entry {path}: {}; {}.",
            if gone {
                "already absent"
            } else if removable || private_removed {
                "covered by removal"
            } else {
                "kept, so keep its provenance"
            },
            if item.state == WriteState::Pending {
                "interrupted intended write reconciled above; unknown paths are kept"
            } else {
                "completed recorded write"
            }
        ));
    }
    // Exact staging-name families emitted by the two /run record writers.
    // Only protected regular files in those families belong to this inventory.
    if !options.disable && root.exists("/run")? {
        for path in root.children("/run")? {
            let name = Path::new(&path).file_name().unwrap().to_string_lossy();
            let host_temporary = name
                .strip_prefix("seeddesk-host-session.json.")
                .and_then(|name| name.strip_suffix(".tmp"))
                .is_some_and(|id| {
                    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.hyphenated().to_string() == id)
                });
            let retirement_temporary =
                name.strip_prefix(".seeddesk-retirement-")
                    .is_some_and(|suffix| {
                        suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    });
            if host_temporary || retirement_temporary {
                let metadata = fs::symlink_metadata(root.at(&path)?)?;
                let owned = metadata.is_file()
                    && (root.owner)(metadata.uid())
                    && metadata.mode() & 0o077 == 0;
                plan.rows.push(Row {
                    observed: root.object(&path)?,
                    path,
                    remove: owned,
                    reason: if owned {
                        "SeedDesk's protected leftover runtime-record staging file"
                    } else {
                        "a similarly named object without protected ownership; leave it alone"
                    }
                    .to_owned(),
                });
            }
        }
    }
    for row in &plan.rows {
        if row.path == PRIVATE || row.remove {
            if let Err(error) = check_removal_tree(root, &row.path, row.path != PRIVATE) {
                plan.refusals
                    .push(format!("Cannot remove {} safely: {error:#}", row.path));
            }
        }
    }
    match dependents::discover(root, host) {
        Ok(references) => plan.references = references,
        Err(error) => plan
            .refusals
            .push(format!("Could not check dependents: {error:#}")),
    }
    for reference in &plan.references {
        if reference.breaking && (reference.object == "launcher" || !options.disable) {
            plan.refusals.push(reference.description.clone());
        }
        // Removing login offering in disable mode can break autologin too.
        if reference.breaking && reference.object == "session" && options.disable {
            plan.refusals.push(reference.description.clone());
        }
    }
    if options.keep_packages || options.disable {
        plan.notes.push("Keep seeddesk-host-* claim packages: requested retention level; their package databases were not inspected.".to_owned());
    } else {
        plan.packages = packages::inventory(root, host)?;
        if let Some(inventory) = plan.packages.as_ref() {
            let backend = inventory.backend;
            for claim in inventory.claims.iter().filter(|claim| claim.installed) {
                if claim.held {
                    plan.refusals.push(format!(
                        "Claim package {} is held. {} Uninstall never overrides a hold.",
                        claim.name,
                        backend.hold_hint(&claim.name)
                    ));
                }
                plan.claims.push(claim.name.clone());
            }
            if !plan.claims.is_empty() {
                let args = backend.removal_arguments(inventory, &plan.claims, true);
                match host
                    .command(backend.removal_tool(), &args, false)
                    .and_then(|text| backend.removal_targets(&text))
                {
                    Ok(targets) => {
                        for package in &targets {
                            if !plan.claims.contains(package) {
                                plan.refusals.push(format!("Removing the claims would also remove {package}. Change that package's dependency on the SeedDesk claims or use --keep-packages."));
                            }
                        }
                        if let Err(error) = backend.validate_removal_targets(&targets, &plan.claims)
                        {
                            plan.refusals.push(format!("{error:#}"));
                        }
                    }
                    Err(error) => plan.refusals.push(backend.simulation_failure(&error)),
                }
                for claim in &plan.claims {
                    plan.notes.push(backend.removal_note(claim));
                }
            }
        } else {
            plan.notes.push("No supported native package database was found. Package claims are retained. Use your system's package manager to inspect and remove seeddesk-host-development and seeddesk-host-install manually; retain their dependencies.".to_owned());
        }
    }
    let mut provider_simulation = None;
    if !options.keep_packages && !options.disable {
        match providers::read(root).and_then(|entry| {
            if let Some(entry) = &entry {
                provider_simulation = Some(entry.simulate(host, &plan.claims)?);
                plan.notes.push(entry.note());
            }
            Ok(entry)
        }) {
            Ok(entry) => plan.restore_provider = entry,
            Err(error) => plan.refusals.push(format!("Cannot restore the previous crash handler safely: {error:#}. Review the replacement record, or use --keep-packages to keep it and the current handler.")),
        }
    } else {
        plan.notes.push(
            "Keep the crash handler and its replacement record with the retained host packages."
                .to_owned(),
        );
    }
    if let Some(inventory) = &plan.packages {
        plan.dependencies = dependencies::plan(
            root,
            inventory,
            &plan.claims,
            plan.restore_provider
                .as_ref()
                .zip(provider_simulation.as_deref()),
            host,
        );
        if !plan.dependencies.order.is_empty() {
            plan.notes.push("Refresh the linker cache after dependency packages are removed; leave it unchanged if every dependency is kept.".to_owned());
        }
        for decision in &plan.dependencies.decisions {
            plan.notes.push(format!(
                "{} dependency package {} ({}): {}.",
                if decision.remove { "Remove" } else { "Keep" },
                decision.name,
                decision.version,
                decision.reason
            ));
        }
        plan.notes.push("Keep packages not recorded as newly installed by SeedDesk: pre-existing and unrecorded packages are never removal targets.".to_owned());
        if let Some(notice) = &plan.dependencies.notice {
            plan.notes.push(notice.clone());
            for row in &mut plan.rows {
                if row.path == dependencies::RECORD {
                    row.remove = false;
                    row.reason = "keep damaged or unusable dependency provenance for manual review"
                        .to_owned();
                }
            }
        }
    }
    for row in &mut plan.rows {
        if FOOTPRINT
            .iter()
            .any(|entry| entry.path == row.path && matches!(entry.kind, Kind::HostPackage))
        {
            row.reason = if plan.claims.iter().any(|name| name == "seeddesk-host-install") {
                "Owned by seeddesk-host-install; the planned native package removal removes this file."
            } else {
                "Retain this host-package file; no removal of seeddesk-host-install is planned. Inspect its ownership with your system's package manager before removing it manually."
            }.to_owned();
        }
    }
    let old = root.object(crate::locations::PAM_SERVICE_PATH)?;
    if old.is_some() {
        plan.notes.push("Keep /etc/pam.d/seeddesk-unlock: administrator configuration. Manual removal: sudo rm -- /etc/pam.d/seeddesk-unlock . Safe once SeedDesk is gone and nothing else uses that PAM service.".to_owned());
    } else {
        plan.notes
            .push("/etc/pam.d/seeddesk-unlock is absent.".to_owned());
    }
    plan.notes.push("Never touch /usr/lib/pam.d/seeddesk-unlock, shared parent directories, or state in home directories.".to_owned());
    plan.rows.push(Row {
        path: RECORD_PATH.to_owned(),
        remove: plan.record_can_go && root.exists(RECORD_PATH)?,
        reason: if plan.record_can_go {
            "remove last, only after every object it vouches for is gone"
        } else {
            "retain provenance for objects kept by this plan"
        }
        .to_owned(),
        observed: root.object(RECORD_PATH)?,
    });
    Ok(())
}

fn same_filesystem(parent: &File, directory: &File) -> Result<bool> {
    if parent.metadata()?.dev() != directory.metadata()?.dev() {
        return Ok(false);
    }
    // A bind mount may keep st_dev. Linux's descriptor-local mount identity
    // distinguishes that boundary too, without parsing user-selected paths.
    fn mount_id(file: &File) -> Result<String> {
        let contents = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
        Ok(contents
            .lines()
            .find_map(|line| line.strip_prefix("mnt_id:\t"))
            .context("could not check the removal filesystem boundary")?
            .to_owned())
    }
    Ok(mount_id(parent)? == mount_id(directory)?)
}
fn check_removal_tree(root: &Root<'_>, absolute: &str, recursive: bool) -> Result<()> {
    match fs::symlink_metadata(root.at(absolute)?) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect the removal filesystem boundary"),
    }
    let directory = root
        .directory(absolute)?
        .context("removal directory disappeared")?;
    let parent = root
        .directory(
            Path::new(absolute)
                .parent()
                .context("directory has no parent")?
                .to_str()
                .context("invalid parent")?,
        )?
        .context("parent disappeared")?;
    ensure!(same_filesystem(&parent, &directory)?, "Keep mounted subtree {absolute}; unmount it before uninstalling. Nothing inside it was removed");
    if recursive {
        for child in root.children(absolute)? {
            check_removal_tree(root, &child, true)?;
        }
    }
    Ok(())
}

/// Unlink relative to pinned directory descriptors. Even a user-owned state
/// directory swapped for a link cannot turn purge into deletion outside it.
/// Record every completed unlink so a partial failure has an exact ledger.
fn remove(root: &Root<'_>, absolute: &str, removed: &mut Vec<String>) -> Result<()> {
    if !root.fence(absolute)? {
        return Ok(());
    }
    let parent = root
        .at(absolute)?
        .parent()
        .context("removal has no parent")?
        .to_path_buf();
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(parent)?;
    let name = Path::new(absolute)
        .file_name()
        .context("removal has no name")?;
    remove_at(&directory, name, absolute, removed)
}
fn remove_at(
    parent: &File,
    name: &std::ffi::OsStr,
    absolute: &str,
    removed: &mut Vec<String>,
) -> Result<()> {
    remove_at_with(parent, name, absolute, removed, &mut |_, _, _| Ok(()))
}
fn remove_at_with(
    parent: &File,
    name: &std::ffi::OsStr,
    absolute: &str,
    removed: &mut Vec<String>,
    before_open: &mut impl FnMut(&File, &std::ffi::OsStr, &str) -> Result<()>,
) -> Result<()> {
    let name_c = std::ffi::CString::new(name.as_bytes())?;
    // AT_SYMLINK_NOFOLLOW observes the link itself, never its target.
    let metadata = match rustix::fs::statat(parent, &name_c, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(metadata) => metadata,
        Err(error) if error == Errno::NOENT => return Ok(()),
        Err(error) => {
            return Err(io::Error::from(error))
                .with_context(|| format!("inspect {absolute} before removal"))
        }
    };
    let is_directory = FileType::from_raw_mode(metadata.st_mode) == FileType::Directory;
    if is_directory {
        before_open(parent, name, absolute)?;
        ensure!(metadata.st_dev == parent.metadata()?.dev(), "Keep mounted subtree {absolute}; unmount it before uninstalling. Nothing inside it was removed");
        // NOFOLLOW refuses a directory replaced by a symlink between
        // inspection and opening.
        let directory = open_at(
            parent,
            &name_c,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        )
        .map_err(|error| anyhow!("cannot safely open {absolute} for removal: {error}"))?;
        let descriptor = directory.as_raw_fd();
        let opened = directory.metadata()?;
        ensure!(
            opened.dev() == metadata.st_dev && opened.ino() == metadata.st_ino,
            "{absolute} changed before removal; its replacement was kept"
        );
        ensure!(
            same_filesystem(parent, &directory)?,
            "Keep mounted subtree {absolute}; unmount it before uninstalling"
        );
        // This proc link refers only to our pinned descriptor, never to a
        // user-selected symlink. Each child is again opened relative to it.
        let mut children = fs::read_dir(format!("/proc/self/fd/{descriptor}"))?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<Result<Vec<_>>>()?;
        // Unlink `.lock` files strictly after every non-lock sibling so
        // held locks keep mutual exclusion until the files they guard are gone.
        children.sort_by(|a, b| {
            a.as_bytes()
                .ends_with(b".lock")
                .cmp(&b.as_bytes().ends_with(b".lock"))
                .then_with(|| a.cmp(b))
        });
        for child in children {
            let printed = child
                .to_str()
                .context("a removed SeedDesk path cannot be printed")?;
            remove_at_with(
                &directory,
                &child,
                &format!("{absolute}/{printed}"),
                removed,
                before_open,
            )?;
        }
        let current = directory.metadata()?;
        ensure!(
            rustix::fs::statat(parent, &name_c, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|named| {
                named.st_dev == current.dev() && named.st_ino == current.ino()
            }),
            "{absolute} changed during removal; its replacement was left alone"
        );
    }
    // unlinkat never follows a leaf link; AT_REMOVEDIR removes only the empty
    // directory whose identity was reconfirmed above.
    let flags = if is_directory {
        AtFlags::REMOVEDIR
    } else {
        AtFlags::empty()
    };
    if let Err(error) = rustix::fs::unlinkat(parent, &name_c, flags) {
        return Err(io::Error::from(error)).with_context(|| format!("remove {absolute}"));
    }
    removed.push(absolute.to_owned());
    Ok(())
}

/// Missing or damaged provenance retains access and the record, while the
/// rest of uninstall proceeds. Account-tool failures remain real failures.
fn apply_device_groups(
    root: &Root<'_>,
    options: &Options,
    plan: &Plan,
    host: &mut impl Host,
    changes: &mut Vec<String>,
) -> Result<bool> {
    let keep = |changes: &mut Vec<String>, error: anyhow::Error| {
        changes.push(format!(
            "Kept sound/render membership and its record for review: {error:#}"
        ));
        false
    };
    if !plan.group_removals.is_empty() {
        let matching = (|| -> Result<()> {
            let row = plan
                .rows
                .iter()
                .find(|row| row.path == crate::device_groups::RECORD)
                .context("device-group provenance was not retained in the plan")?;
            ensure!(
                root.object(&row.path)? == row.observed,
                "device-group provenance changed during removal"
            );
            Ok(())
        })();
        if let Err(error) = matching {
            return Ok(keep(changes, error));
        }
    }
    let mut record = match crate::device_groups::read_record(root.path, root.owner) {
        Ok(Some(record)) => record,
        Ok(None) => return Ok(false),
        Err(error) => return Ok(keep(changes, error)),
    };
    for entry in &plan.group_removals {
        match group_is_still_added(host, entry) {
            Ok(true) => {}
            Ok(false) => return Ok(keep(changes, anyhow!("the recorded membership changed"))),
            Err(error) => return Ok(keep(changes, error)),
        }
        let Some(index) = record
            .entries
            .iter()
            .position(|candidate| candidate == entry)
        else {
            return Ok(keep(changes, anyhow!("the device-group entry changed")));
        };
        // Persist uncertainty before deleting. A failed record write cannot
        // authorize mutation or removal of a later administrator addition.
        record.entries[index].state = crate::device_groups::State::Pending;
        if let Err(error) = crate::device_groups::write_record(root.path, &record) {
            return Ok(keep(changes, error));
        }
        host.command(
            crate::device_groups::GPASSWD,
            &["--delete", &entry.user, "--", &entry.group],
            true,
        )?;
        changes.push(format!(
            "Removed SeedDesk-added {} membership for {}",
            entry.group, entry.user
        ));
        record.entries.remove(index);
        if let Err(error) = crate::device_groups::write_record(root.path, &record) {
            return Ok(keep(changes, error));
        }
    }
    if plan.keep_group_record && !options.disable {
        record.entries.retain(|entry| {
            entry.state == crate::device_groups::State::Pending
                || group_is_still_added(host, entry).unwrap_or(true)
        });
        if let Err(error) = crate::device_groups::write_record(root.path, &record) {
            return Ok(keep(changes, error));
        }
    }
    Ok(true)
}

fn reconfirm_removal(root: &Root<'_>, row: &Row, removed: &[String]) -> Result<()> {
    let current = root.object(&row.path)?;
    // A previously selected parent may already have removed this exact child.
    // Only our completed-unlink ledger proves that absence; a replacement,
    // including one at an already removed name, still fails the identity check.
    ensure!(
        current == row.observed
            || (current.is_none() && removed.iter().any(|path| path == &row.path)),
        "{} changed during removal; its replacement was kept",
        row.path
    );
    Ok(())
}

fn apply(
    root: &Root<'_>,
    options: &Options,
    plan: &Plan,
    host: &mut impl Host,
    output: &mut impl Write,
) -> Result<()> {
    plan.ready()?;
    let mut removed = Vec::new();
    let mut changed_commands = Vec::new();
    let result: Result<()> = (|| {
        if plan
            .claims
            .iter()
            .any(|claim| claim == "seeddesk-host-install")
            && root.exists(concat!(
                "/",
                crate::seeddesk_location!(NETWORK_SERVICE_UNIT_RELATIVE_PATH)
            ))?
        {
            host.command(
                crate::SYSTEMCTL_PATH,
                &[
                    "stop",
                    "seeddesk-network.socket",
                    "seeddesk-network.service",
                ],
                true,
            )?;
            changed_commands.push("Stopped SeedDesk's fixed network service".to_owned());
        }
        if plan
            .claims
            .iter()
            .any(|claim| claim == "seeddesk-host-install")
            && root.exists(concat!(
                "/",
                crate::seeddesk_location!(PRIVILEGED_SERVICE_UNIT_RELATIVE_PATH)
            ))?
            && root.exists(concat!(
                "/",
                crate::seeddesk_location!(PRIVILEGED_SERVICE_SOCKET_UNIT_RELATIVE_PATH)
            ))?
        {
            // Before deleting the runtime socket tree. The native package's
            // removal hook repeats this for removals without this controller.
            host.command(
                crate::SYSTEMCTL_PATH,
                &[
                    "stop",
                    "seeddesk-privileged.socket",
                    "seeddesk-privileged.service",
                ],
                true,
            )?;
            changed_commands.push("Stopped SeedDesk's fixed privileged service".to_owned());
        }
        for row in plan.rows.iter().filter(|row| {
            row.remove
                && row.path != RECORD_PATH
                && row.path != LOCK
                && !row.path.starts_with(PRIVATE)
        }) {
            reconfirm_removal(root, row, &removed)?;
            remove(root, &row.path, &mut removed)
                .with_context(|| format!("remove {}", row.path))?;
        }
        host.command(crate::SYSTEMCTL_PATH, &["daemon-reload"], true)?;
        changed_commands.push("Reloaded systemd's unit definitions".to_owned());
        if !plan.claims.is_empty() {
            let inventory = plan
                .packages
                .as_ref()
                .context("package claims were not inspected")?;
            let backend = inventory.backend;
            let args = backend.removal_arguments(inventory, &plan.claims, false);
            host.command(backend.removal_tool(), &args, true)?;
            changed_commands.push(format!(
                "Removed package claims: {}",
                plan.claims.join(", ")
            ));
        }
        if let Some(replacement) = &plan.restore_provider {
            replacement.apply(host)?;
            changed_commands.push(
                "Restored the previous crash handler and its package installation mark".to_owned(),
            );
        }
        if let Some(inventory) = &plan.packages {
            dependencies::apply(
                root,
                inventory,
                &plan.dependencies,
                host,
                &mut changed_commands,
            )?;
        }
        let can_remove_groups =
            apply_device_groups(root, options, plan, host, &mut changed_commands)?;
        for row in plan.rows.iter().filter(|row| {
            row.remove
                && row.path != RECORD_PATH
                && row.path.starts_with(PRIVATE)
                && (row.path != crate::device_groups::RECORD || can_remove_groups)
        }) {
            remove(root, &row.path, &mut removed)
                .with_context(|| format!("remove {}", row.path))?;
        }
        if plan.record_can_go {
            let record = strict_record(root)?;
            for path in record.entries.keys() {
                if path != PRIVATE {
                    ensure!(
                        !root.exists(path)?,
                        "keep the install record because {path} remains"
                    );
                }
            }
            remove(root, RECORD_PATH, &mut removed)?;
        }
        if !options.disable && root.exists(PRIVATE)? && root.children(PRIVATE)?.is_empty() {
            fs::remove_dir(root.at(PRIVATE)?)?;
            removed.push(PRIVATE.to_owned());
        }
        Ok(())
    })();
    for path in &removed {
        writeln!(output, "Removed {path}.")?;
    }
    for command in &changed_commands {
        writeln!(output, "{command}.")?;
    }
    if let Err(error) = result {
        writeln!(output, "Uninstall did not finish: {error:#}")?;
        if removed.is_empty() {
            writeln!(output, "No filesystem object was removed.")?;
        }
        // Report only planned objects, once each, in the plan's order. Do
        // not walk retained homes, a mounted subtree or unrelated children.
        for row in &plan.rows {
            if row.observed.is_some() || row.path == LOCK {
                match root.exists(&row.path) {
                    Ok(true) => writeln!(output, "Remains: {}.", row.path)?,
                    Ok(false) => {}
                    Err(error) => writeln!(
                        output,
                        "Could not inspect what remains at {}: {error:#}; it may remain.",
                        row.path
                    )?,
                }
            }
        }
        if let Some(observed) = &plan.packages {
            let backend = observed.backend;
            writeln!(output, "A failed host command may have partly acted; inspect the reported systemd or {} command before retrying.", backend.manager())?;
            match backend.claim_inventory(root, host) {
                Ok(inventory) => {
                    let claims: Vec<_> = inventory
                        .claims
                        .iter()
                        .filter(|claim| claim.installed)
                        .map(|claim| claim.name.as_str())
                        .collect();
                    writeln!(
                        output,
                        "Package claims still installed: {}.",
                        if claims.is_empty() {
                            "none".to_owned()
                        } else {
                            claims.join(", ")
                        }
                    )?;
                }
                Err(_) => writeln!(
                    output,
                    "Package removal may have partly changed packages; inspect {} before retrying.",
                    backend.removal_repair_hint()
                )?,
            }
        } else {
            writeln!(output, "A failed host command may have partly acted; inspect the reported systemd command before retrying. Package claims were retained.")?;
        }
        return Err(error);
    }
    writeln!(
        output,
        "SeedDesk uninstall finished. Objects marked Keep in the plan remain."
    )?;
    Ok(())
}

fn confirm(
    options: &Options,
    terminal: bool,
    input: &mut impl io::BufRead,
    output: &mut impl Write,
) -> Result<()> {
    if options.yes {
        return Ok(());
    }
    ensure!(terminal, "Nothing was changed. Confirmation needs a terminal; use --yes only after reviewing --dry-run.");
    write!(output, "Apply this uninstall plan? Type yes to continue: ")?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    ensure!(
        answer.trim() == "yes",
        "Nothing was changed; uninstall was not confirmed."
    );
    Ok(())
}

/// Acquisition context belongs in the lock's diagnostic record. No raw
/// diagnostic JSON is emitted to the person, and dry-run never takes a lock.
struct OperationLock {
    lock: HeldFlock,
    path: PathBuf,
    created: bool,
}
impl OperationLock {
    fn remove_name(&self) -> Result<()> {
        let metadata = fs::symlink_metadata(&self.path)?;
        let held = self.lock.file().metadata()?;
        ensure!(
            metadata.dev() == held.dev() && metadata.ino() == held.ino(),
            "The controller lock changed; its replacement was kept"
        );
        fs::remove_file(&self.path).context("remove the controller operation lock")
    }
}
fn operation_lock(root: &Root<'_>) -> Result<OperationLock> {
    let path = root.at(LOCK)?;
    // /run/lock is normally root-owned and sticky but world writable. It is
    // not an installation directory: pin it without imposing the private
    // root's no-write permission rule on this host directory.
    let parent = root
        .directory("/run/lock")?
        .context("the controller lock directory is missing")?;
    ensure!(
        (root.owner)(parent.metadata()?.uid()),
        "SeedDesk's operation lock directory is not root-owned."
    );
    // A scratch root has no installed account of its own.
    let owners = if root.path == Path::new("/") {
        crate::maintenance::lock_owners(root.owner)?
    } else {
        crate::operation_lock::LockOwners {
            root: root.owner,
            account: None,
            acting: None,
        }
    };
    let (file, created) = crate::operation_lock::open_in(
        &parent,
        path.file_name()
            .context("SeedDesk's operation lock has no name")?,
        owners,
    )?;
    let purpose = CrossProcessLockPurpose::LauncherUninstall;
    let lock = match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)? {
        Ok(lock) => lock,
        Err((file, _)) => {
            let detail = crate::lock_diagnostics::read_lock_context(&file)
                .ok()
                .flatten()
                .map_or_else(
                    || "published acquisition context is unavailable".to_owned(),
                    |context| format!("published acquisition: {}", context.describe()),
                );
            anyhow::bail!("Uninstall could not acquire SeedDesk's operation lock. SeedDesk is being installed, started or stopped; wait and retry. {detail}");
        }
    };
    let held = OperationLock {
        lock,
        path,
        created,
    };
    if let Err(error) = crate::lock_diagnostics::publish_lock_context(
        held.lock.file(),
        purpose,
        LockMode::Exclusive,
        crate::lock_diagnostics::LockProvenance::ExclusiveAcquisition,
        crate::clock::wall(),
    ) {
        if created {
            let _ = held.remove_name();
        }
        return Err(error).context("publish the uninstall lock acquisition");
    }
    Ok(held)
}

pub(crate) fn run(options: Options) -> i32 {
    let root = Root {
        path: Path::new("/"),
        owner: crate::owner_is_immutable_root,
    };
    run_with(
        &root,
        &options,
        &mut SystemHost,
        io::stdin().is_terminal(),
        &mut io::stdin().lock(),
        &mut io::stdout().lock(),
        || {
            crate::process::require_root(&format!("sudo {TRUSTED_CONTROLLER_PATH} uninstall"))?;
            crate::trust::require_trusted_operational_controller("uninstall")?;
            crate::trust::require_operational_executables(
                "uninstall",
                &[crate::SYSTEMCTL_PATH, crate::LOGINCTL_PATH],
            )?;
            Ok(())
        },
    )
}

fn run_with(
    root: &Root<'_>,
    options: &Options,
    host: &mut impl Host,
    terminal: bool,
    input: &mut impl io::BufRead,
    output: &mut impl Write,
    authorize: impl FnOnce() -> Result<()>,
) -> i32 {
    let prepared = (|| -> Result<Plan> {
        if let Err(error) = authorize() {
            writeln!(
                output,
                "SeedDesk uninstall plan:\n  Cannot proceed: {error:#}"
            )?;
            return Err(error);
        }
        let mut plan = plan(root, options, host)?;
        if root.path == Path::new("/")
            && (!plan.claims.is_empty()
                || !plan.dependencies.order.is_empty()
                || plan.restore_provider.is_some())
        {
            let backend = plan
                .packages
                .as_ref()
                .map(|inventory| inventory.backend)
                .unwrap_or(crate::native_packages::Backend::Dpkg);
            let mut removal_tools = vec![backend.removal_tool()];
            if !plan.dependencies.order.is_empty() {
                removal_tools.push(dependencies::linker_cache_tool(backend));
            }
            if plan.restore_provider.is_some() {
                removal_tools.push(crate::native_packages::Backend::Dpkg.removal_tool());
            }
            if let Err(error) =
                crate::trust::require_operational_executables("uninstall", &removal_tools)
            {
                plan.refusals
                    .push(format!("Package removal is unavailable: {error:#}"));
            }
        }
        if root.path == Path::new("/") && !plan.group_removals.is_empty() {
            if let Err(error) = crate::trust::require_operational_executables(
                "uninstall",
                &[crate::device_groups::GPASSWD, crate::device_groups::GETENT],
            ) {
                plan.refusals
                    .push(format!("Device-group removal is unavailable: {error:#}"));
            }
        }
        plan.print(output)?;
        // Even a refused root plan shows account-only advice. Its terminal
        // output is never returned to this plan or interpreted as authority.
        let account_plan = if root.path == Path::new("/") {
            crate::maintenance::account_uninstall(options, true)
        } else {
            Ok(())
        };
        plan.ready()?;
        account_plan?;
        if !options.dry_run {
            confirm(options, terminal, input, output)?;
        }
        Ok(plan)
    })();
    let plan = match prepared {
        Ok(plan) => plan,
        Err(error) => {
            let _ = writeln!(
                output,
                "Uninstall refused before changing anything: {error:#}"
            );
            return 75;
        }
    };
    if options.dry_run {
        return 0;
    }
    let held = match operation_lock(root) {
        Ok(held) => held,
        Err(error) => {
            let _ = writeln!(
                output,
                "Uninstall refused before changing anything: {error:#}"
            );
            return 75;
        }
    };
    // All evidence is rebuilt under the lock before any change.
    if let Err(error) =
        plan::revalidate(root, options, &plan, host).and_then(|()| check_observed(root, &plan))
    {
        if held.created {
            if let Err(cleanup) = held.remove_name() {
                let _ = writeln!(
                    output,
                    "Could not remove the newly created operation lock: {cleanup:#}"
                );
            }
        }
        let _ = writeln!(
            output,
            "Uninstall refused before changing anything: {error:#}"
        );
        return 75;
    }
    let account_removal = if root.path == Path::new("/") {
        (|| {
            if !options.disable && crate::maintenance::account_mode()? {
                crate::maintenance::recover()?;
            }
            crate::maintenance::account_uninstall(options, false)
        })()
    } else {
        Ok(())
    };
    if let Err(error) = account_removal {
        let _ = writeln!(
            output,
            "Account removal refused; root installation retained: {error:#}"
        );
        return 1;
    }
    let status = if apply(root, options, &plan, host, output).is_ok() {
        0
    } else {
        1
    };
    if (status == 0 && !options.disable) || (held.created && options.disable) {
        if let Err(error) = held.remove_name() {
            let _ = writeln!(output, "The controller lock remains at {LOCK}: {error:#}");
            return 1;
        }
    }
    status
}

fn check_observed(root: &Root<'_>, plan: &Plan) -> Result<()> {
    for row in plan
        .rows
        .iter()
        .filter(|row| row.remove && row.observed.is_some())
    {
        ensure!(
            root.object(&row.path)? == row.observed,
            "{} changed after confirmation; its replacement was kept",
            row.path
        );
    }
    Ok(())
}

mod plan {
    use super::*;
    pub(super) fn revalidate(
        root: &Root<'_>,
        options: &Options,
        original: &Plan,
        host: &mut impl Host,
    ) -> Result<()> {
        let current = super::plan(root, options, host)?;
        current.ready()?;
        ensure!(current == *original, "The installation or its dependents changed while you reviewed the plan. Nothing was removed; run uninstall again to review the new plan.");
        Ok(())
    }
}

/// Read-only APT callback: reject a solver change before dpkg removes anything.
pub(crate) fn apt_removal_guard(allowed: &str) -> Result<()> {
    ensure!(
        crate::native_packages::Backend::Dpkg.valid_name(allowed),
        "The package removal guard needs one valid package name"
    );
    let mut bytes = Vec::new();
    io::stdin().take(CONFIG_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= CONFIG_LIMIT,
        "APT's package actions exceed the inspection limit"
    );
    providers::guard_removals(std::str::from_utf8(&bytes)?, allowed)
}

/// APT invokes this inside its locked transaction, before dpkg acts.
pub(crate) fn apt_dependency_guard(allowed: &str) -> Result<()> {
    let root = Root {
        path: Path::new("/"),
        owner: crate::owner_is_immutable_root,
    };
    let backend = crate::native_packages::Backend::Dpkg;
    let record = dependencies::read(&root, backend)?.context("dependency provenance is missing")?;
    let version = record
        .packages
        .get(allowed)
        .context("dependency was not recorded as newly installed")?;
    let observed = backend
        .claim_removal()
        .dependencies(&root, &mut SystemHost, &[allowed])?;
    let package = observed.get(allowed).context("dependency is absent")?;
    ensure!(
        package.installed
            && package.automatic
            && !package.held
            && package.version.as_ref() == Some(version),
        "dependency state or version changed; keep it"
    );
    let mut bytes = Vec::new();
    io::stdin().take(CONFIG_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= CONFIG_LIMIT,
        "APT's package actions exceed the inspection limit"
    );
    let text = std::str::from_utf8(&bytes)?;
    providers::guard_removals(text, allowed)?;
    dependencies::guard_no_install(text)
}

#[cfg(test)]
#[path = "uninstall_suite_tests.rs"]
mod suite_tests;
#[cfg(test)]
#[path = "uninstall_tests.rs"]
mod tests;

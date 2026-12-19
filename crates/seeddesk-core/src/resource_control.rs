//! Host resource control for background process trees.
//!
//! The fixed host package owns the cgroup and the privileged service enrolls
//! callers directly.  A caller can request only that its own process be demoted;
//! the kernel-reported peer PID is the complete request.
//!
//! The group protects the desktop through the kernel: the idle CPU class on a
//! partition that leaves whole cores to the desktop, a low I/O weight on
//! drives whose I/O cost control is on, a memory ceiling that leaves the
//! desktop its headroom, and the OOM killer's first choice. The desktop user
//! may divide the group further, one child per job, to read what each job
//! used; the group's own limits stay root's and hold for every child.

use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use crate::system::BACKGROUND_WORK_SERVICE_NAME;

pub const BACKGROUND_WORK_SOCKET_ENV: &str = "SEEDDESK_BACKGROUND_WORK_SOCKET";
pub const BACKGROUND_WORK_SOCKET_PATH: &str = crate::locations::BACKGROUND_WORK_SOCKET_PATH;

/// Broker-published status file (<runtime_dir>/background-work-status-v1.json) consulted by
/// Mutator, asset-repo, Merge Manager, and SDScheduler launchers to fail closed until broker Retry
/// adopts a valid cgroup.
pub const BACKGROUND_WORK_STATUS_NAME: &str = "background-work-status-v1.json";
pub const BACKGROUND_WORK_STATUS_SCHEMA: u32 = 1;
pub const MAX_BACKGROUND_WORK_REASON_CHARS: usize = 240;
const MAX_BACKGROUND_WORK_STATUS_BYTES: usize = 4096;
pub const BACKGROUND_WORK_DEFAULT_UNAVAILABLE_REASON: &str =
    "The background-work control group could not be validated.";

/// Every enrolled process tree shares one cgroup in the kernel's idle CPU
/// class. Unlike the minimum ordinary weight, this class receives no CPU time
/// on an allowed CPU while ordinary foreground work there is runnable.
pub const BACKGROUND_WORK_CPU_IDLE: u8 = 1;

/// Leaf cgroup holding enrolled processes and the resident holder; keeping processes out of the
/// parent group enables per-child memory accounting (used by sibling Test Worker Pool job cgroups).
pub const BACKGROUND_WORK_ENROLLED_LEAF: &str = "work";

/// Background I/O weight (10 vs. default 100, giving saturated desktop groups 10x share while idle
/// desktops yield the whole drive); kept above minimum to avoid starving background work.
pub const BACKGROUND_WORK_IO_WEIGHT: u16 = 10;

/// Max OOM score_adj (1000) outranking desktop processes (0..300 unless >70% RAM); set with
/// privilege by the broker so background processes cannot lower it.
pub const BACKGROUND_WORK_OOM_SCORE_ADJUST: i16 = 1000;

/// Desktop RAM headroom for MemoryHigh (16 GiB covers measured 10.8 GiB unreclaimable + 2 GiB
/// mapped files with 25% margin; machines under 2x this reserve half their RAM).
pub use background_policy::BACKGROUND_WORK_DESKTOP_HEADROOM_BYTES;

/// NVMe io.cost.qos policy: sets 5ms p95 latency (kernel default 0 never saturates NVMe) and keeps
/// min scaling at 100% rather than kernel's 1% floor, which throttled a 2.9 GB encrypted-root
/// writeback burst for minutes.
#[derive(serde::Deserialize)]
struct HostKernelSettings {
    inotify_instances_floor: u64,
    delay_accounting: u64,
    io_cost_qos: String,
}

static HOST_KERNEL_SETTINGS: std::sync::LazyLock<HostKernelSettings> =
    std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/host-kernel-settings.json"))
            .expect("SeedDesk's declared host kernel settings must be valid")
    });

/// The package's per-user inotify floor, shared by the desktop, directory
/// watchers, Mutator chats and every gate running as that user.
pub fn inotify_instance_floor() -> u64 {
    HOST_KERNEL_SETTINGS.inotify_instances_floor
}

/// Repair missing boot/package policy without modifying a live desktop.
pub const HOST_KERNEL_SETTINGS_REPAIR: &str =
    "Run sudo systemctl restart seeddesk-host-kernel-settings.service. If the unit is missing, run sudo make run-fast from the SeedDesk checkout.";

pub const CPU_SYSFS_ROOT: &str = "/sys/devices/system/cpu";
const BLOCK_DEVICES: &str = "/sys/block";
const IO_COST_QOS: &str = "/sys/fs/cgroup/io.cost.qos";
#[cfg(test)]
const MIB: u64 = 1 << 20;

// The shared root provisioner also uses this module's delegation helpers.
#[allow(dead_code)]
#[path = "spawner/background_policy.rs"]
pub(crate) mod background_policy;
pub use background_policy::{
    background_cpu_partition, background_work_memory_high, background_work_memory_high_for,
    BackgroundCpuPartition,
};
#[cfg(test)]
use background_policy::{background_cpu_partition_from, physical_memory_bytes};
pub use background_policy::{format_cpu_list, parse_cpu_list, physical_cores, read_cpu_list};

/// The system manager places a service assigned to `-.slice` directly below
/// the unified hierarchy's root.
pub fn background_work_control_group() -> PathBuf {
    Path::new("/sys/fs/cgroup").join(BACKGROUND_WORK_SERVICE_NAME)
}

pub fn background_work_enrollment_group() -> PathBuf {
    background_work_control_group().join(BACKGROUND_WORK_ENROLLED_LEAF)
}

/// The kernel's name for the enrollment group, as `/proc/<pid>/cgroup`
/// reports a member of it.
pub fn background_work_enrollment_kernel_group() -> String {
    format!("/{BACKGROUND_WORK_SERVICE_NAME}/{BACKGROUND_WORK_ENROLLED_LEAF}")
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct IoCostDevice {
    /// The kernel's device name, such as `nvme1n1`.
    pub name: String,
    /// Its `major:minor` number, which `io.cost.qos` is keyed by.
    pub number: String,
}

/// Enumerates NVMe namespaces/multipath paths with their own request queue (multipath heads lack
/// one); refuses before mutating if NVMe queues exist without io.cost.qos.
pub fn background_io_cost_devices() -> Result<Vec<IoCostDevice>> {
    let devices = io_cost_devices_in(Path::new(BLOCK_DEVICES))?;
    ensure!(
        devices.is_empty() || Path::new(IO_COST_QOS).is_file(),
        "this kernel has no I/O cost controller ({IO_COST_QOS} is missing), so background work cannot be kept from delaying the desktop's disk access on {}",
        devices
            .iter()
            .map(|device| device.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(devices)
}

fn io_cost_devices_in(block_devices: &Path) -> Result<Vec<IoCostDevice>> {
    let entries = fs::read_dir(block_devices)
        .with_context(|| format!("list the block devices in {}", block_devices.display()))?;
    let mut devices = Vec::new();
    for entry in entries {
        let entry = entry.context("read a block device entry")?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let device = entry.path();
        if !name.starts_with("nvme") || !device.join("mq").is_dir() {
            continue;
        }
        let number = match fs::read_to_string(device.join("dev")) {
            Ok(number) => number,
            // Native multipath paths can have a queue without an addressable
            // block-device number. This also covers a device just removed.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("read the device number of {name}"))
            }
        };
        let number = number.trim();
        ensure!(
            number.split_once(':').is_some_and(|(major, minor)| {
                !major.is_empty()
                    && !minor.is_empty()
                    && major.bytes().all(|byte| byte.is_ascii_digit())
                    && minor.bytes().all(|byte| byte.is_ascii_digit())
            }),
            "{name} has an unreadable device number {number:?}"
        );
        devices.push(IoCostDevice {
            name,
            number: number.to_owned(),
        });
    }
    devices.sort();
    Ok(devices)
}

/// Check the fixed host-package settings; never write a kernel tunable from
/// a desktop launch. NVMe checks include native multipath paths with queues.
pub fn warn_host_kernel_settings() {
    warn_host_kernel_settings_at(Path::new("/"));
}

fn warn_host_kernel_settings_at(root: &Path) {
    for warning in host_kernel_settings_warnings_at(root) {
        eprintln!("SeedDesk warning: {warning}. {HOST_KERNEL_SETTINGS_REPAIR}");
    }
    if let Some(warning) = host_io_cost_warning_at(root) {
        eprintln!("SeedDesk warning: {warning}. {HOST_KERNEL_SETTINGS_REPAIR}");
    }
    // A missing package policy must not prevent a login. The desktop warning
    // source reads the same effective state and keeps its repair visible.
}

/// Read-only warning for the desktop's warning badge. It clears only once
/// every addressable NVMe queue has the package's effective QoS policy.
pub fn host_io_cost_warning() -> Option<String> {
    host_io_cost_warning_at(Path::new("/"))
}

/// Checks sys/block and io.cost.qos below root; used by the desktop fault-injection build to read
/// the headless session's device tree.
pub fn host_io_cost_warning_at(root: &Path) -> Option<String> {
    io_cost_devices_in(&root.join("sys/block"))
        .and_then(|devices| verify_io_cost_at(&root.join("sys/fs/cgroup/io.cost.qos"), &devices))
        .err()
        .map(|error| format!("{error:#}"))
}

fn host_kernel_settings_warnings_at(root: &Path) -> Vec<String> {
    let mut failures = Vec::new();
    let settings = &*HOST_KERNEL_SETTINGS;
    for (path, description, required, exact) in [
        (
            "proc/sys/fs/inotify/max_user_instances",
            "the directory-watch allowance",
            settings.inotify_instances_floor,
            false,
        ),
        (
            "proc/sys/kernel/task_delayacct",
            "Task Manager's per-process disk-wait accounting",
            settings.delay_accounting,
            true,
        ),
    ] {
        match fs::read_to_string(root.join(path)) {
            Ok(text)
                if text.trim().parse::<u64>().is_ok_and(|current| {
                    if exact {
                        current == required
                    } else {
                        current >= required
                    }
                }) => {}
            Ok(text) => failures.push(format!(
                "{description} is not configured (/{path} reads {:?}; needs {}{required})",
                text.trim(),
                if exact { "" } else { "at least " }
            )),
            Err(error) => failures.push(format!("cannot check {description} at /{path}: {error}")),
        }
    }
    // These two checks remain advisory: lack of directory watches or
    // delay accounting must not turn a usable desktop into a failed login.
    failures
}

/// Background work's low I/O weight protects the desktop only when each
/// NVMe request queue has the package's QoS policy. An empty NVMe census needs
/// no I/O cost interface, preserving hosts that have only other disk types.
fn verify_io_cost_at(qos: &Path, devices: &[IoCostDevice]) -> Result<()> {
    if devices.is_empty() {
        return Ok(());
    }
    let state = fs::read_to_string(qos).context("read the host package's I/O cost settings")?;
    for device in devices {
        ensure!(
            io_cost_is_configured(&state, &device.number),
            "I/O cost control is not configured for {} ({}); background work could delay the desktop's disk access",
            device.name,
            device.number,
        );
    }
    Ok(())
}

fn io_cost_is_configured(state: &str, number: &str) -> bool {
    state.lines().any(|line| {
        let mut fields = line.split_ascii_whitespace();
        if fields.next() != Some(number) {
            return false;
        }
        let settings = fields
            .filter_map(|field| field.split_once('='))
            .collect::<BTreeMap<_, _>>();
        HOST_KERNEL_SETTINGS
            .io_cost_qos
            .split_ascii_whitespace()
            .filter_map(|field| field.split_once('='))
            .all(|(key, value)| settings.get(key) == Some(&value))
    })
}

#[cfg(test)]
use background_policy::delegate_background_work_group;
#[cfg(test)]
use background_policy::{enable_io_accounting, lists_controller};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundWorkUnavailable {
    pub reason: String,
}

impl BackgroundWorkUnavailable {
    #[must_use]
    pub fn new(reason: impl AsRef<str>) -> Self {
        Self {
            reason: sanitize_background_work_reason(reason.as_ref()),
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.reason.is_empty(),
            "background-work unavailable reason must not be empty"
        );
        ensure!(
            self.reason.chars().count() <= MAX_BACKGROUND_WORK_REASON_CHARS,
            "background-work unavailable reason exceeds {MAX_BACKGROUND_WORK_REASON_CHARS} characters"
        );
        ensure!(
            !self.reason.chars().any(char::is_control),
            "background-work unavailable reason must not contain control characters"
        );
        Ok(())
    }
}

#[must_use]
pub fn sanitize_background_work_reason(reason: &str) -> String {
    let mut normalized = String::new();
    let mut previous_space = true;
    for character in reason.chars() {
        if character.is_control() || character.is_whitespace() {
            if !previous_space {
                normalized.push(' ');
                previous_space = true;
            }
        } else {
            normalized.push(character);
            previous_space = false;
        }
    }
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return BACKGROUND_WORK_DEFAULT_UNAVAILABLE_REASON.to_owned();
    }
    trimmed
        .chars()
        .take(MAX_BACKGROUND_WORK_REASON_CHARS)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackgroundWorkState {
    Available(BackgroundWorkControl),
    Unavailable(BackgroundWorkUnavailable),
}

impl BackgroundWorkState {
    #[must_use]
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available(_))
    }

    #[must_use]
    pub fn cpus(&self) -> Option<&BackgroundCpuPartition> {
        match self {
            Self::Available(control) => Some(&control.cpus),
            Self::Unavailable(_) => None,
        }
    }

    #[must_use]
    pub fn control(&self) -> Option<&BackgroundWorkControl> {
        match self {
            Self::Available(control) => Some(control),
            Self::Unavailable(_) => None,
        }
    }

    #[must_use]
    pub fn unavailable(&self) -> Option<&BackgroundWorkUnavailable> {
        match self {
            Self::Available(_) => None,
            Self::Unavailable(unavailable) => Some(unavailable),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundWorkStatusDocument {
    pub schema: u32,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl BackgroundWorkStatusDocument {
    #[must_use]
    pub fn from_state(state: &BackgroundWorkState) -> Self {
        match state {
            BackgroundWorkState::Available(_) => Self {
                schema: BACKGROUND_WORK_STATUS_SCHEMA,
                available: true,
                reason: None,
            },
            BackgroundWorkState::Unavailable(unavailable) => Self {
                schema: BACKGROUND_WORK_STATUS_SCHEMA,
                available: false,
                reason: Some(sanitize_background_work_reason(&unavailable.reason)),
            },
        }
    }
}

/// Atomically publish the broker's current background-work state inside
/// `runtime_directory` (owner-only mode `0o600`, following no symlink).
pub fn write_background_work_status(
    runtime_directory: &Path,
    state: &BackgroundWorkState,
) -> Result<PathBuf> {
    let path = runtime_directory.join(BACKGROUND_WORK_STATUS_NAME);
    let document = BackgroundWorkStatusDocument::from_state(state);
    let mut encoded =
        serde_json::to_vec(&document).context("encode background-work status document")?;
    encoded.push(b'\n');
    let mut replacing = seeddesk_atomic_file::Replacing::create_exact(&path)
        .with_context(|| format!("stage background-work status {}", path.display()))?;
    replacing
        .write_all(&encoded)
        .with_context(|| format!("write background-work status {}", path.display()))?;
    replacing
        .commit_with_permissions(fs::Permissions::from_mode(0o600))
        .with_context(|| format!("publish background-work status {}", path.display()))?;
    Ok(path)
}

/// Reads and verifies the status file, returning Ok(None) if absent; rejects symlinks, foreign
/// ownership, oversized files, or malformed JSON to fail closed.
pub fn read_background_work_status_at(path: &Path) -> Result<Option<BackgroundWorkStatusDocument>> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("open background-work status {}", path.display()))
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect background-work status {}", path.display()))?;
    ensure!(
        metadata.is_file(),
        "background-work status {} is not a regular file",
        path.display()
    );
    let expected_uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.uid() == expected_uid,
        "background-work status {} is owned by uid {}, not {expected_uid}",
        path.display(),
        metadata.uid()
    );
    ensure!(
        metadata.len() <= MAX_BACKGROUND_WORK_STATUS_BYTES as u64,
        "background-work status {} exceeds {MAX_BACKGROUND_WORK_STATUS_BYTES} bytes",
        path.display()
    );
    let mut bytes = Vec::new();
    io::Read::by_ref(&mut file)
        .take((MAX_BACKGROUND_WORK_STATUS_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read background-work status {}", path.display()))?;
    ensure!(
        bytes.len() <= MAX_BACKGROUND_WORK_STATUS_BYTES,
        "background-work status {} exceeds {MAX_BACKGROUND_WORK_STATUS_BYTES} bytes",
        path.display()
    );
    let document: BackgroundWorkStatusDocument = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse background-work status {}", path.display()))?;
    ensure!(
        document.schema == BACKGROUND_WORK_STATUS_SCHEMA,
        "unsupported background-work status schema {}",
        document.schema
    );
    if document.available {
        ensure!(
            document.reason.is_none(),
            "available background-work status must not carry an unavailable reason"
        );
    } else {
        let reason = document
            .reason
            .as_deref()
            .context("unavailable background-work status is missing its diagnostic reason")?;
        BackgroundWorkUnavailable {
            reason: reason.to_owned(),
        }
        .validate()?;
    }
    Ok(Some(document))
}

#[must_use]
pub fn background_work_status_path() -> Option<PathBuf> {
    if let Ok(layout) = crate::locations::RuntimeLocations::from_session() {
        return Some(layout.runtime_directory().join(BACKGROUND_WORK_STATUS_NAME));
    }
    let xdg_runtime = env::var_os("XDG_RUNTIME_DIR")?;
    let xdg_runtime = PathBuf::from(xdg_runtime);
    if !xdg_runtime.is_absolute() {
        return None;
    }
    Some(
        xdg_runtime
            .join(crate::locations::ACCOUNT_RUNTIME_NAME)
            .join(BACKGROUND_WORK_STATUS_NAME),
    )
}

#[must_use]
pub fn heavy_job_refusal_message(job_description: &str, reason: &str) -> String {
    let reason = sanitize_background_work_reason(reason);
    format!(
        "Cannot start {job_description}: background work protection is unavailable ({reason}). \
         Heavy builds and gates are paused so they cannot starve the desktop. \
         Use Retry in the desktop warning notice once background work protection is restored."
    )
}

/// Refuse to start a heavy background job when the session's broker reports
/// that background-work resource control is unavailable (or when the status
/// file is unreadable/invalid).
pub fn require_background_work_for_heavy_job(job_description: &str) -> Result<()> {
    require_background_work_for_heavy_job_at(
        background_work_status_path().as_deref(),
        job_description,
    )
}

pub fn require_background_work_for_heavy_job_at(
    status_path: Option<&Path>,
    job_description: &str,
) -> Result<()> {
    let Some(path) = status_path else {
        return Ok(());
    };
    match read_background_work_status_at(path) {
        Ok(None) => Ok(()),
        Ok(Some(document)) if document.available => Ok(()),
        Ok(Some(document)) => {
            let reason = document
                .reason
                .as_deref()
                .unwrap_or(BACKGROUND_WORK_DEFAULT_UNAVAILABLE_REASON);
            bail!("{}", heavy_job_refusal_message(job_description, reason));
        }
        Err(error) => {
            bail!(
                "Cannot start {job_description}: SeedDesk could not verify background work \
                 protection status ({error:#}). Heavy builds and gates are paused until \
                 background work protection is restored."
            );
        }
    }
}

/// Live session status overrides the launch env var so Retry enables enrollment for running apps
/// without restart.
pub fn background_work_is_available() -> io::Result<bool> {
    let env_socket = env::var_os(BACKGROUND_WORK_SOCKET_ENV);
    let session_status = crate::locations::RuntimeLocations::from_session()
        .ok()
        .map(|layout| layout.runtime_directory().join(BACKGROUND_WORK_STATUS_NAME));
    background_work_is_available_with(env_socket.as_deref(), session_status.as_deref())
}

fn background_work_is_available_with(
    env_socket: Option<&OsStr>,
    session_status: Option<&Path>,
) -> io::Result<bool> {
    if let Some(path) = env_socket {
        if path != OsStr::new(BACKGROUND_WORK_SOCKET_PATH) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{BACKGROUND_WORK_SOCKET_ENV} names unexpected endpoint {path:?}"),
            ));
        }
    }
    if let Some(status_path) = session_status {
        match read_background_work_status_at(status_path) {
            Ok(Some(document)) => return Ok(document.available),
            Ok(None) => {}
            Err(_) => return Ok(false),
        }
    }
    Ok(env_socket.is_some())
}

/// Ask the fixed privileged service to enroll this process. The caller does
/// this before starting descendants; the environment value is an offer marker, never a socket transport.
pub fn enter_background_work() -> Result<()> {
    ensure!(
        background_work_is_available()?,
        "this SeedDesk session offers no background-work resource control"
    );
    let outcome = crate::privileged_service::enroll_self()
        .context("enroll this process through SeedDesk's fixed privileged service")?;
    ensure!(
        outcome == crate::process_priority::PriorityOutcome::Applied,
        "SeedDesk could not place this process in background resource control ({outcome:?})"
    );
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundWorkControl {
    pub cpus: BackgroundCpuPartition,
    pub memory_high: u64,
}

impl BackgroundWorkControl {
    /// Construct a control summary for headless broker fixtures without
    /// requiring a live host background-work cgroup.
    #[doc(hidden)]
    #[must_use]
    pub fn available_for_test() -> Self {
        Self {
            cpus: background_cpu_partition().unwrap_or_else(|_| BackgroundCpuPartition {
                schedulable: std::collections::BTreeSet::from([0]),
                background: std::collections::BTreeSet::from([0]),
            }),
            memory_high: background_work_memory_high().unwrap_or(1 << 30),
        }
    }
}

pub fn validate_background_work_control_group(group: &Path) -> Result<BackgroundWorkControl> {
    ensure!(
        group == background_work_control_group(),
        "background-work control group has an unexpected path {}",
        group.display()
    );
    validate_background_work_control_group_at(group)
}

pub fn validate_background_work_control_group_at(group: &Path) -> Result<BackgroundWorkControl> {
    let control = BackgroundWorkControl {
        cpus: background_cpu_partition()?,
        memory_high: background_work_memory_high()?,
    };
    validate_background_work_control_files(group, &control)?;
    Ok(control)
}

pub fn validate_background_work_control_files(
    group: &Path,
    control: &BackgroundWorkControl,
) -> Result<()> {
    let partition = &control.cpus;
    let maximum =
        fs::read_to_string(group.join("cpu.max")).context("read background-work CPU maximum")?;
    let mut fields = maximum.split_ascii_whitespace();
    ensure!(
        fields.next() == Some("max")
            && fields
                .next()
                .and_then(|period| period.parse::<u64>().ok())
                .is_some_and(|period| period > 0)
            && fields.next().is_none(),
        "background-work CPU maximum is invalid or capped: {:?}",
        maximum.trim()
    );
    let idle = fs::read_to_string(group.join("cpu.idle"))
        .context("read background-work idle scheduling policy")?;
    ensure!(
        idle.trim().parse::<u8>().ok() == Some(BACKGROUND_WORK_CPU_IDLE),
        "background-work idle scheduling is {:?}, not {BACKGROUND_WORK_CPU_IDLE}",
        idle.trim()
    );
    let effective = read_cpu_list(
        &group.join("cpuset.cpus.effective"),
        "background-work effective CPU set",
    )?;
    ensure!(
        &effective == partition.background(),
        "background-work effective CPUs are {:?}, not {:?}",
        format_cpu_list(&effective),
        partition.background_cpu_list()
    );
    let io_weight =
        fs::read_to_string(group.join("io.weight")).context("read background-work I/O weight")?;
    ensure!(
        default_io_weight(&io_weight) == Some(BACKGROUND_WORK_IO_WEIGHT),
        "background-work I/O weight is {:?}, not {BACKGROUND_WORK_IO_WEIGHT}",
        io_weight.trim()
    );
    let memory_high = fs::read_to_string(group.join("memory.high"))
        .context("read background-work memory ceiling")?;
    ensure!(
        memory_high.trim().parse::<u64>().ok() == Some(control.memory_high),
        "background-work memory ceiling is {:?}, not {} bytes",
        memory_high.trim(),
        control.memory_high
    );
    ensure!(
        group.join("cgroup.procs").is_file(),
        "background-work cgroup has no process-membership file"
    );
    ensure!(
        group
            .join(BACKGROUND_WORK_ENROLLED_LEAF)
            .join("cgroup.procs")
            .is_file(),
        "background-work cgroup has no {BACKGROUND_WORK_ENROLLED_LEAF:?} child for the processes it enrolls"
    );
    Ok(())
}

/// The weight `io.weight` gives every device it names no weight of its own.
fn default_io_weight(document: &str) -> Option<u16> {
    document.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        if fields.next() != Some("default") {
            return None;
        }
        let weight = fields.next()?.parse::<u16>().ok()?;
        fields.next().is_none().then_some(weight)
    })
}

/// The launch worker, before any helper is started. Keep the window's
/// memory separate from the guardian, agent hosts and their descendants.
/// Both leaves remain in the launch for accounting and whole-tree cleanup.
pub const LAUNCH_WORKERS: &str = "workers";
pub const LAUNCH_FRONTEND: &str = "frontend";
const SHARED: &str = "shared";

fn write_control(path: &Path, value: &str) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .open(path)?
        .write_all(value.as_bytes())
}

/// Older logins have no extra allowance. Never take the broker's share.
fn frontend_allowance(delegated: &Path) -> Result<u64> {
    let low = |group: &Path| -> Result<u64> {
        Ok(fs::read_to_string(group.join("memory.low"))?
            .trim()
            .parse()?)
    };
    let broker = low(&delegated.join("seeddesk-generation"))?;
    ensure!(broker > 0, "this login has no protected broker");
    let available = low(delegated)?.saturating_sub(broker);
    ensure!(
        available > 0,
        "this login has no separate frontend memory allowance"
    );
    Ok(available.min(1 << 30))
}

pub fn prepare_frontend_memory(launch: &crate::spawner::DedicatedLaunchGroup) -> Result<PathBuf> {
    prepare_memory_tree(launch.group(), |group| {
        write_control(&group.join("cgroup.subtree_control"), "+memory")
    })
}

fn prepare_memory_tree(group: &Path, enable: impl Fn(&Path) -> io::Result<()>) -> Result<PathBuf> {
    let applications = group.parent().context("missing applications group")?;
    let delegated = applications.parent().context("missing login group")?;
    let allowance = frontend_allowance(delegated)?;
    // A controller-bearing parent must stay empty. Even ordinary fallback
    // launches must still have somewhere to join if group creation fails.
    fs::create_dir_all(applications.join(SHARED))?;
    enable(applications)?;
    let workers = group.join(LAUNCH_WORKERS);
    let frontend = group.join(LAUNCH_FRONTEND);
    fs::create_dir(&workers)?;
    fs::create_dir(&frontend)?;
    // Enabling the controller here commits us to starting in the leaf,
    // even when an individual floor cannot be applied afterwards.
    enable(group)?;
    for target in [applications, group, &frontend] {
        if let Err(error) = set_soft_floor(target, allowance) {
            tracing::warn!(event = "frontend_memory_protection_unavailable", %error);
            break;
        }
    }
    Ok(workers.join("cgroup.procs"))
}

fn set_soft_floor(group: &Path, allowance: u64) -> Result<()> {
    let path = group.join("memory.low");
    let value = allowance.to_string();
    write_control(&path, &value)?;
    ensure!(
        fs::read_to_string(path)?.trim() == value,
        "kernel did not apply frontend memory protection"
    );
    Ok(())
}

/// A fallback launch is still part of the applications subtree, never
/// entitled to tree-kill custody. Called on the launch worker only.
pub fn shared_launch_destination(procs: &Path) -> Option<PathBuf> {
    let group = procs.parent()?;
    if group.file_name()? != crate::spawner::APPLICATION_CONTROL_GROUP {
        return None;
    }
    let shared = group.join(SHARED).join("cgroup.procs");
    shared.exists().then_some(shared)
}

fn frontend_destination(membership: &str) -> Option<PathBuf> {
    let path = membership
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))?;
    let workers = Path::new("/sys/fs/cgroup").join(path);
    if workers.file_name()? != LAUNCH_WORKERS {
        return None;
    }
    let group =
        crate::spawner::DedicatedLaunchGroup::from_procs(workers.parent()?.join("cgroup.procs"))
            .ok()?;
    Some(group.group().join(LAUNCH_FRONTEND).join("cgroup.procs"))
}

/// Join before allocating fonts, window buffers or the chat catalogue.
/// The guardian stays in the workers leaf across frontend replacements.
pub fn join_frontend_memory_group() -> io::Result<()> {
    if let Some(procs) = frontend_destination(&fs::read_to_string("/proc/self/cgroup")?) {
        write_control(&procs, "0")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_has_its_own_soft_budget_and_stays_inside_the_launch() {
        let root = tempfile::tempdir().unwrap();
        let delegated = root.path().join("seeddesk");
        let broker = delegated.join("seeddesk-generation");
        fs::create_dir_all(&broker).unwrap();
        write_file(broker.join("memory.low"), "4096\n");
        for budget in ["4096", "2048", "max"] {
            write_file(delegated.join("memory.low"), budget);
            assert!(frontend_allowance(&delegated).is_err());
        }
        write_file(delegated.join("memory.low"), "12288\n");
        assert_eq!(frontend_allowance(&delegated).unwrap(), 8192);
        let parent = delegated.join("seeddesk-applications");
        fs::create_dir_all(parent.join("shared")).unwrap();
        let procs = parent.join("cgroup.procs");
        assert!(shared_launch_destination(&procs).is_none());
        write_file(parent.join("shared/cgroup.procs"), "");
        assert_eq!(
            shared_launch_destination(&procs),
            Some(parent.join("shared/cgroup.procs"))
        );
        let group = parent.join("launch-5");
        fs::create_dir(&group).unwrap();
        write_file(parent.join("memory.low"), "0");
        let destination = prepare_memory_tree(&group, |dir| {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    write_file(entry.path().join("memory.low"), "0");
                }
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(destination, group.join("workers/cgroup.procs"));
        for path in [parent.clone(), group.clone(), group.join("frontend")] {
            assert_eq!(fs::read_to_string(path.join("memory.low")).unwrap(), "8192");
        }
        for path in [parent.join("shared"), group.join("workers")] {
            assert_eq!(fs::read_to_string(path.join("memory.low")).unwrap(), "0");
        }
        let launch = "/user.slice/session-1.scope/seeddesk/seeddesk-applications/launch-5";
        assert_eq!(
            frontend_destination(&format!("0::{launch}/workers\n")),
            Some(PathBuf::from(format!(
                "/sys/fs/cgroup{launch}/frontend/cgroup.procs"
            )))
        );
        for tail in ["", "/workers/chat-1", "/workers/../workers", "/frontend"] {
            assert!(frontend_destination(&format!("0::{launch}{tail}\n")).is_none());
        }
    }

    fn partition(schedulable: &[u32], background: &[u32]) -> BackgroundCpuPartition {
        BackgroundCpuPartition {
            schedulable: schedulable.iter().copied().collect(),
            background: background.iter().copied().collect(),
        }
    }

    #[test]
    fn aggregate_group_is_top_level_and_uses_the_idle_class() {
        assert_eq!(
            background_work_control_group(),
            PathBuf::from("/sys/fs/cgroup/seeddesk-background-work.service")
        );
        assert_eq!(
            background_work_enrollment_group(),
            PathBuf::from("/sys/fs/cgroup/seeddesk-background-work.service/work")
        );
        assert_eq!(
            background_work_enrollment_kernel_group(),
            "/seeddesk-background-work.service/work"
        );
        assert_eq!(BACKGROUND_WORK_CPU_IDLE, 1);
    }

    #[test]
    fn background_work_status_round_trips_refuses_symlinks_and_guards_heavy_jobs() {
        let temporary = tempfile::tempdir().unwrap();
        let dir = temporary.path();
        let unavailable = BackgroundWorkUnavailable::new("  missing\tcgroup\nfile  ");
        assert_eq!(unavailable.reason, "missing cgroup file");
        unavailable.validate().unwrap();
        assert!(BackgroundWorkUnavailable {
            reason: String::new()
        }
        .validate()
        .is_err());
        assert!(BackgroundWorkUnavailable {
            reason: "line1\nline2".to_owned()
        }
        .validate()
        .is_err());
        assert!(BackgroundWorkUnavailable {
            reason: "x".repeat(MAX_BACKGROUND_WORK_REASON_CHARS + 1)
        }
        .validate()
        .is_err());

        // Missing status file leaves standalone callers unblocked.
        let missing = dir.join(BACKGROUND_WORK_STATUS_NAME);
        assert_eq!(read_background_work_status_at(&missing).unwrap(), None);
        require_background_work_for_heavy_job_at(Some(&missing), "chat gate").unwrap();

        // Unavailable status publishes mode 0600, blocks heavy jobs with plain language,
        // and overrides any stale environment offer marker.
        let path = write_background_work_status(
            dir,
            &BackgroundWorkState::Unavailable(unavailable.clone()),
        )
        .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let read = read_background_work_status_at(&path).unwrap().unwrap();
        assert!(!read.available);
        assert_eq!(read.reason.as_deref(), Some("missing cgroup file"));
        let err = require_background_work_for_heavy_job_at(Some(&path), "chat gate").unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("background work protection is unavailable"),
            "{msg}"
        );
        assert!(msg.contains("missing cgroup file"), "{msg}");
        assert!(msg.contains("Retry"), "{msg}");
        assert!(!background_work_is_available_with(
            Some(OsStr::new(BACKGROUND_WORK_SOCKET_PATH)),
            Some(&path),
        )
        .unwrap());

        // Recovered available status unblocks heavy jobs and enables enrollment even for
        // processes started without BACKGROUND_WORK_SOCKET_ENV.
        let control = BackgroundWorkControl {
            cpus: partition(&[0, 1, 2, 3], &[2, 3]),
            memory_high: 50_243_567_616,
        };
        write_background_work_status(dir, &BackgroundWorkState::Available(control)).unwrap();
        let read = read_background_work_status_at(&path).unwrap().unwrap();
        assert!(read.available);
        assert_eq!(read.reason, None);
        require_background_work_for_heavy_job_at(Some(&path), "chat gate").unwrap();
        assert!(background_work_is_available_with(None, Some(&path)).unwrap());
        assert!(background_work_is_available_with(
            Some(OsStr::new("/tmp/unexpected")),
            Some(&path),
        )
        .is_err());

        // Corrupted JSON and symlinks fail closed for heavy jobs.
        seeddesk_atomic_file::write(&path, b"{not valid json").unwrap();
        assert!(require_background_work_for_heavy_job_at(Some(&path), "chat gate").is_err());
        let target = dir.join("real.json");
        seeddesk_atomic_file::write(&target, br#"{"schema":1,"available":true}"#).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(require_background_work_for_heavy_job_at(Some(&path), "chat gate").is_err());
    }

    #[track_caller]
    fn write_file(path: impl AsRef<Path>, content: impl AsRef<[u8]>) {
        seeddesk_atomic_file::write(path, content).unwrap();
    }

    #[track_caller]
    fn write_contract(group: &Path) {
        for (name, body) in [
            ("cpu.max", "max 100000\n"),
            ("cpu.idle", "1\n"),
            ("cpuset.cpus.effective", "2-3\n"),
            ("io.weight", "default 10\n"),
            ("memory.high", "50243567616\n"),
            ("cgroup.procs", ""),
        ] {
            write_file(group.join(name), body);
        }
        fs::create_dir_all(group.join("work")).unwrap();
        write_file(group.join("work/cgroup.procs"), "");
    }

    fn contract() -> BackgroundWorkControl {
        BackgroundWorkControl {
            cpus: partition(&[0, 1, 2, 3], &[2, 3]),
            memory_high: 50_243_567_616,
        }
    }

    #[test]
    fn only_the_idle_uncapped_partitioned_cpu_contract_is_accepted() {
        let temporary = tempfile::tempdir().unwrap();
        let group = temporary.path();
        write_contract(group);
        let expected = contract();
        validate_background_work_control_files(group, &expected).unwrap();

        for (file, bad, good) in [
            ("cpu.max", "3200000 100000\n", "max 100000\n"),
            ("cpu.idle", "0\n", "1\n"),
            ("cpuset.cpus.effective", "1-3\n", "2-3\n"),
        ] {
            write_file(group.join(file), bad);
            assert!(validate_background_work_control_files(group, &expected).is_err());
            write_file(group.join(file), good);
        }
    }

    #[test]
    fn only_the_low_io_weight_the_declared_ceiling_and_the_enrollment_child_are_accepted() {
        let temporary = tempfile::tempdir().unwrap();
        let group = temporary.path();
        write_contract(group);
        let expected = contract();

        // Per-device lines follow the default the kernel prints first.
        write_file(group.join("io.weight"), "default 10\n259:4 10\n");
        validate_background_work_control_files(group, &expected).unwrap();
        for weight in ["default 100\n", "10\n", "default ten\n", ""] {
            write_file(group.join("io.weight"), weight);
            assert!(
                validate_background_work_control_files(group, &expected).is_err(),
                "accepted I/O weight {weight:?}"
            );
        }
        fs::remove_file(group.join("io.weight")).unwrap();
        assert!(
            validate_background_work_control_files(group, &expected).is_err(),
            "a host without the io controller has no background I/O weight"
        );
        write_file(group.join("io.weight"), "default 10\n");

        for ceiling in ["max\n", "50243563520\n", "0\n"] {
            write_file(group.join("memory.high"), ceiling);
            assert!(
                validate_background_work_control_files(group, &expected).is_err(),
                "accepted memory ceiling {ceiling:?}"
            );
        }
        write_file(group.join("memory.high"), "50243567616\n");

        fs::remove_dir_all(group.join("work")).unwrap();
        assert!(
            validate_background_work_control_files(group, &expected).is_err(),
            "a group whose holder is not in its enrollment child cannot give jobs children"
        );
    }

    #[test]
    fn the_memory_ceiling_leaves_the_desktop_its_headroom_and_a_small_machine_half() {
        let gib = 1u64 << 30;
        let host = physical_memory_bytes("MemTotal:       65843212 kB\nMemFree: 1 kB\n").unwrap();
        assert_eq!(host, 65_843_212 * 1024);
        let high = background_work_memory_high_for(host);
        assert_eq!(high % MIB, 0, "the kernel keeps the ceiling in whole pages");
        assert!(host - high >= BACKGROUND_WORK_DESKTOP_HEADROOM_BYTES);
        assert!(host - high < BACKGROUND_WORK_DESKTOP_HEADROOM_BYTES + MIB);
        assert_eq!(high, 50_243_567_616);
        // The 3 GiB validation guest keeps half of its memory for the desktop.
        let guest = 3_000_000 * 1024;
        assert_eq!(
            background_work_memory_high_for(guest),
            guest / 2 / MIB * MIB
        );
        assert_eq!(background_work_memory_high_for(64 * gib), 48 * gib);

        for document in [
            "",
            "MemTotal: 0 kB\n",
            "MemTotal: 12 MB\n",
            "MemTotal: many kB\n",
            "MemTotal: 12 kB extra\n",
        ] {
            assert!(
                physical_memory_bytes(document).is_err(),
                "accepted {document:?}"
            );
        }
    }

    fn write_block_device(root: &Path, name: &str, number: &str, request_queue: bool) {
        let device = root.join(name);
        fs::create_dir_all(&device).unwrap();
        seeddesk_atomic_file::write(device.join("dev"), format!("{number}\n")).unwrap();
        if request_queue {
            fs::create_dir_all(device.join("mq/0")).unwrap();
        }
    }

    #[test]
    fn io_cost_control_goes_to_every_nvme_request_queue_and_nothing_else() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        write_block_device(root, "nvme1n1", "259:4", true);
        write_block_device(root, "nvme0n1", "259:2", true);
        // A native multipath head has no queue of its own; its path does.
        write_block_device(root, "nvme2n1", "259:9", false);
        write_block_device(root, "nvme2c2n1", "259:10", true);
        fs::create_dir_all(root.join("nvme2c3n1/mq")).unwrap();
        // A disk the gates never write, and the encrypted mapping above one.
        write_block_device(root, "sda", "8:0", true);
        write_block_device(root, "dm-0", "252:0", false);

        let devices = io_cost_devices_in(root).unwrap();
        assert_eq!(
            devices
                .iter()
                .map(|device| (device.name.as_str(), device.number.as_str()))
                .collect::<Vec<_>>(),
            [
                ("nvme0n1", "259:2"),
                ("nvme1n1", "259:4"),
                ("nvme2c2n1", "259:10")
            ]
        );

        write_block_device(root, "nvme3n1", "259:x", true);
        assert!(io_cost_devices_in(root).is_err());
    }

    #[test]
    fn launch_inspects_effective_settings_without_creating_or_changing_kernel_files() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fs::create_dir_all(root.join("sys/block")).unwrap();
        assert_eq!(host_kernel_settings_warnings_at(root).len(), 2);
        // Hosts with no NVMe queues need no I/O cost controller. The other
        // missing settings are advisory as they were at privileged startup.
        warn_host_kernel_settings_at(root);
        assert!(!root.join("proc").exists());
        fs::create_dir_all(root.join("proc/sys/fs/inotify")).unwrap();
        fs::create_dir_all(root.join("proc/sys/kernel")).unwrap();
        let allowance = root.join("proc/sys/fs/inotify/max_user_instances");
        let delay = root.join("proc/sys/kernel/task_delayacct");
        seeddesk_atomic_file::write(&allowance, "16384\n").unwrap();
        seeddesk_atomic_file::write(&delay, "1\n").unwrap();
        assert!(host_kernel_settings_warnings_at(root).is_empty());
        warn_host_kernel_settings_at(root);
        assert_eq!(fs::read_to_string(&allowance).unwrap(), "16384\n");
        assert_eq!(fs::read_to_string(&delay).unwrap(), "1\n");
        seeddesk_atomic_file::write(&delay, "0\n").unwrap();
        assert_eq!(host_kernel_settings_warnings_at(root).len(), 1);
        assert_eq!(fs::read_to_string(&delay).unwrap(), "0\n");
        write_block_device(&root.join("sys/block"), "nvme0n1", "259:1", true);
        warn_host_kernel_settings_at(root);
        assert!(host_io_cost_warning_at(root).is_some());
        assert!(HOST_KERNEL_SETTINGS_REPAIR.contains("sudo systemctl restart"));
        assert!(!root.join("sys/fs/cgroup/io.cost.qos").exists());
    }

    #[test]
    fn io_cost_control_is_checked_per_drive_as_the_kernel_prints_it() {
        // What the kernel prints once it took the settings: every key, in its
        // own order, with the upper scaling bound this configuration leaves
        // alone.
        let state = "259:2 enable=1 ctrl=user rpct=95.00 rlat=5000 wpct=95.00 wlat=5000 min=100.00 max=10000.00\n\
                     259:4 enable=1 ctrl=auto rpct=0.00 rlat=25000 wpct=0.00 wlat=25000 min=1.00 max=10000.00\n\
                     259:0 enable=1 ctrl=user rpct=95.00 rlat=5000 wpct=95.00 wlat=5000 min=1.00 max=10000.00\n";
        assert!(io_cost_is_configured(state, "259:2"));
        assert!(
            !io_cost_is_configured(state, "259:4"),
            "the kernel's own parameters are not this configuration"
        );
        assert!(
            !io_cost_is_configured(state, "259:0"),
            "a drive the controller may still shrink to 1 % of its model is not this configuration"
        );
        assert!(!io_cost_is_configured(state, "259:40"));
        assert!(!io_cost_is_configured(
            "259:2 enable=0 ctrl=user rpct=95.00 rlat=5000 wpct=95.00 wlat=5000 min=100.00\n",
            "259:2"
        ));

        let temporary = tempfile::tempdir().unwrap();
        let qos = temporary.path().join("io.cost.qos");
        seeddesk_atomic_file::write(&qos, state).unwrap();
        let device = IoCostDevice {
            name: "nvme1n1".to_owned(),
            number: "259:2".to_owned(),
        };
        verify_io_cost_at(&qos, std::slice::from_ref(&device)).unwrap();
        assert_eq!(fs::read_to_string(&qos).unwrap(), state);
        verify_io_cost_at(&temporary.path().join("absent"), &[]).unwrap();
        assert!(verify_io_cost_at(&temporary.path().join("absent"), &[device]).is_err());
    }

    #[test]
    fn the_desktop_user_receives_the_group_with_memory_accounting_and_cpu_control_for_its_children()
    {
        let temporary = tempfile::tempdir().unwrap();
        let group = temporary.path();
        let uid = unsafe { libc::geteuid() };
        seeddesk_atomic_file::write(group.join("cgroup.procs"), "").unwrap();
        seeddesk_atomic_file::write(group.join("cgroup.subtree_control"), "cpu memory\n").unwrap();
        delegate_background_work_group(group, uid).unwrap();

        // A file that ignores the write, unlike the kernel, is never taken
        // for a group whose children have either controller.
        for (enabled, missing) in [
            ("cpu\n", "no memory accounting"),
            ("memory\n", "no CPU control"),
        ] {
            seeddesk_atomic_file::write(group.join("cgroup.subtree_control"), enabled).unwrap();
            let error = delegate_background_work_group(group, uid).unwrap_err();
            assert!(format!("{error:#}").contains(missing), "{error:#}");
        }
        assert!(lists_controller("cpu memory pids\n", "memory"));
        assert!(!lists_controller("cpu memoryx\n", "memory"));
    }

    #[test]
    fn io_accounting_is_offered_to_the_children_only_where_the_group_has_it() {
        let temporary = tempfile::tempdir().unwrap();
        let group = temporary.path();
        let uid = unsafe { libc::geteuid() };
        seeddesk_atomic_file::write(group.join("cgroup.procs"), "").unwrap();

        seeddesk_atomic_file::write(group.join("cgroup.subtree_control"), "memory io\n").unwrap();
        assert!(enable_io_accounting(group));

        // The group has no `io` controller: the children cannot have it, no
        // write is attempted, and delegation still succeeds.
        seeddesk_atomic_file::write(group.join("cgroup.controllers"), "cpu memory\n").unwrap();
        seeddesk_atomic_file::write(group.join("cgroup.subtree_control"), "cpu memory\n").unwrap();
        assert!(!enable_io_accounting(group));
        delegate_background_work_group(group, uid).unwrap();
        assert_eq!(
            fs::read_to_string(group.join("cgroup.subtree_control")).unwrap(),
            "cpu memory\n"
        );

        // Read-back rejects ignored writes without failing delegation (counters are
        // observation-only); leading blanks absorb "+io" in a plain test file without erasing "cpu
        // memory".
        seeddesk_atomic_file::write(group.join("cgroup.controllers"), "cpu io memory\n").unwrap();
        seeddesk_atomic_file::write(group.join("cgroup.subtree_control"), "    cpu memory\n")
            .unwrap();
        assert!(!enable_io_accounting(group));
        delegate_background_work_group(group, uid).unwrap();
    }

    #[test]
    fn cpu_lists_round_trip_in_kernel_format() {
        let cpus = parse_cpu_list("0-3,8,10-12\n").unwrap();
        assert_eq!(format_cpu_list(&cpus), "0-3,8,10-12");
        for invalid in ["", "3-1", "1-2-3", "one", "1,,2"] {
            assert!(parse_cpu_list(invalid).is_err(), "accepted {invalid:?}");
        }
    }

    #[track_caller]
    fn write_cpu_topology(
        root: &Path,
        cpu: u32,
        siblings: &str,
        cache_cpus: &str,
        cache_size: &str,
    ) {
        let cpu = root.join(format!("cpu{cpu}"));
        fs::create_dir_all(cpu.join("topology")).unwrap();
        write_file(cpu.join("topology/thread_siblings_list"), siblings);
        let cache = cpu.join("cache/index3");
        fs::create_dir_all(&cache).unwrap();
        write_file(cache.join("type"), "Unified\n");
        write_file(cache.join("level"), "3\n");
        write_file(cache.join("size"), format!("{cache_size}\n"));
        write_file(cache.join("shared_cpu_list"), format!("{cache_cpus}\n"));
    }

    fn sibling_pair(cpu: u32, sibling: u32) -> String {
        format!("{},{}", cpu.min(sibling), cpu.max(sibling))
    }

    #[track_caller]
    fn partition_for(
        effective_cpus: &str,
        count: u32,
        describe: impl Fn(u32) -> (String, String, &'static str),
    ) -> BackgroundCpuPartition {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("cpu");
        let effective = temporary.path().join("effective");
        write_file(&effective, effective_cpus);
        for cpu in 0..count {
            let (siblings, cache_cpus, cache_size) = describe(cpu);
            write_cpu_topology(&root, cpu, &siblings, &cache_cpus, cache_size);
        }
        background_cpu_partition_from(&root, &effective).unwrap()
    }

    #[test]
    fn the_reserve_is_drawn_from_the_largest_cache_domain() {
        let result = partition_for("0-7\n", 8, |cpu| {
            let sibling = if cpu < 4 { cpu + 4 } else { cpu - 4 };
            let (cache_cpus, cache_size) = if cpu % 4 < 2 {
                ("0-1,4-5", "96M")
            } else {
                ("2-3,6-7", "32M")
            };
            (sibling_pair(cpu, sibling), cache_cpus.into(), cache_size)
        });
        assert_eq!(result.foreground_cpu_list(), "0,4");
        assert_eq!(result.background_cpu_list(), "1-3,5-7");
        assert!(result.has_foreground_reserve());
    }

    /// A two-cache-domain desktop host keeps three quarters of its physical
    /// cores building. Reserving a whole domain here would have cost half of
    /// the machine's build capacity permanently.
    #[test]
    fn a_sixteen_core_two_domain_host_reserves_only_four_cores() {
        let result = partition_for("0-31\n", 32, |cpu| {
            let (cache_cpus, cache_size) = if cpu / 2 < 8 {
                ("0-15", "65536K")
            } else {
                ("16-31", "32768K")
            };
            (sibling_pair(cpu, cpu ^ 1), cache_cpus.into(), cache_size)
        });
        assert_eq!(result.foreground_cpu_list(), "0-7");
        assert_eq!(result.background_cpu_list(), "8-31");
    }

    #[test]
    fn a_reserve_wider_than_every_cache_domain_spans_them() {
        let result = partition_for("0-7\n", 8, |cpu| (cpu.to_string(), cpu.to_string(), "8M"));
        assert_eq!(result.foreground_cpu_list(), "0-1");
        assert_eq!(result.background_cpu_list(), "2-7");
    }

    #[test]
    fn one_shared_cache_reserves_one_quarter_of_complete_cores() {
        let result = partition_for("0-7\n", 8, |cpu| {
            let sibling = if cpu < 4 { cpu + 4 } else { cpu - 4 };
            (sibling_pair(cpu, sibling), "0-7".into(), "32M")
        });
        assert_eq!(result.foreground_cpu_list(), "0,4");
        assert_eq!(result.background_cpu_list(), "1-3,5-7");
    }

    #[test]
    fn a_single_core_relies_on_idle_scheduling_without_an_empty_partition() {
        let result = partition_for("0-1\n", 2, |_| ("0-1".into(), "0-1".into(), "32M"));
        assert_eq!(result.foreground_cpu_list(), "");
        assert_eq!(result.background_cpu_list(), "0-1");
        assert!(!result.has_foreground_reserve());
    }
}

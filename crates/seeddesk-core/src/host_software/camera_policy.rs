//! The host's denied managed-client class. This is capability validation, not
//! camera selection, consent or permission policy. See the adapter contract.
use super::owner_matches;
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[path = "camera_server_policy.rs"]
mod server;
pub use server::verify_server_runtime;

/// Content-free refusal stage attached to host guard errors. Callers may log
/// this vocabulary, never the error chain's paths or inspected host contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardStage {
    Process,
    Executable,
    Root,
    Arguments,
    Environment,
    SearchHistory,
    Version,
    Configuration,
    Modules,
    Identity,
}
impl GuardStage {
    pub fn code(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::Executable => "executable",
            Self::Root => "root",
            Self::Arguments => "arguments",
            Self::Environment => "environment",
            Self::SearchHistory => "search_history",
            Self::Version => "version",
            Self::Configuration => "configuration",
            Self::Modules => "modules",
            Self::Identity => "identity",
        }
    }
}
impl std::fmt::Display for GuardStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

/// Fixed search-root roles, never the inspected path or environment value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchRootFamily {
    Unclassified,
    UserConfig,
    UserData,
    ConfigDirs,
    DataDirs,
    FixedXdg,
    FixedLocalShare,
    FixedLocalConfig,
    /// PipeWire's own per-user configuration root, beside WirePlumber's.
    ServerUserConfig,
}
impl SearchRootFamily {
    fn code(self) -> &'static str {
        match self {
            Self::Unclassified => "unclassified",
            Self::UserConfig => "user_config",
            Self::UserData => "user_data",
            Self::ConfigDirs => "config_dirs",
            Self::DataDirs => "data_dirs",
            Self::FixedXdg => "fixed_xdg",
            Self::FixedLocalShare => "fixed_local_share",
            Self::FixedLocalConfig => "fixed_local_config",
            Self::ServerUserConfig => "server_user_config",
        }
    }

    /// Roots inside the account's own configuration and data homes. Only these
    /// receive an empty placeholder after an unrelated parent change; system
    /// and environment-listed roots belong to their packages and stay as found.
    fn account_owned(self) -> bool {
        matches!(
            self,
            Self::UserConfig | Self::UserData | Self::ServerUserConfig
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchHistoryCheck {
    SearchStat,
    OverridePresent,
    AncestorStat,
    EntryTime,
    TargetStat,
    TargetTime,
    StartupHistory,
    NoAncestor,
}
impl SearchHistoryCheck {
    fn code(self) -> &'static str {
        match self {
            Self::SearchStat => "search_stat",
            Self::OverridePresent => "override_present",
            Self::AncestorStat => "ancestor_stat",
            Self::EntryTime => "entry_time",
            Self::TargetStat => "target_stat",
            Self::TargetTime => "target_time",
            Self::StartupHistory => "startup_history",
            Self::NoAncestor => "no_ancestor",
        }
    }
}

/// Safe error context for a refused search-root check. None means the fact was
/// not obtained. These observations never substitute for a successful guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchHistoryReceipt {
    pub family: SearchRootFamily,
    pub check: SearchHistoryCheck,
    pub entry_before_start: Option<bool>,
    pub target_before_start: Option<bool>,
    /// Whether an empty placeholder now marks the absent root for the next media session start;
    /// None means no placeholder was offered (not account-owned or failed before checking parent
    /// times).
    pub placeholder_prepared: Option<bool>,
}
impl std::fmt::Display for SearchHistoryReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn comparison(value: Option<bool>) -> &'static str {
            match value {
                Some(true) => "true",
                Some(false) => "false",
                None => "unavailable",
            }
        }
        write!(
            f,
            "search_family={} search_check={} entry_before_start={} target_before_start={}",
            self.family.code(),
            self.check.code(),
            comparison(self.entry_before_start),
            comparison(self.target_before_start)
        )?;
        if let Some(prepared) = self.placeholder_prepared {
            write!(f, " placeholder_prepared={prepared}")?;
        }
        Ok(())
    }
}

/// Marks a refusal cleared only by a new login (process predates policy or search dir changed since
/// startup with no override now); diagnostic-only, never relaxes the guard, and omitted for
/// overrides or unsupported versions/launches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NewLoginNeeded;
impl std::fmt::Display for NewLoginNeeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a new login session is needed")
    }
}

pub const MANAGED_ACCESS: &str = "seeddesk-camera-managed";
pub const POLICY_ACK_KEY: &str = "pipewire.access.seeddesk.camera-policy";
pub const POLICY_ACK_VALUE: &str = "1";
const EXECUTABLE: &str = "/usr/bin/wireplumber";
const PROBE: crate::clock::Watchdog = crate::clock::Watchdog::named("camera.host_policy_probe");
const LEGACY_PATH: &str = "/etc/wireplumber/main.lua.d/89-seeddesk-managed-client.lua";
const PROFILE_PATH: &str = "/etc/wireplumber/wireplumber.conf.d/90-seeddesk-managed-client.conf";
const SCRIPT_PATH: &str = "/usr/share/wireplumber/scripts/seeddesk-managed-client.lua";
const LEGACY: &[u8] = include_bytes!("media_access/89-seeddesk-managed-client.lua");
const PROFILE: &[u8] = include_bytes!("media_access/90-seeddesk-managed-client.conf");
const SCRIPT: &[u8] = include_bytes!("media_access/seeddesk-managed-client.lua");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedCameraPolicy {
    Legacy,
    Profile,
    ProfilePermissionManager,
}

impl ManagedCameraPolicy {
    pub fn from_version_output(output: &str) -> Result<Self> {
        let value = output
            .lines()
            .find_map(|line| line.trim().strip_prefix("Compiled with libwireplumber "))
            .context("WirePlumber did not report its compiled version")?;
        let release = value.split('-').next().unwrap_or_default();
        let numbers = release
            .split('.')
            .map(str::parse::<u32>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        match numbers.as_slice() {
            [0, 4, 17] => Ok(Self::Legacy),
            [0, 5, 5] => Ok(Self::Profile),
            [0, 5, 18] | [0, 5, 19] => Ok(Self::ProfilePermissionManager),
            _ => bail!("Camera needs a supported WirePlumber 0.4 or 0.5 policy"),
        }
    }
}

/// Checks installed policy and backend without requiring a camera or a running
/// session. Missing policy leaves Camera unavailable, not the desktop itself.
pub fn verify_installation(version_output: &str) -> Result<ManagedCameraPolicy> {
    let policy = ManagedCameraPolicy::from_version_output(version_output)?;
    verify_at(Path::new("/"), 0, policy)?;
    Ok(policy)
}

/// The PID must come from PipeWire's authenticated client information. Native
/// code also fences the same client serial at handoff and revokes on its loss.
/// This never grants permissions or restarts a host service.
pub fn verify_runtime(pid: u32) -> Result<ManagedCameraPolicy> {
    let mut stage = GuardStage::Process;
    verify_runtime_inner(pid, &mut stage).with_context(|| stage)
}

fn verify_runtime_inner(pid: u32, stage: &mut GuardStage) -> Result<ManagedCameraPolicy> {
    ensure!(
        pid > 0,
        "Camera could not identify its media session manager"
    );
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let before = fs::read_to_string(proc.join("stat"))?;
    let started = process_started(&before, &fs::read_to_string("/proc/stat")?, unsafe {
        libc::sysconf(libc::_SC_CLK_TCK)
    })?;
    *stage = GuardStage::Executable;
    crate::system_executables::verify_stable_system_executable(
        Path::new(EXECUTABLE),
        "Camera media session manager",
    )?;
    let installed = fs::metadata(EXECUTABLE)?;
    let running = fs::metadata(proc.join("exe"))?;
    ensure!(
        same_object(&installed, &running),
        "Camera needs the installed media session manager to be restarted"
    );
    *stage = GuardStage::Root;
    ensure!(
        same_object(&fs::metadata("/")?, &fs::metadata(proc.join("root"))?),
        "Camera cannot verify a media session manager in another filesystem"
    );
    *stage = GuardStage::Arguments;
    validate_arguments(&bounded_read(&proc.join("cmdline"), 8192)?)?;
    *stage = GuardStage::Environment;
    let environment = bounded_read(&proc.join("environ"), 65536)?;
    let homes = classified_environment(&environment)?;
    // A refusal a new login clears waits for the remaining checks, so a real
    // unavailability found later is the one reported. It still refuses.
    let mut new_login = NewLoginRefusal::default();
    // A mutable search root could have loaded a different script before these
    // checks. Refuse such roots entirely, even when now empty of policy code.
    *stage = GuardStage::SearchHistory;
    let runtime_root = proc.join("root");
    for (family, path) in homes {
        new_login.defer(
            *stage,
            no_overrides_with_history(&runtime_root.join(path.strip_prefix("/")?), started, family),
        )?;
    }
    for (family, path) in [
        (SearchRootFamily::FixedXdg, "/etc/xdg/wireplumber"),
        (
            SearchRootFamily::FixedLocalShare,
            "/usr/local/share/wireplumber",
        ),
        (
            SearchRootFamily::FixedLocalConfig,
            "/usr/local/etc/wireplumber",
        ),
    ] {
        new_login.defer(
            *stage,
            no_overrides_with_history(
                &runtime_root.join(path.trim_start_matches('/')),
                started,
                family,
            ),
        )?;
    }
    *stage = GuardStage::Version;
    let policy = ManagedCameraPolicy::from_version_output(&version_probe()?)?;
    *stage = GuardStage::Configuration;
    let newest = verify_at(&runtime_root, 0, policy)?;
    new_login.defer(
        *stage,
        changed_before_start(
            newest,
            started,
            "Camera policy changed after the media session manager started; start a new login session",
        ),
    )?;
    *stage = GuardStage::Identity;
    let after = fs::read_to_string(proc.join("stat"))?;
    ensure!(
        start_ticks(&before)? == start_ticks(&after)?,
        "Camera media session manager changed during inspection"
    );
    ensure!(
        same_object(&installed, &fs::metadata(proc.join("exe"))?),
        "Camera media session manager changed during inspection"
    );
    new_login.finish(stage)?;
    Ok(policy)
}

/// Holds the first NewLoginNeeded refusal while remaining checks run so any unmarked refusal
/// returns immediately with precedence; returns the held refusal at the end with its stage, never
/// letting anything pass.
#[derive(Default)]
struct NewLoginRefusal(Option<(GuardStage, anyhow::Error)>);
impl NewLoginRefusal {
    fn defer(&mut self, stage: GuardStage, result: Result<()>) -> Result<()> {
        match result {
            Err(error) if error.downcast_ref::<NewLoginNeeded>().is_some() => {
                if self.0.is_none() {
                    self.0 = Some((stage, error));
                }
                Ok(())
            }
            other => other,
        }
    }
    fn finish(self, stage: &mut GuardStage) -> Result<()> {
        match self.0 {
            None => Ok(()),
            Some((at, error)) => {
                *stage = at;
                Err(error)
            }
        }
    }
}

/// Refuses a protected input that changed after the process started. The
/// installed bytes were already verified, so the next start loads them.
fn changed_before_start(
    changed: SystemTime,
    started: SystemTime,
    refusal: &'static str,
) -> Result<()> {
    if changed < started {
        Ok(())
    } else {
        Err(anyhow::anyhow!(refusal).context(NewLoginNeeded))
    }
}

fn same_object(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn bounded_read(path: &Path, maximum: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(maximum + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= maximum,
        "Camera host-policy inspection exceeded its limit"
    );
    Ok(bytes)
}

fn version_probe() -> Result<String> {
    version_probe_for(EXECUTABLE)
}

fn version_probe_for(executable: &str) -> Result<String> {
    struct ProbeChild(Child);
    impl Drop for ProbeChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = ProbeChild(
        Command::new(executable)
            .arg("--version")
            .env_clear()
            .env("LANG", "C.UTF-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let status = seeddesk_wait::child_exit(&mut child.0, &PROBE.within(Duration::from_secs(5)))?
        .context("Camera media session manager version check did not finish")?;
    ensure!(
        status.success(),
        "Camera media session manager could not report its version"
    );
    let mut output = Vec::new();
    child
        .0
        .stdout
        .take()
        .context("Camera version check has no output")?
        .take(4097)
        .read_to_end(&mut output)?;
    ensure!(
        output.len() <= 4096,
        "Camera media session manager version output exceeded its limit"
    );
    Ok(String::from_utf8(output)?)
}

fn verify_at(root: &Path, owner: u32, policy: ManagedCameraPolicy) -> Result<SystemTime> {
    let mut newest = UNIX_EPOCH;
    for (path, expected) in [
        (LEGACY_PATH, LEGACY),
        (PROFILE_PATH, PROFILE),
        (SCRIPT_PATH, SCRIPT),
    ] {
        let (bytes, modified) = protected_file(root, path, owner)?;
        ensure!(bytes == expected, "Camera's installed managed-client policy {} is missing or changed; run the normal SeedDesk host setup", path);
        newest = newest.max(modified);
    }
    let vendor = root.join("usr/share/wireplumber");
    let mut files = BTreeMap::new();
    read_tree(root, &vendor, &vendor, owner, &mut files, &mut newest)?;
    for (path, bytes) in &files {
        if path == Path::new("scripts/seeddesk-managed-client.lua") {
            continue;
        }
        if path.to_string_lossy().starts_with("scripts/access/")
            || path.to_string_lossy().starts_with("scripts/client/")
        {
            // Refuse unknown access writers; unrelated vendor scripts are ignored.
            if !known_access_script(path, bytes) {
                bail!("Camera cannot verify host access policy {}", path.display());
            }
        }
    }
    verify_signatures(policy, &files)?;
    for (path, bytes) in &files {
        if path
            .parent()
            .is_some_and(|parent| parent.to_string_lossy().ends_with(".lua.d"))
        {
            ensure!(
                policy == ManagedCameraPolicy::Legacy
                    && LEGACY_FRAGMENTS
                        .iter()
                        .any(|(name, hash)| Path::new(name) == path && *hash == digest(bytes)),
                "Camera cannot verify custom media configuration {}",
                path.display()
            );
        }
        if path.parent() == Some(Path::new("wireplumber.conf.d")) {
            ensure!(
                policy != ManagedCameraPolicy::Legacy && benign_fragment(bytes),
                "Camera cannot verify vendor media policy {}",
                path.display()
            );
        }
    }
    for path in files.keys() {
        newest = newest.max(fs::metadata(vendor.join(path))?.modified()?);
    }
    let administrator = root.join("etc/wireplumber");
    let mut overrides = BTreeMap::new();
    read_tree(
        root,
        &administrator,
        &administrator,
        owner,
        &mut overrides,
        &mut newest,
    )?;
    for (path, bytes) in overrides {
        if path == Path::new("main.lua.d/89-seeddesk-managed-client.lua")
            || path == Path::new("wireplumber.conf.d/90-seeddesk-managed-client.conf")
        {
            continue;
        }
        ensure!(policy != ManagedCameraPolicy::Legacy && path.parent() == Some(Path::new("wireplumber.conf.d")) && path.extension().is_some_and(|x| x == "conf") && benign_fragment(&bytes),
            "Camera cannot verify custom media access policy {}; existing audio configuration is retained", path.display());
        newest = newest.max(fs::metadata(administrator.join(path))?.modified()?);
    }
    let backend = [
        "usr/lib/x86_64-linux-gnu/spa-0.2/v4l2/libspa-v4l2.so",
        "usr/lib/spa-0.2/v4l2/libspa-v4l2.so",
        "usr/lib64/spa-0.2/v4l2/libspa-v4l2.so",
    ]
    .iter()
    .find(|p| root.join(p).exists())
    .context("Camera cannot verify the standard V4L2 backend in its supported library locations")?;
    protected_file(root, backend, owner)?;
    Ok(newest)
}

fn protected_file(root: &Path, path: &str, owner: u32) -> Result<(Vec<u8>, SystemTime)> {
    let path = root.join(path.trim_start_matches('/'));
    protect_parents(root, &path, owner)?;
    let metadata = fs::symlink_metadata(&path)
        .with_context(|| format!("Camera host artifact {} is unavailable", path.display()))?;
    ensure!(
        metadata.is_file() && owner_matches(metadata.uid(), owner) && metadata.mode() & 0o022 == 0,
        "Camera host artifact {} is not a protected regular file",
        path.display()
    );
    Ok((
        bounded_read(&path, 16 * 1024 * 1024)?,
        last_changed(&metadata)?,
    ))
}

fn protect_parents(root: &Path, path: &Path, owner: u32) -> Result<()> {
    ensure!(
        path.starts_with(root),
        "Camera host artifact escaped its runtime root"
    );
    // root is either /, a fixture, or the authenticated kernel /proc/PID/root
    // view; only that anchor may be a link. Descendants must be regular dirs.
    let anchor = fs::metadata(root)?;
    ensure!(
        anchor.is_dir() && owner_matches(anchor.uid(), owner) && anchor.mode() & 0o022 == 0,
        "Camera runtime root is not protected"
    );
    for parent in path.ancestors().skip(1).take_while(|p| *p != root) {
        let metadata = fs::symlink_metadata(parent)?;
        ensure!(
            metadata.is_dir()
                && owner_matches(metadata.uid(), owner)
                && metadata.mode() & 0o022 == 0,
            "Camera policy directory is not protected"
        );
    }
    Ok(())
}

fn read_tree(
    root: &Path,
    base: &Path,
    path: &Path,
    owner: u32,
    files: &mut BTreeMap<PathBuf, Vec<u8>>,
    newest: &mut SystemTime,
) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Err(e) if path == base && e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        value => value?,
    };
    protect_parents(root, path, owner)?;
    ensure!(
        owner_matches(metadata.uid(), owner)
            && metadata.mode() & 0o022 == 0
            && (metadata.is_file() || metadata.is_dir()),
        "Camera policy tree contains an unprotected object"
    );
    *newest = (*newest).max(last_changed(&metadata)?);
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            read_tree(root, base, &entry?.path(), owner, files, newest)?;
        }
    } else {
        let retained: usize = files.values().map(Vec::len).sum();
        ensure!(
            files.len() < 4096 && metadata.len() <= (16 * 1024 * 1024 - retained) as u64,
            "Camera host-policy tree exceeded its inspection limit"
        );
        files.insert(
            path.strip_prefix(base)?.to_owned(),
            bounded_read(path, (16 * 1024 * 1024 - retained) as u64)?,
        );
    }
    Ok(())
}

fn last_changed(metadata: &fs::Metadata) -> Result<SystemTime> {
    // Use ctime rather than mtime because native packages may preserve old archive mtimes.
    ensure!(
        metadata.ctime() >= 0 && metadata.ctime_nsec() >= 0,
        "Camera host artifact time is invalid"
    );
    Ok(metadata
        .modified()?
        .max(UNIX_EPOCH + Duration::new(metadata.ctime() as u64, metadata.ctime_nsec() as u32)))
}

fn no_overrides(path: &Path, started: SystemTime) -> Result<()> {
    no_overrides_with_history(path, started, SearchRootFamily::Unclassified)
}

fn no_overrides_with_history(
    path: &Path,
    started: SystemTime,
    family: SearchRootFamily,
) -> Result<()> {
    let mut receipt = SearchHistoryReceipt {
        family,
        check: SearchHistoryCheck::SearchStat,
        entry_before_start: None,
        target_before_start: None,
        placeholder_prepared: None,
    };
    no_overrides_inner(path, started, &mut receipt).with_context(|| receipt)
}

fn no_overrides_inner(
    path: &Path,
    started: SystemTime,
    receipt: &mut SearchHistoryReceipt,
) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Absence alone cannot prove startup state because a deleted dir leaves changes on its
            // surviving parent; since unrelated entries also touch the parent, refused
            // account-owned roots get an empty placeholder so future starts check the root itself.
            for parent in path.ancestors().skip(1) {
                receipt.check = SearchHistoryCheck::AncestorStat;
                match fs::symlink_metadata(parent) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e.into()),
                    Ok(metadata) => {
                        receipt.check = SearchHistoryCheck::EntryTime;
                        let entry_changed = last_changed(&metadata)?;
                        receipt.entry_before_start = Some(entry_changed < started);
                        receipt.check = SearchHistoryCheck::TargetStat;
                        let target = fs::metadata(parent)?;
                        receipt.check = SearchHistoryCheck::TargetTime;
                        let target_changed = last_changed(&target)?;
                        receipt.target_before_start = Some(target_changed < started);
                        receipt.check = SearchHistoryCheck::StartupHistory;
                        let history =
                            verify_absent_search_history(entry_changed, target_changed, started);
                        if history.is_err() && receipt.family.account_owned() {
                            receipt.placeholder_prepared =
                                Some(prepare_placeholder(path, parent, &target));
                        }
                        // Absent now, so the next start loads nothing from
                        // here. An account root needs its placeholder for that
                        // start to be verifiable whatever its busy parent does.
                        return match receipt.placeholder_prepared {
                            Some(false) => history,
                            _ => history.context(NewLoginNeeded),
                        };
                    }
                }
            }
            receipt.check = SearchHistoryCheck::NoAncestor;
            bail!("Camera could not verify its media configuration search directory")
        }
        Err(e) => Err(e.into()),
        Ok(metadata) => {
            receipt.check = SearchHistoryCheck::OverridePresent;
            // An empty dir unchanged since startup (e.g. Fedora's empty
            // /usr/share/pipewire/pipewire.conf.d) supplied nothing; if changed since startup, an
            // entry may have been loaded and later removed.
            if metadata.is_dir() {
                let entry_before_start = last_changed(&metadata)? < started;
                receipt.entry_before_start = Some(entry_before_start);
                if fs::read_dir(path)?.next().is_none() {
                    if entry_before_start {
                        return Ok(());
                    }
                    // Empty now but changed since: a placeholder made after
                    // the start, or an override removed. The next start
                    // finds it empty and unchanged.
                    return Err(anyhow::anyhow!(
                        "Camera cannot verify the media policy loaded at startup after a configuration directory changed; start a new login session"
                    )
                    .context(NewLoginNeeded));
                }
            }
            bail!("Camera cannot verify the custom media policy search directory {}; existing audio is retained", path.display())
        }
    }
}

/// Creates the absent root as an empty private dir under its nearest account-owned ancestor; called
/// only on refusal (so it postdates the running process and cannot pass now), and any failure
/// leaves the refusal unchanged.
fn prepare_placeholder(path: &Path, surviving: &Path, surviving_target: &fs::Metadata) -> bool {
    use std::os::unix::fs::DirBuilderExt;
    if !surviving_target.is_dir() || surviving_target.uid() != unsafe { libc::geteuid() } {
        return false;
    }
    let mut missing = path
        .ancestors()
        .take_while(|ancestor| *ancestor != surviving)
        .collect::<Vec<_>>();
    missing.reverse();
    for directory in missing {
        match fs::DirBuilder::new().mode(0o700).create(directory) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(_) => return false,
        }
    }
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn verify_absent_search_history(
    entry_changed: SystemTime,
    target_changed: SystemTime,
    started: SystemTime,
) -> Result<()> {
    ensure!(entry_changed < started && target_changed < started,
        "Camera cannot verify the media policy loaded at startup after a configuration directory changed; start a new login session");
    Ok(())
}

fn start_ticks(stat: &str) -> Result<u64> {
    stat.rsplit_once(')')
        .context("Camera could not inspect media process identity")?
        .1
        .split_whitespace()
        .nth(19)
        .context("Camera could not inspect media process start")?
        .parse()
        .map_err(Into::into)
}

fn process_started(stat: &str, kernel_stat: &str, ticks_per_second: i64) -> Result<SystemTime> {
    ensure!(
        ticks_per_second > 0,
        "Camera could not inspect the host clock"
    );
    let boot: u64 = kernel_stat
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .context("Camera could not inspect the host boot")?
        .parse()?;
    // /proc/stat btime is floored to whole seconds; keep lower bound so new policies do not appear
    // older than process.
    Ok(UNIX_EPOCH
        + Duration::from_secs(boot)
        + Duration::from_secs_f64(start_ticks(stat)? as f64 / ticks_per_second as f64))
}

fn validate_arguments(bytes: &[u8]) -> Result<()> {
    let args = bytes
        .split(|b| *b == 0)
        .filter(|b| !b.is_empty())
        .map(std::str::from_utf8)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(
        !args.is_empty(),
        "Camera could not inspect the media session manager command"
    );
    // Other profiles may omit the rule/script. Named default configuration and
    // main are equivalent to their omitted defaults; no caller-selected files.
    let mut iter = args.into_iter().skip(1);
    while let Some(arg) = iter.next() {
        match arg {
            "--profile" | "-p" => ensure!(
                iter.next() == Some("main"),
                "Camera needs the main media session profile"
            ),
            "--config-file" | "-c" => ensure!(
                iter.next() == Some("wireplumber.conf"),
                "Camera needs the standard media session configuration"
            ),
            "--profile=main" | "--config-file=wireplumber.conf" => (),
            _ => bail!("Camera cannot verify a custom media session manager launch"),
        }
    }
    Ok(())
}

fn validate_environment(bytes: &[u8]) -> Result<Vec<PathBuf>> {
    Ok(classified_environment(bytes)?
        .into_iter()
        .map(|(_, path)| path)
        .collect())
}

fn classified_environment(bytes: &[u8]) -> Result<Vec<(SearchRootFamily, PathBuf)>> {
    let mut environment = BTreeMap::new();
    for pair in bytes.split(|b| *b == 0).filter(|b| !b.is_empty()) {
        let pair = std::str::from_utf8(pair)?;
        let (key, value) = pair
            .split_once('=')
            .context("Camera could not inspect the media process environment")?;
        ensure!(
            !environment.contains_key(key),
            "Camera cannot verify duplicate media environment values"
        );
        ensure!(
            !(key.starts_with("WIREPLUMBER_")
                || key.starts_with("LD_")
                || key.starts_with("LUA_")
                || key == "GI_TYPELIB_PATH"
                || key == "SPA_PLUGIN_DIR"
                || key == "PIPEWIRE_MODULE_DIR"
                || key == "PIPEWIRE_CONFIG_DIR"
                || key == "PIPEWIRE_CONFIG_NAME"),
            "Camera cannot verify a custom media runtime search path"
        );
        environment.insert(key, value);
    }
    let home = environment
        .get("HOME")
        .context("Camera could not inspect the media session manager home")?;
    ensure!(
        Path::new(home).is_absolute(),
        "Camera media session manager home is invalid"
    );
    let config = environment
        .get("XDG_CONFIG_HOME")
        .map(|value| PathBuf::from(*value))
        .unwrap_or_else(|| Path::new(home).join(".config"));
    let data = environment
        .get("XDG_DATA_HOME")
        .map(|value| PathBuf::from(*value))
        .unwrap_or_else(|| Path::new(home).join(".local/share"));
    ensure!(
        config.is_absolute() && data.is_absolute(),
        "Camera media runtime directories are invalid"
    );
    let mut roots = vec![
        (SearchRootFamily::UserConfig, config.join("wireplumber")),
        (SearchRootFamily::UserData, data.join("wireplumber")),
    ];
    for (key, fallback, family) in [
        ("XDG_CONFIG_DIRS", "/etc/xdg", SearchRootFamily::ConfigDirs),
        (
            "XDG_DATA_DIRS",
            "/usr/local/share:/usr/share",
            SearchRootFamily::DataDirs,
        ),
    ] {
        for directory in environment.get(key).copied().unwrap_or(fallback).split(':') {
            let directory = Path::new(directory);
            ensure!(
                directory.is_absolute()
                    && directory.components().all(|part| matches!(
                        part,
                        std::path::Component::RootDir | std::path::Component::Normal(_)
                    )),
                "Camera cannot verify custom media runtime directories"
            );
            let candidate = directory.join("wireplumber");
            if candidate != Path::new("/usr/share/wireplumber") {
                roots.push((family, candidate));
            }
        }
    }
    Ok(roots)
}

// Deliberately narrower than SPA JSON (unsupported fragments disable Camera); consumes
// strings/comments before delimiters so escaped names or hidden top-level assignments cannot
// smuggle policy/component/profile overrides.
fn benign_fragment(bytes: &[u8]) -> bool {
    fn skip(bytes: &[u8], i: &mut usize) {
        loop {
            while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
                *i += 1;
            }
            if bytes.get(*i) != Some(&b'#') {
                break;
            }
            while *i < bytes.len() && bytes[*i] != b'\n' {
                *i += 1;
            }
        }
    }
    let mut i = 0;
    while i < bytes.len() {
        skip(bytes, &mut i);
        if i == bytes.len() {
            break;
        }
        let begin = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || b"._-".contains(&bytes[i])) {
            i += 1;
        }
        if ![
            b"monitor.alsa.rules".as_slice(),
            b"monitor.bluez.rules",
            b"monitor.v4l2.rules",
            b"monitor.libcamera.rules",
            b"wireplumber.settings",
        ]
        .contains(&&bytes[begin..i])
        {
            return false;
        }
        skip(bytes, &mut i);
        if bytes.get(i) != Some(&b'=') {
            return false;
        }
        i += 1;
        skip(bytes, &mut i);
        let mut stack = Vec::new();
        match bytes.get(i) {
            Some(b'{') => stack.push(b'}'),
            Some(b'[') => stack.push(b']'),
            _ => return false,
        }
        i += 1;
        while !stack.is_empty() {
            skip(bytes, &mut i);
            let Some(&b) = bytes.get(i) else {
                return false;
            };
            i += 1;
            match b {
                b'"' => loop {
                    let Some(&b) = bytes.get(i) else {
                        return false;
                    };
                    i += 1;
                    if b == b'"' {
                        break;
                    }
                    if b == b'\\' {
                        if i == bytes.len() {
                            return false;
                        }
                        i += 1;
                    }
                },
                b'{' => stack.push(b'}'),
                b'[' => stack.push(b']'),
                b'}' | b']' if stack.pop() != Some(b) => return false,
                _ => (),
            }
        }
    }
    true
}

// Fingerprints name reviewed upstream access-policy contracts, not third-party
// code copies. Ubuntu's MIT Snap integration adds only revocations. New policy
// writers/configuration layouts need review before Camera acknowledges them.
fn digest(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}
fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(char::from(HEX[usize::from(byte >> 4)]));
        text.push(char::from(HEX[usize::from(byte & 15)]));
    }
    text
}
fn verify_signatures(
    policy: ManagedCameraPolicy,
    files: &BTreeMap<PathBuf, Vec<u8>>,
) -> Result<()> {
    let digests = files
        .iter()
        .map(|(path, bytes)| (path.clone(), digest(bytes)))
        .collect();
    verify_digests(policy, &digests)
}

fn verify_digests(policy: ManagedCameraPolicy, files: &BTreeMap<PathBuf, String>) -> Result<()> {
    let config = files
        .get(Path::new("wireplumber.conf"))
        .context("Camera needs the standard WirePlumber configuration")?;
    let value = config.clone();
    let expected: &[&str] = match policy {
        ManagedCameraPolicy::Legacy => {
            &["02c3994c32910cf5b69b1c006506b530b7fc92b8240dd7c3ac06eb5545112c02"]
        }
        ManagedCameraPolicy::Profile => {
            &["9ea4983f9e12c6d279faedbac3ea0bfb15913b14bfd1ff521b7aee9293a37393"]
        }
        ManagedCameraPolicy::ProfilePermissionManager => &[
            "704605702bb4cee39d99bf0da838ebe6a4f0510d861e1e244ce7bd2c8d7d8d34",
            "9a886bc8b4e7f2bced130cfd57312658ff983596b1c81c2124f46652894b3a53",
        ],
    };
    ensure!(
        expected.contains(&value.as_str()),
        "Camera cannot verify the installed media profile"
    );
    let required: &[(&str, &[&str])] = match policy {
        ManagedCameraPolicy::Legacy => &[
            (
                "main.lua.d/20-default-access.lua",
                &[
                    "526a23059c0f218e6067f0d0ba94073ebbaeb9095981d992ddb2cabd2654ce90",
                    "67d987f0ba46172814d950a3a68b4480de28468ae51a8f7552cb2f71aeac7ab7",
                ],
            ),
            (
                "main.lua.d/50-default-access-config.lua",
                &["5c906e275e3e35661e2f8f69d9a4bfc8bf380a4e80562a52c69561dcd9e281cd"],
            ),
            (
                "main.lua.d/90-enable-all.lua",
                &["86888e9d3fcc952c41e778ab4edae4a0eb1f9f51b62ae0772befa9f0fdef611d"],
            ),
            (
                "main.lua.d/00-functions.lua",
                &["887403a1443ae33c22b7c6a1d9fc35e7104576c4f592cb7040b45f9ac998bf48"],
            ),
            (
                "scripts/access/access-default.lua",
                &["b3ee6f669f2459c8ac4fdde1907042052db108aad52fe2488b7a20a7aa7496a8"],
            ),
        ],
        ManagedCameraPolicy::Profile => &[(
            "scripts/client/access-default.lua",
            &["2cf50fe10f4fea63696a63318d37b09ae769b246d9471d8b1925911ad8bd350b"],
        )],
        ManagedCameraPolicy::ProfilePermissionManager => &[
            (
                "scripts/client/find-config-access.lua",
                &["5f0c417a7ffbee59300077ade1cd914052440a09785ecb45247664bd1b07a247"],
            ),
            (
                "scripts/client/find-default-access.lua",
                &["7e5d859d4d4821d45d5ac72301f3d9dc464f26b4a78facf1b2d4ae772dfd28e0"],
            ),
            (
                "scripts/client/apply-access.lua",
                &["febc2d6aa4c2c327b78fcc6de7442992f3278f4886592f9649ee9478f393614a"],
            ),
            (
                "scripts/client/select-access.lua",
                &["3718d3987a46f502271a522bd7ccfb6a9d1c746fc2a5be10ac5ee43b21bc7f50"],
            ),
            (
                "scripts/lib/common-utils.lua",
                &["09a9b5c6875039ab93a27f9ce254a4ea767797822323d75c9930fb79a2dffb3b"],
            ),
        ],
    };
    for (path, signatures) in required {
        ensure!(
            files
                .get(Path::new(path))
                .is_some_and(|bytes| signatures.contains(&bytes.as_str())),
            "Camera cannot verify media access policy {path}"
        );
    }
    Ok(())
}

fn known_access_script(path: &Path, bytes: &[u8]) -> bool {
    let value = digest(bytes);
    ACCESS_SIGNATURES
        .iter()
        .any(|(name, signature)| Path::new(name) == path && *signature == value)
}
const LEGACY_FRAGMENTS: &[(&str, &str)] = &[
    (
        "bluetooth.lua.d/00-functions.lua",
        "887403a1443ae33c22b7c6a1d9fc35e7104576c4f592cb7040b45f9ac998bf48",
    ),
    (
        "bluetooth.lua.d/30-bluez-midi-monitor.lua",
        "c02b30c28f7f22363f4d28934ee9b3a087dd4746030897b4fccf824f1a1c163e",
    ),
    (
        "bluetooth.lua.d/30-bluez-monitor.lua",
        "7707bc53cdb081d026f5b08a67d0b12de5359302150e1910e875f62329afa2e0",
    ),
    (
        "bluetooth.lua.d/50-bluez-config.lua",
        "386670713985ec91d0aea67a19b596299f1b43e8de00db8fa540eb1eb04048b2",
    ),
    (
        "bluetooth.lua.d/50-bluez-midi-config.lua",
        "6e24071ea010805570c12a0da76b9a58ae0ce68feedef76056d0920b801c0e0c",
    ),
    (
        "bluetooth.lua.d/90-enable-all.lua",
        "64171c18c3b483fc705e832b79a2d6f080053eec02b89bbe664680a224ff14db",
    ),
    (
        "main.lua.d/00-functions.lua",
        "887403a1443ae33c22b7c6a1d9fc35e7104576c4f592cb7040b45f9ac998bf48",
    ),
    (
        "main.lua.d/20-default-access.lua",
        "67d987f0ba46172814d950a3a68b4480de28468ae51a8f7552cb2f71aeac7ab7",
    ),
    (
        "main.lua.d/30-alsa-monitor.lua",
        "5bd8793ebdd98aaddd86613a5cdb7c0c66ee9a6f0c708899f29e213922f1fa3e",
    ),
    (
        "main.lua.d/30-libcamera-monitor.lua",
        "a89665bd9cb22d013a601f176c2e6095eceadc9f88e0363927534ce1c732cbbf",
    ),
    (
        "main.lua.d/30-v4l2-monitor.lua",
        "aeda7eb6cecd43843154c4a59dd6b8d2d7764d8c6fdea6261b18fcd83bfa7846",
    ),
    (
        "main.lua.d/40-device-defaults.lua",
        "e3d197a0d60323a855475a51bfda1b708c4004e622653f7526c7f5b4e15cf8d2",
    ),
    (
        "main.lua.d/40-stream-defaults.lua",
        "16956deb4cffa09f6d1fad1cffca9af32871dfb2f9d22c5ed157cbaf64bfc24a",
    ),
    (
        "main.lua.d/50-alsa-config.lua",
        "95fd1d7de84dcd2bbd5123c10dcaf5464023a3ad93bc480a077dc7bc5677cdce",
    ),
    (
        "main.lua.d/50-default-access-config.lua",
        "5c906e275e3e35661e2f8f69d9a4bfc8bf380a4e80562a52c69561dcd9e281cd",
    ),
    (
        "main.lua.d/50-libcamera-config.lua",
        "5f3d70f43b7341ccbbd99ce85ee834061babd91fbfdc1f2cfdca24584a93042b",
    ),
    (
        "main.lua.d/50-v4l2-config.lua",
        "01cba116c52c5819c96d0383bcf034de1088ec1da71a395b72ad028f56fa534b",
    ),
    (
        "main.lua.d/90-enable-all.lua",
        "86888e9d3fcc952c41e778ab4edae4a0eb1f9f51b62ae0772befa9f0fdef611d",
    ),
    (
        "policy.lua.d/00-functions.lua",
        "887403a1443ae33c22b7c6a1d9fc35e7104576c4f592cb7040b45f9ac998bf48",
    ),
    (
        "policy.lua.d/10-default-policy.lua",
        "e2ed20b7791671f5e516f7195dc68e706230ce99ad375751e8a3ad20693b07e4",
    ),
    (
        "policy.lua.d/50-endpoints-config.lua",
        "f06d5c83042aca119a973f6962300adc27cdecbfe1483715899484f220f01437",
    ),
    (
        "policy.lua.d/90-enable-all.lua",
        "8cfbbeca2965606607eaff573bdf5cf6a98006ff4b2ad4559d387184407750db",
    ),
    (
        "main.lua.d/20-default-access.lua",
        "526a23059c0f218e6067f0d0ba94073ebbaeb9095981d992ddb2cabd2654ce90",
    ),
];
const ACCESS_SIGNATURES: &[(&str, &str)] = &[
    (
        "scripts/client/find-snap-access.lua",
        "2d556cc3191cca8941ab914704a8495818b7bff5cbb6a47f70bffb8fb1718cdf",
    ),
    (
        "scripts/access/access-snap.lua",
        "5522ef04be964eae1e30ce8991df627e9880c40e1c6a335717ca1aec4cf67c59",
    ),
    (
        "scripts/access/access-default.lua",
        "b3ee6f669f2459c8ac4fdde1907042052db108aad52fe2488b7a20a7aa7496a8",
    ),
    (
        "scripts/access/access-portal.lua",
        "8e05043b4cd5730b8dd56e546a9160e4f96b5b49eddb99b6823cf3bd8d473778",
    ),
    (
        "scripts/client/access-default.lua",
        "2cf50fe10f4fea63696a63318d37b09ae769b246d9471d8b1925911ad8bd350b",
    ),
    (
        "scripts/client/access-portal.lua",
        "beb711677b90a1411d1cd95c84dd8e7f327b34164317cd7d886e5fd8f5c88d19",
    ),
    (
        "scripts/client/access-snap.lua",
        "fd66eabda196fae9ed802aa88ed25af0963c49f1d60c66c98354b28664594bd8",
    ),
    (
        "scripts/client/find-config-access.lua",
        "5f0c417a7ffbee59300077ade1cd914052440a09785ecb45247664bd1b07a247",
    ),
    (
        "scripts/client/find-default-access.lua",
        "7e5d859d4d4821d45d5ac72301f3d9dc464f26b4a78facf1b2d4ae772dfd28e0",
    ),
    (
        "scripts/client/apply-access.lua",
        "febc2d6aa4c2c327b78fcc6de7442992f3278f4886592f9649ee9478f393614a",
    ),
    (
        "scripts/client/select-access.lua",
        "3718d3987a46f502271a522bd7ccfb6a9d1c746fc2a5be10ac5ee43b21bc7f50",
    ),
    (
        "scripts/client/find-flatpak-access.lua",
        "137ab5fb790f38c47736338d0b3d06de0df6d1b4e681bc9c411b1996dea09645",
    ),
    (
        "scripts/client/find-portal-access.lua",
        "536f7552468881e459f67206ad8153dd3385cbc4dc27a1138a084a1449241f25",
    ),
    (
        "scripts/client/find-portal-access.lua",
        "111a02c781a6f9cb758c492c8c6100f30ce68c805e8f6f49b6bb550783d98cd3",
    ),
];

#[cfg(test)]
#[path = "camera_policy_tests.rs"]
mod tests;

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn runtime_guards_attach_typed_stage_without_replacing_the_cause() {
        for error in [
            verify_runtime(0).unwrap_err(),
            verify_server_runtime(0).unwrap_err(),
        ] {
            assert_eq!(
                error.downcast_ref::<GuardStage>(),
                Some(&GuardStage::Process)
            );
            assert_ne!(error.root_cause().to_string(), GuardStage::Process.code());
        }
    }

    #[test]
    fn search_roots_keep_their_order_and_fixed_roles() {
        let environment = b"HOME=/home/example\0XDG_CONFIG_DIRS=/first:/second\0XDG_DATA_DIRS=/opt/data:/usr/share\0";
        let roots = classified_environment(environment).unwrap();
        assert_eq!(
            roots,
            vec![
                (
                    SearchRootFamily::UserConfig,
                    PathBuf::from("/home/example/.config/wireplumber")
                ),
                (
                    SearchRootFamily::UserData,
                    PathBuf::from("/home/example/.local/share/wireplumber")
                ),
                (
                    SearchRootFamily::ConfigDirs,
                    PathBuf::from("/first/wireplumber")
                ),
                (
                    SearchRootFamily::ConfigDirs,
                    PathBuf::from("/second/wireplumber")
                ),
                (
                    SearchRootFamily::DataDirs,
                    PathBuf::from("/opt/data/wireplumber")
                ),
            ]
        );
        assert_eq!(
            validate_environment(environment).unwrap(),
            roots.into_iter().map(|(_, path)| path).collect::<Vec<_>>()
        );
    }

    #[test]
    fn search_history_receipts_preserve_predicates_and_unreached_facts() {
        let directory = tempfile::tempdir().unwrap();
        let present =
            no_overrides_with_history(directory.path(), UNIX_EPOCH, SearchRootFamily::UserConfig)
                .unwrap_err();
        assert_eq!(
            present.downcast_ref::<SearchHistoryReceipt>(),
            Some(&SearchHistoryReceipt {
                family: SearchRootFamily::UserConfig,
                check: SearchHistoryCheck::OverridePresent,
                entry_before_start: Some(false),
                target_before_start: None,
                placeholder_prepared: None,
            })
        );
        let missing = directory.path().join("missing/child/wireplumber");
        let changed = no_overrides_with_history(&missing, UNIX_EPOCH, SearchRootFamily::UserData)
            .unwrap_err()
            .context(GuardStage::SearchHistory);
        let receipt = changed.downcast_ref::<SearchHistoryReceipt>().unwrap();
        assert_eq!(
            changed.downcast_ref::<GuardStage>(),
            Some(&GuardStage::SearchHistory)
        );
        assert_eq!(
            *receipt,
            SearchHistoryReceipt {
                family: SearchRootFamily::UserData,
                check: SearchHistoryCheck::StartupHistory,
                entry_before_start: Some(false),
                target_before_start: Some(false),
                placeholder_prepared: Some(true),
            }
        );
        assert_eq!(receipt.to_string(), "search_family=user_data search_check=startup_history entry_before_start=false target_before_start=false placeholder_prepared=true");

        let link = directory.path().join("link");
        std::os::unix::fs::symlink("unavailable-target", &link).unwrap();
        let target = no_overrides_with_history(
            &link.join("wireplumber"),
            UNIX_EPOCH,
            SearchRootFamily::ConfigDirs,
        )
        .unwrap_err();
        assert_eq!(
            target.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(
            target.downcast_ref::<SearchHistoryReceipt>(),
            Some(&SearchHistoryReceipt {
                family: SearchRootFamily::ConfigDirs,
                check: SearchHistoryCheck::TargetStat,
                entry_before_start: Some(false),
                target_before_start: None,
                placeholder_prepared: None,
            })
        );
        assert!(target
            .downcast_ref::<SearchHistoryReceipt>()
            .unwrap()
            .to_string()
            .ends_with("target_before_start=unavailable"));

        // An empty directory unchanged since startup supplied nothing, as a
        // distribution's packaged empty conf.d; one holding an entry, or
        // changed after startup, may have supplied a loaded policy.
        let empty = tempfile::tempdir().unwrap();
        let after =
            last_changed(&fs::metadata(empty.path()).unwrap()).unwrap() + Duration::from_secs(1);
        no_overrides_with_history(empty.path(), after, SearchRootFamily::Unclassified).unwrap();
        let changed_after_start =
            no_overrides_with_history(empty.path(), UNIX_EPOCH, SearchRootFamily::Unclassified)
                .unwrap_err();
        assert_eq!(
            changed_after_start
                .downcast_ref::<SearchHistoryReceipt>()
                .map(|receipt| (receipt.check, receipt.entry_before_start)),
            Some((SearchHistoryCheck::OverridePresent, Some(false)))
        );
        seeddesk_atomic_file::write(empty.path().join("10-override.conf"), b"").unwrap();
        let after =
            last_changed(&fs::metadata(empty.path()).unwrap()).unwrap() + Duration::from_secs(1);
        let populated =
            no_overrides_with_history(empty.path(), after, SearchRootFamily::Unclassified)
                .unwrap_err();
        assert_eq!(
            populated
                .downcast_ref::<SearchHistoryReceipt>()
                .map(|receipt| (receipt.check, receipt.entry_before_start)),
            Some((SearchHistoryCheck::OverridePresent, Some(true)))
        );
        let file = empty.path().join("10-override.conf");
        let file_after =
            last_changed(&fs::metadata(&file).unwrap()).unwrap() + Duration::from_secs(1);
        no_overrides_with_history(&file, file_after, SearchRootFamily::Unclassified).unwrap_err();

        // A synthetic start after both existing metadata times still accepts
        // exactly the formerly accepted absence. No wall-clock wait is used.
        let absent = directory.path().join("absent/wireplumber");
        fs::create_dir(directory.path().join("absent")).unwrap();
        let started = last_changed(&fs::metadata(directory.path().join("absent")).unwrap())
            .unwrap()
            + Duration::from_secs(1);
        no_overrides_with_history(&absent, started, SearchRootFamily::UserData).unwrap();
        assert!(!absent.exists(), "an accepted absence is left alone");
    }

    fn touch_after(path: &Path, started: SystemTime) {
        File::open(path)
            .unwrap()
            .set_modified(started + Duration::from_secs(60))
            .unwrap();
    }

    #[test]
    fn a_refused_account_root_gets_a_placeholder_that_later_ignores_parent_changes() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(".config");
        fs::create_dir(&config).unwrap();
        let root = config.join("wireplumber");
        // Another application's settings appeared after login: the parent
        // alone cannot tell them from a deleted override, so this refuses.
        let login = last_changed(&fs::metadata(&config).unwrap()).unwrap() - Duration::from_secs(1);
        let refused =
            no_overrides_with_history(&root, login, SearchRootFamily::UserConfig).unwrap_err();
        let receipt = refused.downcast_ref::<SearchHistoryReceipt>().unwrap();
        assert_eq!(receipt.check, SearchHistoryCheck::StartupHistory);
        assert_eq!(receipt.placeholder_prepared, Some(true));
        assert!(fs::read_dir(&root).unwrap().next().is_none());
        assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
        // The placeholder postdates this session's start, so it refuses too.
        no_overrides_with_history(&root, login, SearchRootFamily::UserConfig).unwrap_err();

        // At the next login the placeholder predates the media session. From
        // then on unrelated parent changes are invisible to the check.
        let next_login =
            last_changed(&fs::metadata(&root).unwrap()).unwrap() + Duration::from_secs(1);
        seeddesk_atomic_file::write(config.join("unrelated.conf"), b"").unwrap();
        touch_after(&config, next_login);
        no_overrides_with_history(&root, next_login, SearchRootFamily::UserConfig).unwrap();

        // The protection stays: an override added after that start, the same
        // override removed again, or the placeholder itself deleted, all
        // change the root rather than only its parent.
        let fragments = root.join("wireplumber.conf.d");
        fs::create_dir(&fragments).unwrap();
        touch_after(&root, next_login);
        no_overrides_with_history(&root, next_login, SearchRootFamily::UserConfig).unwrap_err();
        fs::remove_dir(&fragments).unwrap();
        touch_after(&root, next_login);
        no_overrides_with_history(&root, next_login, SearchRootFamily::UserConfig).unwrap_err();
        fs::remove_dir(&root).unwrap();
        touch_after(&config, next_login);
        let deleted =
            no_overrides_with_history(&root, next_login, SearchRootFamily::UserConfig).unwrap_err();
        assert_eq!(
            deleted
                .downcast_ref::<SearchHistoryReceipt>()
                .map(|receipt| (receipt.check, receipt.placeholder_prepared)),
            Some((SearchHistoryCheck::StartupHistory, Some(true)))
        );
        assert!(root.is_dir(), "the refusal prepared the placeholder again");
    }

    use std::os::unix::fs::PermissionsExt;

    fn needs_new_login(error: &anyhow::Error) -> bool {
        error.downcast_ref::<NewLoginNeeded>().is_some()
    }

    #[test]
    fn only_refusals_a_new_login_clears_say_so() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(".config");
        fs::create_dir(&config).unwrap();
        let started =
            last_changed(&fs::metadata(&config).unwrap()).unwrap() + Duration::from_secs(1);
        // The parent changed after the start: an account root gets its
        // placeholder and the next start is verifiable; so is a system root,
        // whose absence the next start finds unchanged.
        for family in [SearchRootFamily::UserConfig, SearchRootFamily::FixedXdg] {
            touch_after(&config, started);
            let root = config.join(format!("{family:?}"));
            let error = no_overrides_with_history(&root, started, family).unwrap_err();
            assert!(needs_new_login(&error), "{family:?}");
        }
        // An account root with nowhere to make its placeholder may refuse
        // again at the next login, so it promises nothing.
        let blocked = home.path().join("read-only");
        fs::create_dir(&blocked).unwrap();
        touch_after(&blocked, started);
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o500)).unwrap();
        let error = no_overrides_with_history(
            &blocked.join("wireplumber"),
            started,
            SearchRootFamily::UserData,
        )
        .unwrap_err();
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            error
                .downcast_ref::<SearchHistoryReceipt>()
                .unwrap()
                .placeholder_prepared,
            Some(false)
        );
        assert!(!needs_new_login(&error));

        // A present folder: empty but changed since the start is cleared by
        // the next start; one holding anything is an override.
        let placeholder = config.join("UserConfig");
        touch_after(&placeholder, started);
        let error = no_overrides_with_history(&placeholder, started, SearchRootFamily::UserConfig)
            .unwrap_err();
        assert!(needs_new_login(&error));
        let later =
            last_changed(&fs::metadata(&placeholder).unwrap()).unwrap() + Duration::from_secs(1);
        no_overrides_with_history(&placeholder, later, SearchRootFamily::UserConfig).unwrap();
        fs::create_dir(placeholder.join("wireplumber.conf.d")).unwrap();
        for start in [started, later + Duration::from_secs(3600)] {
            let error =
                no_overrides_with_history(&placeholder, start, SearchRootFamily::UserConfig)
                    .unwrap_err();
            assert!(!needs_new_login(&error));
        }

        assert!(needs_new_login(
            &changed_before_start(started, started, "installed after start").unwrap_err()
        ));
        changed_before_start(UNIX_EPOCH, started, "installed before start").unwrap();
    }

    #[test]
    fn a_new_login_refusal_waits_for_the_other_checks_and_yields_to_theirs() {
        let cleared =
            || -> Result<()> { Err(anyhow::anyhow!("parent changed").context(NewLoginNeeded)) };
        let mut held = NewLoginRefusal::default();
        held.defer(GuardStage::SearchHistory, cleared()).unwrap();
        held.defer(GuardStage::Configuration, cleared()).unwrap();
        held.defer(GuardStage::Configuration, Ok(())).unwrap();
        let mut stage = GuardStage::Identity;
        let error = held.finish(&mut stage).unwrap_err();
        assert_eq!(stage, GuardStage::SearchHistory);
        assert!(needs_new_login(&error));
        // Any other refusal is returned at once, before the held one, so a
        // real unavailability is what the person is told.
        let mut held = NewLoginRefusal::default();
        held.defer(GuardStage::SearchHistory, cleared()).unwrap();
        let error = held
            .defer(
                GuardStage::Version,
                Err(anyhow::anyhow!("unsupported version")),
            )
            .unwrap_err();
        assert!(!needs_new_login(&error));
        let mut stage = GuardStage::Identity;
        NewLoginRefusal::default().finish(&mut stage).unwrap();
        assert_eq!(stage, GuardStage::Identity);
    }

    #[test]
    fn placeholders_are_only_made_in_the_accounts_own_homes() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join("share");
        fs::create_dir(&data).unwrap();
        let started = last_changed(&fs::metadata(&data).unwrap()).unwrap() + Duration::from_secs(1);
        touch_after(&data, started);
        for family in [
            SearchRootFamily::Unclassified,
            SearchRootFamily::ConfigDirs,
            SearchRootFamily::DataDirs,
            SearchRootFamily::FixedXdg,
            SearchRootFamily::FixedLocalShare,
            SearchRootFamily::FixedLocalConfig,
        ] {
            let error =
                no_overrides_with_history(&data.join("wireplumber"), started, family).unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<SearchHistoryReceipt>()
                    .unwrap()
                    .placeholder_prepared,
                None,
                "{family:?}"
            );
            assert!(!data.join("wireplumber").exists(), "{family:?}");
        }
        // A missing data home is created along with its placeholder, inside
        // the surviving directory this account owns.
        let error = no_overrides_with_history(
            &data.join("local/share/pipewire"),
            started,
            SearchRootFamily::ServerUserConfig,
        )
        .unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<SearchHistoryReceipt>()
                .unwrap()
                .to_string(),
            "search_family=server_user_config search_check=startup_history entry_before_start=false target_before_start=false placeholder_prepared=true"
        );
        assert!(data.join("local/share/pipewire").is_dir());
    }
}

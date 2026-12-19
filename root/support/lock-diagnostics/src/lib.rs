//! One typed root maintenance acquisition; shared kernel ownership and the
//! existing advisory record format, without the desktop's purpose registry.
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt},
    },
    time::{SystemTime, UNIX_EPOCH},
};

// The controller's library and executable each construct only their own
// purposes: the executable uninstalls, the library launches, stops and cleans
// up. The names follow the recorded `launcher_*` purpose strings.
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy)]
pub enum CrossProcessLockPurpose {
    LauncherUninstall,
    LauncherLaunch,
    LauncherStop,
    LauncherCleanup,
}
impl CrossProcessLockPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LauncherUninstall => "launcher_uninstall",
            Self::LauncherLaunch => "launcher_launch",
            Self::LauncherStop => "launcher_stop",
            Self::LauncherCleanup => "launcher_cleanup",
        }
    }
}
#[derive(Clone, Copy)]
pub enum LockMode {
    Exclusive,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockProvenance {
    ExclusiveAcquisition,
    HolderSetMember,
    ForkInheritedProcessTreeOrigin,
}
impl LockProvenance {
    fn as_str(self) -> &'static str {
        match self {
            Self::ExclusiveAcquisition => "exclusive_acquisition",
            Self::HolderSetMember => "holder_set_member",
            Self::ForkInheritedProcessTreeOrigin => "fork_inherited_process_tree_origin",
        }
    }
}

pub struct HeldFlock(seeddesk_root_wait::FlockOwnership);
impl HeldFlock {
    pub fn acquire(
        file: File,
        _mode: LockMode,
        nonblocking: bool,
        _purpose: CrossProcessLockPurpose,
    ) -> io::Result<Result<Self, (File, ())>> {
        let flags = libc::LOCK_EX | if nonblocking { libc::LOCK_NB } else { 0 };
        #[allow(clippy::disallowed_methods)]
        // This typed wrapper is the root maintenance acquisition.
        let answer = unsafe { libc::flock(file.as_raw_fd(), flags) };
        if answer == 0 {
            return Ok(Ok(Self(seeddesk_root_wait::FlockOwnership::new(file))));
        }
        let error = io::Error::last_os_error();
        if matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
        ) {
            Ok(Err((file, ())))
        } else {
            Err(error)
        }
    }
    pub fn file(&self) -> &File {
        self.0.file()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    schema: u32,
    pub purpose: String,
    mode: String,
    pub provenance: LockProvenance,
    acquired_unix_ms: u64,
    nonce: String,
    uid: u32,
    pid: u32,
    tid: u32,
    start_ticks: u64,
    executable_device: u64,
    executable_inode: u64,
}
impl Context {
    pub fn describe(&self) -> String {
        format!(
            "purpose={} mode={} provenance={} uid={} pid={} tid={} start_ticks={} executable_device={} executable_inode={} acquired_unix_ms={} nonce={}",
            self.purpose,
            self.mode,
            self.provenance.as_str(),
            self.uid,
            self.pid,
            self.tid,
            self.start_ticks,
            self.executable_device,
            self.executable_inode,
            self.acquired_unix_ms,
            self.nonce
        )
    }
    fn valid(&self) -> bool {
        self.schema == 1
            && self.acquired_unix_ms != 0
            && self.pid != 0
            && self.tid != 0
            && self.start_ticks != 0
            && self.nonce.len() == 32
            && self
                .nonce
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && !self.purpose.is_empty()
            && self.purpose.len() <= 128
            && self
                .purpose
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && matches!(self.mode.as_str(), "shared" | "exclusive")
    }
}

pub fn read_lock_context(file: &File) -> io::Result<Option<Context>> {
    let mut bytes = [0; 4097];
    let length = file.read_at(&mut bytes, 0)?;
    if length == 0 {
        return Ok(None);
    }
    if length > 4096 {
        return Err(io::Error::other(
            "The published acquisition record is too large",
        ));
    }
    let context: Context = serde_json::from_slice(&bytes[..length]).map_err(io::Error::other)?;
    if !context.valid() {
        return Err(io::Error::other(
            "The published acquisition record is invalid",
        ));
    }
    Ok(Some(context))
}

/// Publish `purpose`'s acquisition of the lock `file` holds, made at
/// `acquired` on the caller's wall clock.
pub fn publish_lock_context(
    file: &File,
    purpose: CrossProcessLockPurpose,
    _mode: LockMode,
    provenance: LockProvenance,
    acquired: SystemTime,
) -> io::Result<Context> {
    let executable = fs::metadata("/proc/self/exe")?;
    let process = fs::read_to_string("/proc/self/stat")?;
    let start_ticks = process
        .rsplit_once(')')
        .and_then(|(_, tail)| tail.split_whitespace().nth(19))
        .ok_or_else(|| io::Error::other("The process identity is unavailable"))?
        .parse()
        .map_err(io::Error::other)?;
    let tid = unsafe { libc::syscall(libc::SYS_gettid) };
    let context = Context {
        schema: 1,
        purpose: purpose.as_str().to_owned(),
        mode: "exclusive".to_owned(),
        provenance,
        acquired_unix_ms: acquired
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_millis()
            .try_into()
            .map_err(io::Error::other)?,
        nonce: uuid::Uuid::new_v4().simple().to_string(),
        uid: unsafe { libc::geteuid() },
        pid: std::process::id(),
        tid: u32::try_from(tid).map_err(io::Error::other)?,
        start_ticks,
        executable_device: executable.dev(),
        executable_inode: executable.ino(),
    };
    if !context.valid() {
        return Err(io::Error::other(
            "The process acquisition identity is invalid",
        ));
    }
    let mut bytes = serde_json::to_vec(&context).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let mut writer = file.try_clone()?;
    writer.set_len(0)?;
    writer.seek(SeekFrom::Start(0))?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(context)
}

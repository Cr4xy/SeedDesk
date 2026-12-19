//! Durable recording working files. Recovery needs neither a completion sidecar
//! nor a successful final save, and never touches a recorder holding its lease.
use crate::{
    desktop_protocol::DesktopCaptureAudioLoss,
    lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode},
    spawner::{ChildCommand, ChildValue, Program},
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CString,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::{AsRawFd, FromRawFd},
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub frames_per_second: u32,
    pub duration_millis: u64,
    #[serde(default)]
    pub audio_lost: Vec<DesktopCaptureAudioLoss>,
    pub quality: String,
    pub microphone: bool,
    pub system: bool,
    pub device: u64,
    pub inode: u64,
}

pub fn directory(home: &Path) -> PathBuf {
    home.join(".local/state/seeddesk/recordings")
}

/// Binds consent to both path and directory identity so config edits or directory swaps cannot
/// redirect it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoDestination {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
}

impl VideoDestination {
    /// Check the retained path shape without filesystem I/O.
    pub fn is_valid(&self) -> bool {
        self.path.is_absolute()
            && self.path.file_name().is_some()
            && self
                .path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
    }

    /// Pure path comparison for generation state validation; no filesystem I/O.
    pub fn contains_saved_path(&self, path: &Path) -> bool {
        self.is_valid() && path.parent() == Some(self.path.as_path()) && path.file_name().is_some()
    }

    /// Reopen the exact link-free admitted directory, refusing symlinks in every component so
    /// post-admission link changes redirect nothing.
    /// Does not repeat path resolution, read configuration, or create a replacement directory.
    pub fn open(&self) -> Result<File> {
        if !self.is_valid() {
            bail!("the admitted recording destination is invalid");
        }
        let file = open_directory_components(&self.path)?;
        let metadata = file.metadata()?;
        if metadata.dev() != self.device || metadata.ino() != self.inode {
            bail!("the recording destination was replaced after recording started");
        }
        Ok(file)
    }
}

/// Resolve the same Videos library Explorer names. Call only at admission;
/// subsequent operations use the returned destination or the draft receipt.
pub fn resolve_video_destination(home: &Path) -> Result<VideoDestination> {
    resolve_video_destination_in(home, &crate::base_directories::Home::Config.below(home))
}

/// Explicit configuration location for deterministic callers and fixtures.
/// Every failure carries a [`VideoFolderProblem`] naming the folder.
pub fn resolve_video_destination_in(home: &Path, configuration: &Path) -> Result<VideoDestination> {
    if !home.is_absolute() {
        return Err(VideoFolderProblem::new(home, VideoFolderReason::Unusable).into());
    }
    // The setting is the person's own file, read as Explorer reads it: a
    // linked configuration folder or a linked user-dirs.dirs is followed.
    let settings = configuration.join("user-dirs.dirs");
    let document = read_video_library_setting(&settings)
        .map_err(|_| VideoFolderProblem::new(&settings, VideoFolderReason::SettingsUnreadable))?;
    let path = crate::base_directories::user_dir_in(home, &document, "XDG_VIDEOS_DIR")
        .filter(|path| path != home)
        .unwrap_or_else(|| home.join("Videos"));
    prepare_video_destination(&path)
}

fn read_video_library_setting(path: &Path) -> Result<String> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error).context("open the configured video library"),
    };
    if !file.metadata()?.is_file() {
        bail!("the video library configuration is not a regular file");
    }
    let mut document = String::new();
    file.take(MAX_VIDEO_LIBRARY_SETTING_BYTES)
        .read_to_string(&mut document)
        .context("read the configured video library")?;
    Ok(document)
}

/// user-dirs.dirs holds a handful of short lines; anything near this is not one.
const MAX_VIDEO_LIBRARY_SETTING_BYTES: u64 = 1 << 20;

fn is_not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Why the video folder could not be used, in terms the person can act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoFolderReason {
    /// A folder on the way to the video folder does not exist.
    Unreachable,
    BrokenLink,
    NotAFolder,
    PermissionDenied,
    /// A link on the way changed while the folder was being opened.
    Changed,
    /// The setting names no folder below the filesystem root.
    Unusable,
    /// user-dirs.dirs exists but could not be read; `folder` names it.
    SettingsUnreadable,
    Other,
}

/// Display is intentionally content-free; only explanation() includes the folder path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoFolderProblem {
    pub folder: PathBuf,
    pub reason: VideoFolderReason,
}

impl VideoFolderProblem {
    pub fn new(folder: &Path, reason: VideoFolderReason) -> Self {
        Self {
            folder: folder.to_owned(),
            reason,
        }
    }

    fn of(folder: &Path, error: &anyhow::Error) -> Self {
        if let Some(problem) = error.downcast_ref::<Self>() {
            return problem.clone();
        }
        if error.downcast_ref::<ReplacedWhileOpening>().is_some() {
            return Self::new(folder, VideoFolderReason::Changed);
        }
        let reason = match error
            .chain()
            .find_map(|cause| cause.downcast_ref::<io::Error>())
        {
            Some(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                VideoFolderReason::BrokenLink
            }
            Some(error) if error.raw_os_error() == Some(libc::ENOTDIR) => {
                VideoFolderReason::NotAFolder
            }
            Some(error) if error.kind() == io::ErrorKind::NotFound => {
                if fs::symlink_metadata(folder).is_ok_and(|named| named.file_type().is_symlink()) {
                    VideoFolderReason::BrokenLink
                } else {
                    VideoFolderReason::Unreachable
                }
            }
            Some(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                VideoFolderReason::PermissionDenied
            }
            _ => VideoFolderReason::Other,
        };
        Self::new(folder, reason)
    }

    /// One plain sentence pair for the desktop's recording warning.
    pub fn explanation(&self) -> String {
        let folder = self.folder.display();
        let why = match self.reason {
            VideoFolderReason::Unreachable => {
                format!("A folder on the way to the video folder {folder} does not exist.")
            }
            VideoFolderReason::BrokenLink => format!(
                "The video folder {folder}, or a folder on the way to it, is a link to a place that does not exist."
            ),
            VideoFolderReason::NotAFolder => format!(
                "The video folder {folder}, or a folder on the way to it, is a file rather than a folder."
            ),
            VideoFolderReason::PermissionDenied => {
                format!("SeedDesk may not open or create the video folder {folder}.")
            }
            VideoFolderReason::Changed => format!(
                "A link on the way to the video folder {folder} changed while it was being opened. Try again."
            ),
            VideoFolderReason::Unusable => format!(
                "The video folder setting names {folder}, which is not a folder SeedDesk can record into."
            ),
            VideoFolderReason::SettingsUnreadable => {
                format!("The folder settings in {folder} could not be read.")
            }
            VideoFolderReason::Other => format!("The video folder {folder} could not be opened."),
        };
        format!("Recording could not start. {why}")
    }
}

impl std::fmt::Display for VideoFolderProblem {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the video folder is unavailable: {:?}",
            self.reason
        )
    }
}

impl std::error::Error for VideoFolderProblem {}

/// A link on the way changed between resolving a path and holding it.
#[derive(Debug)]
struct ReplacedWhileOpening;

impl std::fmt::Display for ReplacedWhileOpening {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the directory changed while it was being opened")
    }
}

impl std::error::Error for ReplacedWhileOpening {}

fn prepare_video_destination(path: &Path) -> Result<VideoDestination> {
    prepare_video_destination_at(path).map_err(|error| VideoFolderProblem::of(path, &error).into())
}

/// Resolves symlinks in or leading to the library once and records the held directory's link-free
/// path.
/// Later opens then refuse all symlinks while device and inode checks keep it bound to that exact
/// directory.
fn prepare_video_destination_at(path: &Path) -> Result<VideoDestination> {
    let parent = path
        .parent()
        .filter(|_| path.file_name().is_some())
        .filter(|_| plain_absolute(path))
        .ok_or_else(|| VideoFolderProblem::new(path, VideoFolderReason::Unusable))?;
    let (_, directory) = open_resolved_directory(parent)?;
    let name = CString::new(path.file_name().unwrap().as_bytes())?;
    // Create only the selected library leaf, never arbitrary missing ancestors,
    // as an ordinary folder: the process's umask decides who may read it.
    // SAFETY: the parent descriptor and leaf remain live for this call.
    if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o777) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error).context("create the video library directory");
        }
    }
    let (resolved, opened) = open_resolved_directory(path)?;
    let metadata = opened.metadata()?;
    Ok(VideoDestination {
        path: resolved,
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

fn plain_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
}

/// Resolve every link in `path` once, hold the directory via a link-refusing walk, and verify it
/// still matches `path` so mid-flight link swaps are refused.
/// Returns the link-free path together with its open file descriptor.
fn open_resolved_directory(path: &Path) -> Result<(PathBuf, File)> {
    if !plain_absolute(path) {
        bail!("the recording destination must be an absolute path without parent traversal");
    }
    let resolved = fs::canonicalize(path).context("resolve the recording directory")?;
    let directory = open_directory_components(&resolved)?;
    let held = directory.metadata()?;
    let named = fs::metadata(path).context("resolve the recording directory again")?;
    if !named.is_dir() || named.dev() != held.dev() || named.ino() != held.ino() {
        return Err(ReplacedWhileOpening.into());
    }
    Ok((resolved, directory))
}

/// Walk from the filesystem root using held directory descriptors. O_NOFOLLOW
/// on the leaf alone would still silently traverse an intermediate link.
fn open_directory_components(path: &Path) -> Result<File> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| !matches!(part, Component::RootDir | Component::Normal(_)))
    {
        bail!("the recording destination must be an absolute path without parent traversal");
    }
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/")?;
    for part in path.components() {
        let Component::Normal(part) = part else {
            continue;
        };
        let name = CString::new(part.as_bytes())?;
        // SAFETY: both the held parent descriptor and C string are live.
        let descriptor = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if descriptor < 0 {
            return Err(io::Error::last_os_error())
                .context("open recording directory without following links");
        }
        // SAFETY: openat returned a new owned descriptor.
        directory = unsafe { File::from_raw_fd(descriptor) };
    }
    Ok(directory)
}

fn open_leaf(directory: &File, leaf: &std::ffi::OsStr) -> Result<File> {
    let name = CString::new(leaf.as_bytes())?;
    // SAFETY: the parent descriptor and C string remain live for the call.
    let descriptor = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error())
            .context("open recording metadata without following links");
    }
    // SAFETY: openat returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DestinationReceipt {
    version: u32,
    destination: VideoDestination,
}

pub fn video_destination_receipt(draft: &Path) -> PathBuf {
    draft.with_extension("destination.json")
}

fn validate_private_draft(home: &Path, draft: &Path) -> Result<()> {
    if draft.parent() != Some(directory(home).as_path())
        || !draft.file_name().is_some_and(|name| {
            name.as_bytes().starts_with(b".draft-") && name.as_bytes().ends_with(b".mp4")
        })
    {
        bail!("recording destination receipt is outside the private draft directory");
    }
    Ok(())
}

/// Bind a unique pre-created private draft to its library before capture, writing any problem
/// record beside the draft for [`take_video_folder_problem`].
/// Keeps the recorder's own reports content-free so only the person's desktop names the folder.
pub fn admit_video_destination(home: &Path, draft: &Path) -> Result<VideoDestination> {
    validate_private_draft(home, draft)?;
    let destination = match resolve_video_destination(home) {
        Ok(destination) => destination,
        Err(error) => {
            if let Some(problem) = error.downcast_ref::<VideoFolderProblem>() {
                // Best effort: without it the desktop still reports the failure.
                let _ = seeddesk_atomic_file::write(
                    video_folder_problem_record(draft),
                    serde_json::to_vec(problem)?,
                );
            }
            return Err(error);
        }
    };
    retain_video_destination(home, draft, &destination)?;
    Ok(destination)
}

pub fn video_folder_problem_record(draft: &Path) -> PathBuf {
    draft.with_extension("folder-problem.json")
}

/// Read and remove the reason a draft's recording could not start, if the
/// recorder left one. Absent or unreadable records answer `None`.
pub fn take_video_folder_problem(home: &Path, draft: &Path) -> Option<VideoFolderProblem> {
    validate_private_draft(home, draft).ok()?;
    let path = video_folder_problem_record(draft);
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let _ = fs::remove_file(&path);
    let mut bytes = Vec::new();
    file.take(MAX_VIDEO_FOLDER_PROBLEM_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_VIDEO_FOLDER_PROBLEM_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// A reason and one path, which the kernel bounds at 4096 bytes before escaping.
const MAX_VIDEO_FOLDER_PROBLEM_BYTES: u64 = 32 * 1024;

pub fn retain_video_destination(
    home: &Path,
    draft: &Path,
    destination: &VideoDestination,
) -> Result<()> {
    validate_private_draft(home, draft)?;
    write_destination_receipt(&video_destination_receipt(draft), destination)
}

fn write_destination_receipt(path: &Path, destination: &VideoDestination) -> Result<()> {
    if !destination.is_valid() {
        bail!("the admitted recording destination is invalid");
    }
    let (parent, directory) = open_resolved_directory(
        path.parent()
            .context("recording receipt has no directory")?,
    )?;
    let path = parent.join(
        path.file_name()
            .context("recording receipt has no filename")?,
    );
    let expected = directory.metadata()?;
    let mut staged = tempfile::NamedTempFile::new_in(&parent)?;
    serde_json::to_writer(
        staged.as_file_mut(),
        &DestinationReceipt {
            version: 1,
            destination: destination.clone(),
        },
    )?;
    staged.as_file().sync_all()?;
    let current = open_directory_components(&parent)?.metadata()?;
    if current.dev() != expected.dev() || current.ino() != expected.ino() {
        bail!("recording receipt directory was replaced");
    }
    staged
        .persist_noclobber(&path)
        .map_err(|error| error.error)
        .context("retain the admitted video library without replacing an existing receipt")?;
    directory.sync_all()?;
    Ok(())
}

fn read_destination_receipt(path: &Path) -> Result<Option<VideoDestination>> {
    let (_, directory) = open_resolved_directory(
        path.parent()
            .context("recording receipt has no directory")?,
    )?;
    let file = match open_leaf(
        &directory,
        path.file_name()
            .context("recording receipt has no filename")?,
    ) {
        Ok(file) => file,
        Err(error) if is_not_found(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        bail!("recording destination receipt is not a regular file");
    }
    let receipt: DestinationReceipt =
        serde_json::from_reader(file).context("read the retained video library")?;
    if receipt.version != 1 {
        bail!("recording destination receipt has an unsupported version");
    }
    if !receipt.destination.is_valid() {
        bail!("recording destination receipt has an invalid directory");
    }
    Ok(Some(receipt.destination))
}

/// Read an admission decision without consulting current configuration. Older
/// drafts have no receipt and retain their original HOME/Videos destination.
pub fn video_destination_for_draft(home: &Path, draft: &Path) -> Result<VideoDestination> {
    validate_private_draft(home, draft)?;
    match read_destination_receipt(&video_destination_receipt(draft))? {
        Some(destination) => Ok(destination),
        None => prepare_video_destination(&home.join("Videos")),
    }
}

pub fn prepare_unfinished(parent: &Path) -> Result<PathBuf> {
    let path = parent.join("unfinished");
    match DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_dir() || meta.dev() != fs::metadata(parent)?.dev() {
        bail!("unfinished recordings must be a directory on the recording filesystem");
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    Ok(path)
}

pub fn lease(room: &Path) -> Result<Option<HeldFlock>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(room.join("owner"))?;
    Ok(HeldFlock::acquire(
        file,
        LockMode::Exclusive,
        true,
        CrossProcessLockPurpose::RecordingRecovery,
    )?
    .ok())
}

pub struct Scratch {
    pub path: PathBuf,
    pub file: File,
    // Every companion keeps the recorder's lease, including during finalization.
    owner: Arc<HeldFlock>,
}
impl Scratch {
    pub fn new_in(parent: &Path, kind: &str) -> Result<Self> {
        let root = prepare_unfinished(parent)?;
        let room = root.join(uuid::Uuid::new_v4().to_string());
        DirBuilder::new().mode(0o700).create(&room)?;
        let owner = Arc::new(lease(&room)?.context("new recording directory is busy")?);
        Self::create(&room, kind, owner)
    }
    fn create(room: &Path, kind: &str, owner: Arc<HeldFlock>) -> Result<Self> {
        let path = room.join(kind);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)?;
        Ok(Self { path, file, owner })
    }
    pub fn companion(&self, kind: &str) -> Result<Self> {
        Self::create(
            self.path
                .parent()
                .context("working file has no directory")?,
            kind,
            self.owner.clone(),
        )
    }
    /// Keep the admission decision with unfinished media, independently of
    /// completion metadata, so crash recovery never selects another library.
    pub fn retain_destination(&self, destination: &VideoDestination) -> Result<()> {
        write_destination_receipt(&self.room().join("destination.json"), destination)
    }
    pub fn room(&self) -> &Path {
        self.path.parent().expect("working file lives in its room")
    }
    /// Called only after the completed inode and its sidecar are published.
    pub fn completed(&self) {
        let _ = fs::remove_dir_all(self.room());
    }
}
// No Drop cleanup: even unreadable files can be the only copy of user data.

pub fn write_sidecar(path: &Path, metadata: &Metadata) -> Result<()> {
    seeddesk_atomic_file::write(path.with_extension("json"), serde_json::to_vec(metadata)?)
        .context("write recording recovery metadata")
}

/// Publish without allocating a second media copy. The recovery link is kept
/// until the sidecar is durable; both names designate the same inode.
pub fn move_into_place(
    source: &Path,
    file: &File,
    output: &Path,
    placeholder: &File,
) -> Result<File> {
    move_into_place_with(source, file, output, placeholder, File::sync_all)
}

pub fn move_into_place_with(
    source: &Path,
    file: &File,
    output: &Path,
    placeholder: &File,
    flush: impl FnOnce(&File) -> io::Result<()>,
) -> Result<File> {
    let named = fs::symlink_metadata(output)?;
    let expected = placeholder.metadata()?;
    if !named.is_file() || named.dev() != expected.dev() || named.ino() != expected.ino() {
        bail!("recording draft was replaced before finishing");
    }
    let named = fs::symlink_metadata(source)?;
    let held = file.metadata()?;
    if !named.is_file() || named.dev() != held.dev() || named.ino() != held.ino() {
        bail!("working recording was replaced before finishing");
    }
    let backup = source.with_extension("kept.mp4");
    if !backup.exists() {
        fs::hard_link(source, &backup).context("keep the completed recording for recovery")?;
    }
    let kept = fs::symlink_metadata(&backup)?;
    if !kept.is_file() || kept.dev() != held.dev() || kept.ino() != held.ino() {
        bail!("the recovery copy was replaced before finishing");
    }
    flush(file).context("flush the completed recording")?;
    fs::rename(source, output).context("move the completed recording into its draft")?;
    File::open(output.parent().context("draft has no directory")?)?.sync_all()?;
    Ok(file.try_clone()?)
}

#[derive(Default)]
pub struct Recovery {
    pub drafts: Vec<PathBuf>,
    pub unreadable: usize,
    pub kept: usize,
}

/// Only machine fields, with bounded probe output. Media stays on disk.
pub fn probe(path: &Path) -> Result<Metadata> {
    let output = Command::new("/usr/bin/ffprobe")
        .env("LC_ALL", "C")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate:format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !output.status.success() || output.stdout.len() > 4096 {
        bail!("recording is unreadable");
    }
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let video = value["streams"][0]
        .as_object()
        .context("recording has no video")?;
    let width = video["width"].as_u64().context("video has no width")?;
    let height = video["height"].as_u64().context("video has no height")?;
    let rate = video["r_frame_rate"]
        .as_str()
        .context("video has no frame rate")?;
    let (num, den) = rate.split_once('/').context("invalid video frame rate")?;
    let fps = num.parse::<f64>()? / den.parse::<f64>()?;
    let seconds = value["format"]["duration"]
        .as_str()
        .context("video has no duration")?
        .parse::<f64>()?;
    if !(2..=16384).contains(&width)
        || !(2..=16384).contains(&height)
        || !fps.is_finite()
        || fps <= 0.0
        || !seconds.is_finite()
        || seconds <= 0.0
        || seconds * 1000.0 >= (i64::MAX / 1000) as f64
    {
        bail!("recording metadata is unreadable");
    }
    let inode = fs::symlink_metadata(path)?;
    if !inode.is_file() {
        bail!("recording is not a regular file");
    }
    Ok(Metadata {
        version: 3,
        width: width as u32,
        height: height as u32,
        frames_per_second: fps.round().clamp(1.0, 60.0) as u32,
        duration_millis: (seconds * 1000.0).round().max(1.0) as u64,
        quality: "balanced".into(),
        audio_lost: vec![],
        microphone: false,
        system: false,
        device: inode.dev(),
        inode: inode.ino(),
    })
}

/// Build one native PCM/video join for both normal finishing and recovery, in
/// this process's environment and directory. The media are named by path, or
/// by a slot the caller hands their descriptors over at.
pub fn join_command(
    video: ChildValue,
    audio: &[ChildValue],
    millis: u64,
    output: ChildValue,
) -> Result<ChildCommand<'static>> {
    let duration = format!("{}.{:03}", millis / 1000, millis % 1000);
    let filter=match audio.len() {
        1=>format!("[1:a]apad,atrim=duration={duration}[a]"),
        2=>format!("[1:a]volume=0.70,apad,atrim=duration={duration}[m];[2:a]volume=0.70,apad,atrim=duration={duration}[s];[m][s]amix=inputs=2:duration=longest:dropout_transition=0:normalize=0[a]"),
        _=>bail!("a recording has one or two selected sound sources"),
    };
    let mut command = ChildCommand::new(Program::path("/usr/bin/ffmpeg"));
    command
        .envs(std::env::vars_os())
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        .current_dir(".")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(video);
    for path in audio {
        command
            .args(["-f", "s16le", "-ar", "48000", "-ac", "2", "-i"])
            .arg(path.clone());
    }
    command
        .args([
            "-filter_complex",
            &filter,
            "-map",
            "0:v:0",
            "-map",
            "[a]",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-t",
            &duration,
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
            "-y",
        ])
        .arg(output);
    Ok(command)
}

fn join_sound(room: &Path, video: &Path, metadata: &mut Metadata) -> Result<PathBuf> {
    metadata.microphone = room.join("microphone.pcm").is_file();
    metadata.system = room.join("system.pcm").is_file();
    for name in ["microphone.pcm", "system.pcm"] {
        if fs::symlink_metadata(room.join(name))
            .is_ok_and(|m| m.is_file() && (1..4).contains(&m.len()))
        {
            bail!("incomplete sound working file is kept");
        }
    }
    let audio = ["microphone.pcm", "system.pcm"]
        .into_iter()
        .filter_map(|name| {
            let path = room.join(name);
            fs::symlink_metadata(&path)
                .ok()
                .filter(|m| m.is_file() && m.len() >= 4)
                .map(|_| path)
        })
        .collect::<Vec<_>>();
    if audio.is_empty() {
        return Ok(video.to_path_buf());
    }
    let output = room.join(format!("joined-{}.mp4", uuid::Uuid::new_v4()));
    let audio_names = audio.iter().map(ChildValue::from).collect::<Vec<_>>();
    let join = join_command(
        video.into(),
        &audio_names,
        metadata.duration_millis,
        (&output).into(),
    )?;
    let mut join = join.prepare()?;
    join.command()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = join.spawn()?.wait()?;
    if !status.success() {
        bail!("recovered sound could not be joined; working files are kept");
    }
    metadata.microphone = audio
        .iter()
        .any(|p| p.file_name() == Some(std::ffi::OsStr::new("microphone.pcm")));
    metadata.system = audio
        .iter()
        .any(|p| p.file_name() == Some(std::ffi::OsStr::new("system.pcm")));
    Ok(output)
}

fn completed_metadata(path: &Path) -> Option<Metadata> {
    use std::io::Read;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("json"))
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    let meta: Metadata = serde_json::from_slice(&bytes).ok()?;
    let inode = fs::symlink_metadata(path).ok()?;
    (inode.is_file()
        && meta.version == 3
        && meta.width >= 2
        && meta.height >= 2
        && (1..=60).contains(&meta.frames_per_second)
        && meta.duration_millis > 0
        && inode.dev() == meta.device
        && inode.ino() == meta.inode)
        .then_some(meta)
}

pub fn recover(home: &Path) -> Result<Recovery> {
    let parent = directory(home);
    if !parent.exists() {
        return Ok(Recovery::default());
    }
    let mut component = home.to_path_buf();
    for part in [".local", "state", "seeddesk", "recordings"] {
        component.push(part);
        if !fs::symlink_metadata(&component)?.is_dir() {
            bail!("recording directory contains a link or a non-directory");
        }
    }
    if !parent.canonicalize()?.starts_with(home.canonicalize()?) {
        bail!("recording directory is outside the session home");
    }
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))?;
    let root = prepare_unfinished(&parent)?;
    let mut result = Recovery::default();
    let mut active = std::collections::HashSet::new();
    let mut recovered_inodes = std::collections::HashSet::new();
    // Legacy pre-unfinished/ audio had independent UUIDs; keep unreadable rather than guessing
    // video pairing.
    for entry in fs::read_dir(&parent)? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(b".capture-")
        {
            let leaf = entry.file_name();
            let name = leaf.to_string_lossy();
            fs::rename(entry.path(), root.join(name.trim_start_matches('.')))?;
        }
    }
    // Standalone leftovers also need a room so the same probe/recovery path
    // handles them. Keep unknown non-media leaves visibly where they are.
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.path().extension().is_some_and(|x| x == "mp4") {
            let room = root.join(uuid::Uuid::new_v4().to_string());
            DirBuilder::new().mode(0o700).create(&room)?;
            fs::rename(entry.path(), room.join("video.mp4"))?;
        }
    }
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            // Retain unknown leaves visibly, without treating them as absent.
            result.unreadable += 1;
            continue;
        }
        let room = entry.path();
        let Some(_owner) = lease(&room)? else {
            for file in fs::read_dir(&room)?.filter_map(|e| e.ok()) {
                if let Ok(inode) = file.metadata() {
                    active.insert((inode.dev(), inode.ino()));
                }
            }
            continue;
        };
        let destination = match read_destination_receipt(&room.join("destination.json")) {
            Ok(destination) => destination,
            Err(_) => {
                result.unreadable += 1;
                continue;
            }
        };
        let mut candidates = fs::read_dir(&room)?
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_type().is_ok_and(|t| t.is_file())
                    && e.path().extension().is_some_and(|x| x == "mp4")
            })
            .map(|e| e.path())
            .collect::<Vec<_>>();
        // Ignore partial/failed joined MP4s so they never supersede the longer raw video+PCM
        // prefix.
        let candidate = candidates
            .drain(..)
            .filter(|p| {
                let name = p.file_name().unwrap().to_string_lossy();
                !name.starts_with("tail.") && !name.starts_with("joined")
            })
            .filter_map(|path| probe(&path).ok().map(|metadata| (path, metadata)))
            .max_by_key(|(_, metadata)| metadata.duration_millis);
        let Some((video, mut metadata)) = candidate else {
            result.unreadable += 1;
            continue;
        };
        let source = match join_sound(&room, &video, &mut metadata) {
            Ok(path) => path,
            Err(_) => {
                result.kept += 1;
                continue;
            }
        };
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&source)?;
        let output = parent.join(format!(".draft-recovered-{}.mp4", uuid::Uuid::new_v4()));
        // Keep the source until Save has a completion record, even on full disk.
        if fs::hard_link(&source, &output).is_err() {
            result.kept += 1;
            continue;
        }
        if let Some(destination) = &destination {
            if retain_video_destination(home, &output, destination).is_err() {
                let _ = fs::remove_file(&output);
                result.kept += 1;
                continue;
            }
        }
        let inode = file.metadata()?;
        metadata.device = inode.dev();
        metadata.inode = inode.ino();
        if write_sidecar(&output, &metadata).is_err() {
            let _ = fs::remove_file(&output);
            result.kept += 1;
            continue;
        }
        result.drafts.push(output);
        for entry in fs::read_dir(&room)?.filter_map(|entry| entry.ok()) {
            if let Ok(inode) = fs::symlink_metadata(entry.path()) {
                if inode.is_file() {
                    recovered_inodes.insert((inode.dev(), inode.ino()));
                }
            }
        }
        // Sidecar now makes the completed copy discoverable on every restart.
        let _ = fs::remove_dir_all(&room);
    }
    // A finished but unsaved draft is also counted, including old sessions.
    for entry in fs::read_dir(&parent)? {
        let path = entry?.path();
        if !path
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().starts_with(b".draft-"))
            || path.extension().is_none_or(|x| x != "mp4")
            || result.drafts.contains(&path)
        {
            continue;
        }
        let inode = fs::symlink_metadata(&path)?;
        if active.contains(&(inode.dev(), inode.ino())) {
            continue;
        }
        if recovered_inodes.contains(&(inode.dev(), inode.ino()))
            || result.drafts.iter().any(|draft| {
                fs::symlink_metadata(draft)
                    .is_ok_and(|m| m.dev() == inode.dev() && m.ino() == inode.ino())
            })
        {
            // A sidecar failure left another name for this exact inode. The
            // recovered draft above now owns it durably.
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(path.with_extension("json"));
            let _ = fs::remove_file(video_destination_receipt(&path));
            continue;
        }
        if completed_metadata(&path).is_some() {
            result.drafts.push(path);
        } else if path.with_extension("json").exists() {
            result.unreadable += 1;
        } else if let Ok(metadata) = probe(&path) {
            if write_sidecar(&path, &metadata).is_ok() {
                result.drafts.push(path);
            } else {
                result.kept += 1;
            }
        } else if fs::metadata(&path).is_ok_and(|m| m.len() > 0) {
            result.unreadable += 1;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod destination_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn configured(home: &Path, config: &Path, document: &str) -> VideoDestination {
        fs::create_dir_all(config).unwrap();
        seeddesk_atomic_file::write(config.join("user-dirs.dirs"), document).unwrap();
        resolve_video_destination_in(home, config).unwrap()
    }

    #[test]
    fn shared_user_directory_parser_keeps_first_match_and_home_path_bytes() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let home = PathBuf::from(OsString::from_vec(b"/home/person-\xff".to_vec()));
        assert_eq!(
            crate::base_directories::user_dir_in(
                &home,
                "XDG_VIDEOS_DIR=\"$HOME/Films\"",
                "XDG_VIDEOS_DIR"
            ),
            Some(home.join("Films")),
        );
        assert_eq!(
            crate::base_directories::user_dir_in(
                &home,
                "XDG_VIDEOS_DIR=\"$HOME/\"",
                "XDG_VIDEOS_DIR"
            ),
            Some(home.clone()),
            "the parser leaves HOME suppression and fallback to its caller",
        );
        assert_eq!(
            crate::base_directories::user_dir_in(
                &home,
                "XDG_VIDEOS_DIR=\"$(echo /tmp)\"\nXDG_VIDEOS_DIR=\"/later\"",
                "XDG_VIDEOS_DIR"
            ),
            None,
            "the first matching entry is authoritative; no shell syntax runs",
        );
        assert_eq!(
            crate::base_directories::user_dir_in(
                &home,
                " # XDG_VIDEOS_DIR=\"/ignored\"\n XDG_VIDEOS_DIR = \"/media/Films\" ",
                "XDG_VIDEOS_DIR"
            ),
            Some(PathBuf::from("/media/Films")),
        );
    }

    #[test]
    fn configured_video_library_matches_places_selection() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        fs::create_dir(&home).unwrap();
        let config = root.path().join("settings");
        let destination = configured(
            &home,
            &config,
            "# a comment\nXDG_VIDEOS_DIR=\"$HOME/Films\"\n",
        );
        assert_eq!(destination.path, home.join("Films"));
        assert!(destination.open().unwrap().metadata().unwrap().is_dir());
        assert!(!home.join("Videos").exists());
        let external = root.path().join("Library");
        let destination = configured(
            &home,
            &config,
            &format!("XDG_VIDEOS_DIR=\"{}\"\n", external.display()),
        );
        assert_eq!(destination.path, external);
        for document in [
            "",
            "XDG_VIDEOS_DIR=\"$HOME/\"",
            "XDG_VIDEOS_DIR=\"$(echo /tmp)\"",
        ] {
            assert_eq!(
                configured(&home, &config, document).path,
                home.join("Videos")
            );
        }
    }

    #[test]
    fn configured_video_library_refuses_traversal_missing_ancestors_and_unreadable_settings() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let config = home.join("config");
        fs::create_dir(&config).unwrap();
        fs::create_dir(home.join("real")).unwrap();
        for (value, reason) in [
            ("$HOME/missing/Films", VideoFolderReason::Unreachable),
            ("$HOME/real/../Films", VideoFolderReason::Unusable),
            ("/", VideoFolderReason::Unusable),
        ] {
            seeddesk_atomic_file::write(
                config.join("user-dirs.dirs"),
                format!("XDG_VIDEOS_DIR=\"{value}\"\n"),
            )
            .unwrap();
            let error = resolve_video_destination_in(home, &config).unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<VideoFolderProblem>()
                    .map(|problem| problem.reason),
                Some(reason),
                "{value}"
            );
        }
        fs::remove_file(config.join("user-dirs.dirs")).unwrap();
        symlink(home.join("real"), config.join("user-dirs.dirs")).unwrap();
        let error = resolve_video_destination_in(home, &config).unwrap_err();
        assert_eq!(
            error.downcast_ref::<VideoFolderProblem>(),
            Some(&VideoFolderProblem::new(
                &config.join("user-dirs.dirs"),
                VideoFolderReason::SettingsUnreadable
            ))
        );
    }

    /// The library, a folder above it, the configuration path and HOME itself
    /// may each be a link the person set; admission records the link-free
    /// target, and a link changed afterwards redirects nothing.
    #[test]
    fn linked_video_libraries_are_resolved_once_and_then_held() {
        let root = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(root.path()).unwrap();
        let home = root.join("home");
        let disk = root.join("disk");
        fs::create_dir_all(disk.join("Films")).unwrap();
        fs::create_dir(&home).unwrap();

        symlink(disk.join("Films"), home.join("Videos")).unwrap();
        let destination = resolve_video_destination_in(&home, &home.join("settings")).unwrap();
        assert_eq!(destination.path, disk.join("Films"));
        assert!(destination.contains_saved_path(&disk.join("Films/recording.mp4")));
        fs::create_dir(root.join("elsewhere")).unwrap();
        fs::remove_file(home.join("Videos")).unwrap();
        symlink(root.join("elsewhere"), home.join("Videos")).unwrap();
        let held = destination.open().unwrap().metadata().unwrap();
        assert_eq!(
            (held.dev(), held.ino()),
            (destination.device, destination.inode),
            "the admitted library stays the one the link named at admission",
        );

        symlink(&disk, home.join("data")).unwrap();
        let config = disk.join("config");
        fs::create_dir(&config).unwrap();
        symlink(&config, home.join("linked-config")).unwrap();
        seeddesk_atomic_file::write(
            config.join("user-dirs.dirs"),
            "XDG_VIDEOS_DIR=\"$HOME/data/Recordings\"\n",
        )
        .unwrap();
        let destination = resolve_video_destination_in(&home, &home.join("linked-config")).unwrap();
        assert_eq!(destination.path, disk.join("Recordings"));
        assert!(
            disk.join("Recordings").is_dir(),
            "the missing leaf is created at the target"
        );
        assert!(destination.open().is_ok());

        symlink(&home, root.join("linked-home")).unwrap();
        let linked_home = root.join("linked-home");
        fs::remove_file(home.join("Videos")).unwrap();
        fs::create_dir_all(directory(&linked_home)).unwrap();
        let draft = directory(&linked_home).join(".draft-linked.mp4");
        let destination = admit_video_destination(&linked_home, &draft).unwrap();
        assert_eq!(destination.path, home.join("Videos"));
        assert_eq!(
            video_destination_for_draft(&linked_home, &draft).unwrap(),
            destination
        );
        let scratch = Scratch::new_in(&directory(&linked_home), "video.mp4").unwrap();
        scratch.retain_destination(&destination).unwrap();
        assert_eq!(
            read_destination_receipt(&scratch.room().join("destination.json")).unwrap(),
            Some(destination.clone())
        );

        fs::rename(&destination.path, home.join("OriginalVideos")).unwrap();
        fs::create_dir(&destination.path).unwrap();
        assert!(destination.open().is_err());
    }

    #[test]
    fn an_unusable_video_folder_leaves_its_reason_and_folder_for_the_desktop() {
        let root = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(root.path()).unwrap();
        symlink(home.join("unplugged-disk/Videos"), home.join("Videos")).unwrap();
        fs::create_dir_all(directory(&home)).unwrap();
        let draft = directory(&home).join(".draft-refused.mp4");
        let error = admit_video_destination(&home, &draft).unwrap_err();
        let expected = VideoFolderProblem::new(&home.join("Videos"), VideoFolderReason::BrokenLink);
        assert_eq!(error.downcast_ref::<VideoFolderProblem>(), Some(&expected));
        assert!(
            !format!("{error:#}").contains(home.to_str().unwrap()),
            "error chains stay content-free"
        );
        assert!(!video_destination_receipt(&draft).exists());
        let problem = take_video_folder_problem(&home, &draft).unwrap();
        assert_eq!(problem, expected);
        assert_eq!(
            problem.explanation(),
            format!(
                "Recording could not start. The video folder {}, or a folder on the way to it, is a link to a place that does not exist.",
                home.join("Videos").display()
            )
        );
        assert_eq!(
            take_video_folder_problem(&home, &draft),
            None,
            "taking it removes it"
        );
        assert_eq!(
            take_video_folder_problem(&home, &home.join(".draft-outside.mp4")),
            None
        );
    }

    #[test]
    fn admitted_video_library_survives_configuration_changes_and_refuses_replacement() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let config = home.join("settings");
        let destination = configured(home, &config, "XDG_VIDEOS_DIR=\"$HOME/Films\"");
        fs::create_dir_all(directory(home)).unwrap();
        let draft = directory(home).join(".draft-admitted.mp4");
        retain_video_destination(home, &draft, &destination).unwrap();
        configured(home, &config, "XDG_VIDEOS_DIR=\"$HOME/Other\"");
        let retained = video_destination_for_draft(home, &draft).unwrap();
        assert_eq!(retained, destination);
        assert!(retained.contains_saved_path(&home.join("Films/recording.mp4")));
        assert!(!retained.contains_saved_path(&home.join("Other/recording.mp4")));
        assert!(retain_video_destination(home, &draft, &destination).is_err());
        fs::rename(&destination.path, home.join("OriginalFilms")).unwrap();
        fs::create_dir(&destination.path).unwrap();
        assert!(retained.open().is_err());
        fs::remove_dir(&destination.path).unwrap();
        symlink(home.join("OriginalFilms"), &destination.path).unwrap();
        assert!(retained.open().is_err());
    }

    #[test]
    fn a_missing_video_library_is_created_as_an_ordinary_folder() {
        const TEST: &str =
            "recording_store::destination_tests::a_missing_video_library_is_created_as_an_ordinary_folder";
        const MASK: &str = "SEEDDESK_TEST_VIDEO_LIBRARY_UMASK";
        let Ok(mask) = std::env::var(MASK) else {
            // umask is process-wide: each mask is applied alone in a child.
            for mask in ["022", "077"] {
                let child = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", TEST])
                    .env(MASK, mask)
                    .output()
                    .unwrap();
                let report = String::from_utf8_lossy(&child.stdout);
                assert!(
                    child.status.success() && report.contains("1 passed"),
                    "umask {mask}: {report}"
                );
            }
            return;
        };
        // SAFETY: umask only replaces this child process's creation mask.
        unsafe { libc::umask(u32::from_str_radix(&mask, 8).unwrap()) };
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let destination = resolve_video_destination_in(home, &home.join("settings")).unwrap();
        assert_eq!(destination.path, home.join("Videos"));
        let expected = if mask == "022" { 0o755 } else { 0o700 };
        assert_eq!(
            fs::metadata(&destination.path).unwrap().mode() & 0o777,
            expected
        );
    }

    #[test]
    fn legacy_drafts_keep_the_original_library_and_invalid_receipts_do_not_fall_back() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        fs::create_dir_all(directory(home)).unwrap();
        let draft = directory(home).join(".draft-legacy.mp4");
        assert_eq!(
            video_destination_for_draft(home, &draft).unwrap().path,
            home.join("Videos")
        );
        seeddesk_atomic_file::write(video_destination_receipt(&draft), b"unreadable").unwrap();
        assert!(video_destination_for_draft(home, &draft).is_err());
        assert!(video_destination_for_draft(home, &home.join(".draft-outside.mp4")).is_err());
    }

    #[test]
    fn unfinished_media_keeps_the_exact_admission_receipt() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let destination = configured(home, &home.join("config"), "XDG_VIDEOS_DIR=\"$HOME/Films\"");
        fs::create_dir_all(directory(home)).unwrap();
        let scratch = Scratch::new_in(&directory(home), "video.mp4").unwrap();
        scratch.retain_destination(&destination).unwrap();
        assert_eq!(
            read_destination_receipt(&scratch.room().join("destination.json")).unwrap(),
            Some(destination)
        );
        assert!(scratch
            .retain_destination(&configured(
                home,
                &home.join("config"),
                "XDG_VIDEOS_DIR=\"$HOME/Other\""
            ))
            .is_err());
    }
}

//! Saved SeedDesk builds: canonical hashing, strict metadata schemas, lock
//! discipline, and 4-state host root-state inspection.
//!
//! Each saved build is a self-contained directory under
//! `~/.local/share/seeddesk/runtime/installations/<saved_build_id>/` paired with a
//! root-owned archive under `/var/lib/seeddesk/root-states/<root_state_id>/`.
//! User space never writes to `/var/lib/seeddesk/` directly and shares no
//! implementation files with `root/`.

use crate::{
    canonical_build::{MAX_KEPT_BUILD_BYTES, MAX_KEPT_BUILD_ENTRIES, MAX_KEPT_BUILD_FILE_BYTES},
    clock,
    desktop_protocol::validate_build_identity,
    digest,
    locations::{self, RuntimeLocations},
    lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockAttempt, LockMode},
    runtime_installation::{
        create_child_directory, descriptor_path, open_child_directory, open_directory,
        prepare_storage, write_private_file,
    },
    runtime_trust::{verify_entry, RuntimeEntry},
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_SAVED_BUILDS: usize = 10;
pub const SAVED_BUILD_JSON_NAME: &str = "saved-build.json";
pub const INCOMING_PREFIX: &str = ".incoming-";
pub const EVICTING_PREFIX: &str = ".evicting-";
pub const SPLIT_BRAIN_PREFIX: &str = "SeedDesk root state changed while switching saved builds:";
pub const MAX_METADATA_BYTES: u64 = 128 * 1024;
pub const MAX_COMMIT_SUBJECT_BYTES: usize = 256;
pub const MAX_ROOT_STATE_ID_BYTES: u64 = 128;

const USER_RUNTIME_HASH_DOMAIN: &[u8] = b"seeddesk-user-runtime-v1\0";
const SAVED_BUILD_ID_DOMAIN: &[u8] = b"seeddesk-saved-build-v1\0";
const SESSION_PROGRAM_RELATIVE: &str = "session/seeddesk-session";
const EXCLUDED_ARTIFACT_TOP_LEVEL: &[&str] = &[
    locations::ACCOUNT_ARTIFACT_NONCE_NAME,
    ".rollback-predecessor",
    locations::ACCOUNT_SAVED_BUILD_META_NAME,
    "active-applications",
    "generation-snapshots",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Acceptance {
    Gated,
    Ungated,
    Dirty,
    Unknown,
}

impl Acceptance {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gated => "gated",
            Self::Ungated => "ungated",
            Self::Dirty => "dirty",
            Self::Unknown => "unknown",
        }
    }
}

/// Caller-supplied build provenance written into `artifact/.saved-build-meta.json`
/// after staged artifact validation succeeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedBuildMetaInput {
    pub build_id: String,
    pub commit_subject: String,
    pub acceptance: Acceptance,
    pub spoken_login_contracts: Option<Vec<u32>>,
}

impl SavedBuildMetaInput {
    #[must_use]
    pub fn from_saved_build(saved_build: &SavedBuildRecord) -> Self {
        Self {
            build_id: saved_build.build_id.clone(),
            commit_subject: saved_build.commit_subject.clone(),
            acceptance: saved_build.acceptance,
            spoken_login_contracts: Some(saved_build.spoken_login_contracts.clone()),
        }
    }
}

/// Active build metadata sidecar at `artifact/.saved-build-meta.json` (`0600`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedBuildMeta {
    pub version: u32,
    pub user_runtime_hash: String,
    pub build_id: String,
    pub commit_subject: String,
    pub acceptance: Acceptance,
    pub spoken_login_contracts: Vec<u32>,
}

impl SavedBuildMeta {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "unsupported saved build metadata version"
        );
        ensure!(
            is_valid_hex64(&self.user_runtime_hash),
            "saved build metadata has invalid user_runtime_hash"
        );
        validate_build_identity(&self.build_id)?;
        ensure!(
            self.build_id != crate::build_identity::UNIDENTIFIED_BUILD_ID,
            "saved build metadata cannot carry an unidentified build"
        );
        ensure!(
            self.commit_subject.len() <= MAX_COMMIT_SUBJECT_BYTES
                && !self.commit_subject.chars().any(char::is_control),
            "saved build metadata has invalid commit_subject"
        );
        validate_sorted_contracts(&self.spoken_login_contracts)?;
        Ok(())
    }
}

/// Persisted saved build metadata at `installations/<saved_build_id>/saved-build.json` (`0600`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedBuildRecord {
    pub version: u32,
    pub saved_build_id: String,
    pub user_runtime_hash: String,
    pub root_state_id: String,
    pub first_ran_at: String,
    pub last_ran_at: String,
    pub build_id: String,
    pub commit_subject: String,
    pub acceptance: Acceptance,
    pub spoken_login_contracts: Vec<u32>,
}

impl SavedBuildRecord {
    pub fn validate(&self, expected_saved_build_id: Option<&str>) -> Result<()> {
        ensure!(self.version == 1, "unsupported saved build record version");
        ensure!(
            is_valid_hex64(&self.saved_build_id),
            "saved build record has invalid saved_build_id"
        );
        if let Some(expected) = expected_saved_build_id {
            ensure!(
                self.saved_build_id == expected,
                "saved build record saved_build_id does not match its directory name"
            );
        }
        ensure!(
            is_valid_hex64(&self.user_runtime_hash),
            "saved build record has invalid user_runtime_hash"
        );
        ensure!(
            is_valid_root_state_id(&self.root_state_id),
            "saved build record has invalid root_state_id"
        );
        let expected = compute_saved_build_id(&self.user_runtime_hash, &self.root_state_id)?;
        ensure!(
            self.saved_build_id == expected,
            "saved build record saved_build_id does not match its content digest"
        );
        ensure!(
            is_valid_timestamp(&self.first_ran_at) && is_valid_timestamp(&self.last_ran_at),
            "saved build record has invalid timestamps"
        );
        validate_build_identity(&self.build_id)?;
        ensure!(
            self.build_id != crate::build_identity::UNIDENTIFIED_BUILD_ID,
            "saved build record cannot carry an unidentified build"
        );
        ensure!(
            self.commit_subject.len() <= MAX_COMMIT_SUBJECT_BYTES
                && !self.commit_subject.chars().any(char::is_control),
            "saved build record has invalid commit_subject"
        );
        validate_sorted_contracts(&self.spoken_login_contracts)?;
        Ok(())
    }
}

/// Pin marker at `runtime/loaded-build.json` (`0600`) while a saved build was
/// explicitly loaded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadedBuild {
    pub version: u32,
    pub saved_build_id: String,
    pub user_runtime_hash: String,
    pub root_state_id: String,
    pub build_id: String,
    pub loaded_at: String,
}

impl LoadedBuild {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.version == 1, "unsupported loaded-build version");
        ensure!(
            is_valid_hex64(&self.saved_build_id),
            "loaded-build has invalid saved_build_id"
        );
        ensure!(
            is_valid_hex64(&self.user_runtime_hash),
            "loaded-build has invalid user_runtime_hash"
        );
        ensure!(
            is_valid_root_state_id(&self.root_state_id),
            "loaded-build has invalid root_state_id"
        );
        let expected = compute_saved_build_id(&self.user_runtime_hash, &self.root_state_id)?;
        ensure!(
            self.saved_build_id == expected,
            "loaded-build saved_build_id does not match user_runtime_hash and root_state_id"
        );
        validate_build_identity(&self.build_id)?;
        ensure!(
            self.build_id != crate::build_identity::UNIDENTIFIED_BUILD_ID,
            "loaded-build has unidentified build_id"
        );
        ensure!(
            is_valid_timestamp(&self.loaded_at),
            "loaded-build has invalid loaded_at timestamp"
        );
        Ok(())
    }

    /// Whether this pin matches the active `(user_runtime_hash, root_state)` pair.
    /// `Pending` and `Unverified` root states never match any pin.
    #[must_use]
    pub fn matches(&self, active_user_hash: &str, root_state: &CurrentRootState) -> bool {
        if self.user_runtime_hash != active_user_hash {
            return false;
        }
        match root_state {
            CurrentRootState::Valid(root_id) => self.root_state_id == *root_id,
            CurrentRootState::Absent => self.root_state_id.is_empty(),
            CurrentRootState::Pending | CurrentRootState::Unverified(_) => false,
        }
    }
}

/// Persistent split-brain guard at `runtime/suppress-ready-record.json` (`0600`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuppressReadyRecord {
    pub version: u32,
    pub user_runtime_hash: String,
    pub root_state_id: String,
    pub previous_root_state_id: String,
}

impl SuppressReadyRecord {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "unsupported suppress-ready-record version"
        );
        ensure!(
            is_valid_hex64(&self.user_runtime_hash),
            "suppress-ready-record has invalid user_runtime_hash"
        );
        ensure!(
            is_valid_hex64(&self.root_state_id),
            "suppress-ready-record has invalid root_state_id"
        );
        ensure!(
            self.previous_root_state_id.is_empty()
                || self.previous_root_state_id == "pending"
                || is_valid_hex64(&self.previous_root_state_id),
            "suppress-ready-record has invalid previous_root_state_id"
        );
        Ok(())
    }

    #[must_use]
    pub fn matches(&self, active_user_hash: &str, root_state: &CurrentRootState) -> bool {
        self.user_runtime_hash == active_user_hash
            && matches!(root_state, CurrentRootState::Valid(root_id) if *root_id == self.root_state_id)
    }

    #[must_use]
    pub fn matches_pair(&self, user_runtime_hash: &str, root_state_id: &str) -> bool {
        self.user_runtime_hash == user_runtime_hash && self.root_state_id == root_state_id
    }
}

/// Protected 4-state reading of `/var/lib/seeddesk/current-root-state-id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CurrentRootState {
    Absent,
    Pending,
    Valid(String),
    Unverified(String),
}

impl CurrentRootState {
    /// Whether live host root state matches `expected_root_state_id` (`""` for
    /// `Absent`, or an exact 64-hex ID for `Valid`). `Pending` and `Unverified`
    /// never match anything.
    #[must_use]
    pub fn matches_expected(&self, expected_root_state_id: &str) -> bool {
        match self {
            Self::Absent => expected_root_state_id.is_empty(),
            Self::Valid(id) => !expected_root_state_id.is_empty() && id == expected_root_state_id,
            Self::Pending | Self::Unverified(_) => false,
        }
    }
}

#[must_use]
pub fn is_valid_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[must_use]
pub fn is_valid_hex40(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[must_use]
pub fn is_valid_hex32(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[must_use]
pub fn is_valid_root_state_id(value: &str) -> bool {
    value.is_empty() || is_valid_hex64(value)
}

#[must_use]
pub fn is_valid_previous_root_state_id(value: &str) -> bool {
    value.is_empty() || value == "pending" || is_valid_hex64(value)
}

fn parse_two_digits(bytes: &[u8]) -> Option<u8> {
    if bytes.len() != 2 || !bytes[0].is_ascii_digit() || !bytes[1].is_ascii_digit() {
        return None;
    }
    Some((bytes[0] - b'0') * 10 + (bytes[1] - b'0'))
}

fn is_valid_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 20
        || !bytes[0..4].iter().all(u8::is_ascii_digit)
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return false;
    }
    let Some(month) = parse_two_digits(&bytes[5..7]) else {
        return false;
    };
    let Some(day) = parse_two_digits(&bytes[8..10]) else {
        return false;
    };
    let Some(hour) = parse_two_digits(&bytes[11..13]) else {
        return false;
    };
    let Some(minute) = parse_two_digits(&bytes[14..16]) else {
        return false;
    };
    let Some(second) = parse_two_digits(&bytes[17..19]) else {
        return false;
    };
    (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour <= 23
        && minute <= 59
        && second <= 60
}

#[must_use]
pub fn sanitize_commit_subject(raw: &str) -> String {
    let first_line = raw.lines().next().unwrap_or("");
    let cleaned: String = first_line
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    if cleaned.len() <= MAX_COMMIT_SUBJECT_BYTES {
        return cleaned;
    }
    let end = cleaned
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= MAX_COMMIT_SUBJECT_BYTES)
        .last()
        .unwrap_or(0);
    cleaned[..end].trim_end().to_owned()
}

pub fn normalize_spoken_login_contracts(contracts: &[u32]) -> Result<Vec<u32>> {
    ensure!(
        !contracts.is_empty(),
        "spoken_login_contracts must not be empty"
    );
    let mut normalized = Vec::with_capacity(contracts.len());
    for &version in contracts {
        ensure!(
            version > 0,
            "spoken_login_contracts entries must be positive"
        );
        normalized.push(version);
    }
    normalized.sort_unstable();
    normalized.dedup();
    Ok(normalized)
}

pub fn validate_sorted_contracts(contracts: &[u32]) -> Result<()> {
    ensure!(
        !contracts.is_empty(),
        "spoken_login_contracts must not be empty"
    );
    let mut previous = 0u32;
    for &version in contracts {
        ensure!(
            version > previous,
            "spoken_login_contracts must be strictly sorted positive integers"
        );
        previous = version;
    }
    Ok(())
}

pub fn format_utc_rfc3339(time: SystemTime) -> Result<String> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .context("system time precedes Unix epoch")?;
    let seconds =
        libc::time_t::try_from(duration.as_secs()).context("system time overflows libc::time_t")?;
    // SAFETY: `tm` is plain zeroed C data filled by `gmtime_r` without consulting TZ.
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    // SAFETY: both pointers reference live local values of the expected C types.
    let converted = unsafe { libc::gmtime_r(&raw const seconds, &raw mut tm) };
    ensure!(!converted.is_null(), "gmtime_r failed to format UTC time");
    Ok(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    ))
}

pub fn now_utc_rfc3339() -> Result<String> {
    format_utc_rfc3339(clock::wall())
}

pub fn compute_saved_build_id(user_runtime_hash: &str, root_state_id: &str) -> Result<String> {
    ensure!(
        is_valid_hex64(user_runtime_hash),
        "compute_saved_build_id requires a 64-hex user_runtime_hash"
    );
    ensure!(
        is_valid_root_state_id(root_state_id),
        "compute_saved_build_id requires an empty or 64-hex root_state_id"
    );
    let mut hasher = Sha256::new();
    hasher.update(SAVED_BUILD_ID_DOMAIN);
    hasher.update(user_runtime_hash.as_bytes());
    hasher.update(b"\0");
    hasher.update(root_state_id.as_bytes());
    Ok(digest::hex(hasher.finalize()))
}

#[must_use]
pub fn is_excluded_artifact_path(relative_posix: &str) -> bool {
    if relative_posix == SESSION_PROGRAM_RELATIVE {
        return true;
    }
    let top = relative_posix.split('/').next().unwrap_or("");
    EXCLUDED_ARTIFACT_TOP_LEVEL.contains(&top)
}

/// Entries must be fed in UTF-8 POSIX str::cmp order to match
/// root/saved_builds/cli.py::compute_clean_artifact_hash.
pub struct UserRuntimeHasher {
    hasher: Sha256,
    last_path: Option<String>,
}

impl Default for UserRuntimeHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl UserRuntimeHasher {
    #[must_use]
    pub fn new() -> Self {
        let mut hasher = Sha256::new();
        hasher.update(USER_RUNTIME_HASH_DOMAIN);
        Self {
            hasher,
            last_path: None,
        }
    }

    pub fn update_reader(
        &mut self,
        relative_posix: &str,
        byte_len: u64,
        executable: bool,
        mut reader: impl Read,
    ) -> Result<()> {
        self.begin_entry(relative_posix, byte_len, executable)?;
        let mut buffer = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            total = total
                .checked_add(count as u64)
                .context("user runtime file size overflow")?;
            ensure!(
                total <= byte_len,
                "user runtime file {relative_posix} grew during hashing"
            );
            self.hasher.update(&buffer[..count]);
        }
        ensure!(
            total == byte_len,
            "user runtime file {relative_posix} length changed during hashing"
        );
        Ok(())
    }

    /// Uses pread (read_at) so shared open file description seek cursors are never moved.
    pub fn update_file_at(
        &mut self,
        relative_posix: &str,
        byte_len: u64,
        executable: bool,
        file: &File,
    ) -> Result<()> {
        self.begin_entry(relative_posix, byte_len, executable)?;
        let mut buffer = [0u8; 64 * 1024];
        let mut offset = 0u64;
        while offset < byte_len {
            let remaining = usize::try_from((byte_len - offset).min(buffer.len() as u64))
                .expect("bounded chunk length");
            let count = file.read_at(&mut buffer[..remaining], offset)?;
            ensure!(
                count > 0,
                "user runtime file {relative_posix} truncated during hashing"
            );
            self.hasher.update(&buffer[..count]);
            offset += count as u64;
        }
        let mut extra = [0u8; 1];
        ensure!(
            file.read_at(&mut extra, byte_len)? == 0,
            "user runtime file {relative_posix} grew during hashing"
        );
        Ok(())
    }

    fn begin_entry(&mut self, relative_posix: &str, byte_len: u64, executable: bool) -> Result<()> {
        ensure!(
            !relative_posix.is_empty() && !is_excluded_artifact_path(relative_posix),
            "cannot hash excluded or empty artifact path {relative_posix:?}"
        );
        if let Some(previous) = &self.last_path {
            ensure!(
                previous.as_str() < relative_posix,
                "user runtime hash entries must be strictly sorted by UTF-8 POSIX path"
            );
        }
        self.last_path = Some(relative_posix.to_owned());
        self.hasher.update(relative_posix.as_bytes());
        self.hasher.update(b"\0");
        self.hasher.update(byte_len.to_le_bytes());
        self.hasher.update([u8::from(executable)]);
        Ok(())
    }

    #[must_use]
    pub fn finish(self) -> String {
        digest::hex(self.hasher.finalize())
    }
}

/// Compute the canonical `seeddesk-user-runtime-v1` hash over an open-file map
/// without mutating any file descriptor's seek position.
pub fn hash_open_files(files: &BTreeMap<PathBuf, File>) -> Result<String> {
    ensure!(!files.is_empty(), "user runtime file set is empty");
    let mut ordered = Vec::with_capacity(files.len());
    for (relative, file) in files {
        validate_relative_artifact_path(relative)?;
        let posix = relative
            .to_str()
            .context("user runtime artifact path must be valid UTF-8")?;
        ensure!(
            !is_excluded_artifact_path(posix),
            "excluded artifact path {posix} cannot be part of user_runtime_hash"
        );
        ordered.push((posix, file));
    }
    ordered.sort_by(|left, right| left.0.cmp(right.0));
    let mut hasher = UserRuntimeHasher::new();
    for (posix, file) in ordered {
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= MAX_KEPT_BUILD_FILE_BYTES,
            "user runtime entry {posix} must be a bounded regular file"
        );
        hasher.update_file_at(posix, metadata.len(), metadata.mode() & 0o111 != 0, file)?;
    }
    Ok(hasher.finish())
}

fn validate_relative_artifact_path(relative: &Path) -> Result<()> {
    ensure!(
        !relative.as_os_str().is_empty()
            && !relative.is_absolute()
            && relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "unsafe account artifact relative path {}",
        relative.display()
    );
    Ok(())
}

/// Open every clean installable regular file below an already-pinned artifact
/// directory descriptor, excluding live/per-install metadata and refusing
/// symlinks, foreign owners, or extra hard links.
pub fn open_clean_artifact_files(
    artifact_dir: &File,
    expected_uid: u32,
) -> Result<BTreeMap<PathBuf, File>> {
    let root_meta = artifact_dir.metadata()?;
    ensure!(
        root_meta.is_dir() && root_meta.uid() == expected_uid && root_meta.mode() & 0o022 == 0,
        "artifact directory has unsafe ownership or permissions"
    );
    let mut files = BTreeMap::new();
    let mut total_bytes = 0u64;
    collect_clean_artifact_files(
        artifact_dir,
        Path::new(""),
        expected_uid,
        0,
        &mut total_bytes,
        &mut files,
    )?;
    ensure!(
        !files.is_empty(),
        "artifact directory holds no payload files"
    );
    Ok(files)
}

fn collect_clean_artifact_files(
    directory: &File,
    prefix: &Path,
    expected_uid: u32,
    depth: usize,
    total_bytes: &mut u64,
    files: &mut BTreeMap<PathBuf, File>,
) -> Result<()> {
    ensure!(
        depth <= 16,
        "artifact directory exceeds maximum nesting depth"
    );
    let mut names = Vec::new();
    for entry in fs::read_dir(descriptor_path(directory))? {
        let entry = entry?;
        names.push(entry.file_name());
    }
    names.sort();
    for name in names {
        let Some(name_str) = name.to_str() else {
            bail!("artifact directory contains a non-UTF-8 entry");
        };
        if prefix.as_os_str().is_empty() && EXCLUDED_ARTIFACT_TOP_LEVEL.contains(&name_str) {
            continue;
        }
        let relative = if prefix.as_os_str().is_empty() {
            PathBuf::from(name_str)
        } else {
            prefix.join(name_str)
        };
        let posix = relative
            .to_str()
            .context("artifact path must be valid UTF-8")?
            .to_owned();
        if posix == SESSION_PROGRAM_RELATIVE {
            continue;
        }
        let stat = fstatat_nofollow(directory.as_raw_fd(), &name)?;
        let file_type = stat.st_mode & libc::S_IFMT;
        ensure!(
            file_type != libc::S_IFLNK,
            "artifact entry {posix} must not be a symlink"
        );
        ensure!(
            stat.st_uid == expected_uid && stat.st_mode & 0o022 == 0,
            "artifact entry {posix} has unsafe ownership or permissions"
        );
        if file_type == libc::S_IFDIR {
            let child = open_child_directory(directory, &name)?;
            let child_meta = child.metadata()?;
            ensure!(
                child_meta.is_dir()
                    && child_meta.uid() == expected_uid
                    && child_meta.mode() & 0o022 == 0,
                "artifact directory {posix} has unsafe ownership or permissions"
            );
            collect_clean_artifact_files(
                &child,
                &relative,
                expected_uid,
                depth + 1,
                total_bytes,
                files,
            )?;
        } else if file_type == libc::S_IFREG {
            ensure!(
                files.len() < MAX_KEPT_BUILD_ENTRIES,
                "artifact directory exceeds maximum entry count"
            );
            let file = open_regular_at(directory, &name, expected_uid, true)?;
            let meta = file.metadata()?;
            ensure!(
                meta.len() <= MAX_KEPT_BUILD_FILE_BYTES,
                "artifact file {posix} exceeds single-file size bound"
            );
            *total_bytes = total_bytes
                .checked_add(meta.len())
                .context("artifact payload byte total overflow")?;
            ensure!(
                *total_bytes <= MAX_KEPT_BUILD_BYTES,
                "artifact payload exceeds total size bound"
            );
            ensure!(
                files.insert(relative, file).is_none(),
                "duplicate artifact path {posix}"
            );
        } else {
            bail!("artifact entry {posix} has unsupported file type");
        }
    }
    Ok(())
}

/// Fallback clean-payload hash of an `artifact/` directory on disk.
pub fn hash_clean_artifact_dir(artifact_dir: &Path, expected_uid: u32) -> Result<String> {
    let dir = open_directory(artifact_dir)?;
    let files = open_clean_artifact_files(&dir, expected_uid)?;
    hash_open_files(&files)
}

/// Protected 4-state read of `/var/lib/seeddesk/current-root-state-id`.
#[must_use]
pub fn read_current_root_state() -> CurrentRootState {
    read_current_root_state_at(Path::new("/"), 0)
}

#[must_use]
pub fn read_current_root_state_at(host: &Path, root_owner: u32) -> CurrentRootState {
    let relative = locations::CURRENT_ROOT_STATE_ID_PATH.trim_start_matches('/');
    let rel_path = Path::new(relative);
    let Some(parent_rel) = rel_path.parent() else {
        return CurrentRootState::Unverified("invalid current-root-state-id location".into());
    };
    let Some(leaf_name) = rel_path.file_name() else {
        return CurrentRootState::Unverified("missing current-root-state-id leaf name".into());
    };
    let host_cstr = match CString::new(host.as_os_str().as_bytes()) {
        Ok(value) => value,
        Err(_) => return CurrentRootState::Unverified("host path contains NUL".into()),
    };
    // SAFETY: `host_cstr` is a valid NUL-terminated path; returned fd is immediately owned.
    let raw_host = unsafe {
        libc::open(
            host_cstr.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_host < 0 {
        let error = io::Error::last_os_error();
        return CurrentRootState::Unverified(format!("open host root: {error}"));
    }
    // SAFETY: `raw_host` is a freshly opened valid descriptor.
    let mut current_dir = unsafe { File::from_raw_fd(raw_host) };
    let host_stat = match fstat_fd(current_dir.as_raw_fd()) {
        Ok(stat) => stat,
        Err(error) => {
            return CurrentRootState::Unverified(format!("inspect host root: {error}"));
        }
    };
    if host_stat.st_mode & libc::S_IFMT != libc::S_IFDIR
        || host_stat.st_uid != root_owner
        || host_stat.st_mode & 0o022 != 0
    {
        return CurrentRootState::Unverified(
            "protected host root has unsafe ownership or mode".into(),
        );
    }
    for component in parent_rel.components() {
        let Component::Normal(name) = component else {
            return CurrentRootState::Unverified("unsafe root-state directory component".into());
        };
        let c_name = match CString::new(name.as_bytes()) {
            Ok(value) => value,
            Err(_) => {
                return CurrentRootState::Unverified("directory component contains NUL".into())
            }
        };
        // SAFETY: `O_PATH` allows traversing `0o711`/`0o111` root directories such as
        // `/var/lib/seeddesk` without listing permission while refusing symlinks.
        let fd = unsafe {
            libc::openat(
                current_dir.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                return CurrentRootState::Absent;
            }
            return CurrentRootState::Unverified(format!(
                "traverse {}: {error}",
                name.to_string_lossy()
            ));
        }
        // SAFETY: `fd` is a freshly opened valid descriptor.
        current_dir = unsafe { File::from_raw_fd(fd) };
        let stat = match fstat_fd(current_dir.as_raw_fd()) {
            Ok(stat) => stat,
            Err(error) => {
                return CurrentRootState::Unverified(format!(
                    "inspect {}: {error}",
                    name.to_string_lossy()
                ));
            }
        };
        if stat.st_mode & libc::S_IFMT != libc::S_IFDIR
            || stat.st_uid != root_owner
            || stat.st_mode & 0o022 != 0
        {
            return CurrentRootState::Unverified(format!(
                "protected directory {} has unsafe ownership or mode",
                name.to_string_lossy()
            ));
        }
    }
    let leaf_cstr = match CString::new(leaf_name.as_bytes()) {
        Ok(value) => value,
        Err(_) => return CurrentRootState::Unverified("leaf name contains NUL".into()),
    };
    // SAFETY: `leaf_cstr` is a valid NUL-terminated filename; `current_dir` is an open dirfd.
    let raw_file = unsafe {
        libc::openat(
            current_dir.as_raw_fd(),
            leaf_cstr.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if raw_file < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return CurrentRootState::Absent;
        }
        return CurrentRootState::Unverified(format!("open current-root-state-id: {error}"));
    }
    // SAFETY: `raw_file` is a freshly opened valid descriptor.
    let file = unsafe { File::from_raw_fd(raw_file) };
    let metadata = match file.metadata() {
        Ok(meta) => meta,
        Err(error) => {
            return CurrentRootState::Unverified(format!("inspect current-root-state-id: {error}"));
        }
    };
    if !metadata.is_file()
        || metadata.uid() != root_owner
        || metadata.mode() & 0o7777 != 0o644
        || metadata.nlink() != 1
        || metadata.len() > MAX_ROOT_STATE_ID_BYTES
    {
        return CurrentRootState::Unverified(
            "current-root-state-id has unsafe type, ownership, links, mode, or size".into(),
        );
    }
    let mut bytes = Vec::new();
    if let Err(error) = file
        .take(MAX_ROOT_STATE_ID_BYTES + 1)
        .read_to_end(&mut bytes)
    {
        return CurrentRootState::Unverified(format!("read current-root-state-id: {error}"));
    }
    if bytes.len() as u64 > MAX_ROOT_STATE_ID_BYTES {
        return CurrentRootState::Unverified("current-root-state-id grew past bound".into());
    }
    if bytes == b"pending\n" {
        return CurrentRootState::Pending;
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => {
            if let Some(id) = text.strip_suffix('\n') {
                if is_valid_hex64(id) {
                    return CurrentRootState::Valid(id.to_owned());
                }
            }
            CurrentRootState::Unverified("current-root-state-id has malformed content".into())
        }
        Err(_) => CurrentRootState::Unverified("current-root-state-id is not valid UTF-8".into()),
    }
}

#[must_use]
pub fn format_split_brain_recovery_command(previous_root_state_id: &str) -> String {
    if is_valid_hex64(previous_root_state_id) {
        format!(
            "sudo /{} v1 {previous_root_state_id}",
            locations::ROOT_STATE_ACTIVATE_RELATIVE_PATH
        )
    } else {
        "sudo make run-fast".to_owned()
    }
}

#[must_use]
pub fn format_split_brain_notice(
    target_root_state_id: &str,
    previous_root_state_id: &str,
) -> String {
    let short_target: String = target_root_state_id.chars().take(12).collect();
    let recovery_cmd = format_split_brain_recovery_command(previous_root_state_id);
    format!(
        "{SPLIT_BRAIN_PREFIX} the system package state switched to {short_target}, \
         but the user desktop swap did not complete. Run `{recovery_cmd}` to restore consistency."
    )
}

fn read_private_json_at<T: for<'de> Deserialize<'de>>(
    directory: &File,
    name: &str,
    expected_uid: u32,
) -> Result<Option<T>> {
    let c_name = CString::new(name)?;
    // SAFETY: `c_name` is NUL-terminated and `directory` is an open directory descriptor.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error).with_context(|| format!("open {name}"));
    }
    // SAFETY: `fd` is freshly opened and owned exclusively here.
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == expected_uid
            && metadata.nlink() == 1
            && metadata.mode() & 0o7777 == 0o600
            && metadata.len() <= MAX_METADATA_BYTES,
        "{name} has unsafe ownership, type, permissions, link count, or size"
    );
    let mut bytes = Vec::new();
    file.take(MAX_METADATA_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_METADATA_BYTES,
        "{name} exceeded maximum metadata size"
    );
    let parsed: T = serde_json::from_slice(&bytes).with_context(|| format!("parse {name}"))?;
    Ok(Some(parsed))
}

fn write_private_json_at<T: Serialize>(directory: &File, name: &str, value: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    write_private_file(descriptor_path(directory).join(name), bytes)?;
    directory.sync_all()?;
    Ok(())
}

pub fn read_saved_build_meta_at(
    artifact_dir: &File,
    expected_uid: u32,
) -> Result<Option<SavedBuildMeta>> {
    let Some(meta) = read_private_json_at::<SavedBuildMeta>(
        artifact_dir,
        locations::ACCOUNT_SAVED_BUILD_META_NAME,
        expected_uid,
    )?
    else {
        return Ok(None);
    };
    meta.validate()?;
    Ok(Some(meta))
}

pub fn read_active_saved_build_meta(layout: &RuntimeLocations) -> Result<Option<SavedBuildMeta>> {
    let uid = layout.uid();
    let artifact_path = layout.resolve(locations::ARTIFACT_DIRECTORY);
    let artifact_dir = match open_directory(&artifact_path) {
        Ok(dir) => dir,
        Err(error)
            if error.chain().any(|cause| {
                cause
                    .downcast_ref::<io::Error>()
                    .is_some_and(|io_err| io_err.kind() == io::ErrorKind::NotFound)
            }) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    read_saved_build_meta_at(&artifact_dir, uid)
}

pub fn read_nonce_at(artifact_dir: &File, expected_uid: u32) -> Result<Option<String>> {
    let c_name = CString::new(locations::ACCOUNT_ARTIFACT_NONCE_NAME)?;
    // SAFETY: `c_name` is NUL-terminated and `artifact_dir` is an open directory descriptor.
    let fd = unsafe {
        libc::openat(
            artifact_dir.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error).context("open active artifact installation nonce");
    }
    // SAFETY: `fd` is freshly opened and owned exclusively here.
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == expected_uid
            && metadata.nlink() == 1
            && metadata.mode() & 0o7777 == 0o600
            && metadata.len() <= 128,
        "artifact installation nonce has unsafe ownership, type, permissions, or size"
    );
    let mut text = String::new();
    file.take(129).read_to_string(&mut text)?;
    let trimmed = text.trim();
    ensure!(
        is_valid_hex32(trimmed),
        "artifact installation nonce is malformed"
    );
    Ok(Some(trimmed.to_owned()))
}

pub fn read_active_artifact_nonce(layout: &RuntimeLocations) -> Result<Option<String>> {
    let uid = layout.uid();
    let artifact_path = layout.resolve(locations::ARTIFACT_DIRECTORY);
    let artifact_dir = match open_directory(&artifact_path) {
        Ok(dir) => dir,
        Err(error)
            if error.chain().any(|cause| {
                cause
                    .downcast_ref::<io::Error>()
                    .is_some_and(|io_err| io_err.kind() == io::ErrorKind::NotFound)
            }) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    read_nonce_at(&artifact_dir, uid)
}

pub fn read_saved_build_record_at(
    saved_build_dir: &File,
    expected_uid: u32,
    expected_saved_build_id: Option<&str>,
) -> Result<Option<SavedBuildRecord>> {
    let Some(record) = read_private_json_at::<SavedBuildRecord>(
        saved_build_dir,
        SAVED_BUILD_JSON_NAME,
        expected_uid,
    )?
    else {
        return Ok(None);
    };
    record.validate(expected_saved_build_id)?;
    Ok(Some(record))
}

pub fn write_saved_build_record_at(
    saved_build_dir: &File,
    record: &SavedBuildRecord,
) -> Result<()> {
    record.validate(None)?;
    write_private_json_at(saved_build_dir, SAVED_BUILD_JSON_NAME, record)
}

pub fn read_loaded_build(layout: &RuntimeLocations) -> Result<Option<LoadedBuild>> {
    let uid = layout.uid();
    let root = match open_directory(layout.private_root()) {
        Ok(dir) => dir,
        Err(error)
            if error.chain().any(|cause| {
                cause
                    .downcast_ref::<io::Error>()
                    .is_some_and(|io_err| io_err.kind() == io::ErrorKind::NotFound)
            }) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let leaf = Path::new(locations::LOADED_BUILD_PATH)
        .file_name()
        .and_then(OsStr::to_str)
        .context("invalid LOADED_BUILD_PATH")?;
    let Some(record) = read_private_json_at::<LoadedBuild>(&root, leaf, uid)? else {
        return Ok(None);
    };
    record.validate()?;
    Ok(Some(record))
}

pub fn write_loaded_build(layout: &RuntimeLocations, record: &LoadedBuild) -> Result<()> {
    ensure!(
        layout.uid() == unsafe { libc::geteuid() },
        "only the account writes loaded-build.json"
    );
    record.validate()?;
    let root = prepare_storage(layout)?;
    let leaf = Path::new(locations::LOADED_BUILD_PATH)
        .file_name()
        .and_then(OsStr::to_str)
        .context("invalid LOADED_BUILD_PATH")?;
    write_private_json_at(&root, leaf, record)
}

pub fn remove_loaded_build(layout: &RuntimeLocations) -> Result<()> {
    ensure!(
        layout.uid() == unsafe { libc::geteuid() },
        "only the account removes loaded-build.json"
    );
    remove_runtime_marker(layout, locations::LOADED_BUILD_PATH)
}

pub fn read_suppress_ready_record(
    layout: &RuntimeLocations,
) -> Result<Option<SuppressReadyRecord>> {
    let uid = layout.uid();
    let root = match open_directory(layout.private_root()) {
        Ok(dir) => dir,
        Err(error)
            if error.chain().any(|cause| {
                cause
                    .downcast_ref::<io::Error>()
                    .is_some_and(|io_err| io_err.kind() == io::ErrorKind::NotFound)
            }) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let leaf = Path::new(locations::SUPPRESS_READY_RECORD_PATH)
        .file_name()
        .and_then(OsStr::to_str)
        .context("invalid SUPPRESS_READY_RECORD_PATH")?;
    let Some(record) = read_private_json_at::<SuppressReadyRecord>(&root, leaf, uid)? else {
        return Ok(None);
    };
    record.validate()?;
    Ok(Some(record))
}

pub fn write_suppress_ready_record(
    layout: &RuntimeLocations,
    record: &SuppressReadyRecord,
) -> Result<()> {
    ensure!(
        layout.uid() == unsafe { libc::geteuid() },
        "only the account writes suppress-ready-record.json"
    );
    record.validate()?;
    let root = prepare_storage(layout)?;
    let leaf = Path::new(locations::SUPPRESS_READY_RECORD_PATH)
        .file_name()
        .and_then(OsStr::to_str)
        .context("invalid SUPPRESS_READY_RECORD_PATH")?;
    write_private_json_at(&root, leaf, record)
}

pub fn remove_suppress_ready_record(layout: &RuntimeLocations) -> Result<()> {
    ensure!(
        layout.uid() == unsafe { libc::geteuid() },
        "only the account removes suppress-ready-record.json"
    );
    remove_runtime_marker(layout, locations::SUPPRESS_READY_RECORD_PATH)
}

fn remove_runtime_marker(layout: &RuntimeLocations, location_key: &str) -> Result<()> {
    let root = match open_directory(layout.private_root()) {
        Ok(dir) => dir,
        Err(error)
            if error.chain().any(|cause| {
                cause
                    .downcast_ref::<io::Error>()
                    .is_some_and(|io_err| io_err.kind() == io::ErrorKind::NotFound)
            }) =>
        {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let leaf = Path::new(location_key)
        .file_name()
        .context("invalid runtime marker path")?;
    let c_leaf = CString::new(leaf.as_bytes())?;
    // SAFETY: `c_leaf` is NUL-terminated and `root` is an open directory descriptor.
    let removed = unsafe { libc::unlinkat(root.as_raw_fd(), c_leaf.as_ptr(), 0) };
    if removed != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::NotFound {
            return Err(error).with_context(|| format!("remove {}", leaf.to_string_lossy()));
        }
    } else {
        let _ = root.sync_all();
    }
    Ok(())
}

/// Resolve the active installation's `user_runtime_hash` from
/// `artifact/.saved-build-meta.json`, optionally falling back to hashing the clean
/// installable payload of `artifact/` when `.saved-build-meta.json` is absent.
pub fn active_user_runtime_hash(
    layout: &RuntimeLocations,
    allow_fallback_scan: bool,
) -> Result<Option<String>> {
    let uid = layout.uid();
    if let Ok(Some(meta)) = read_active_saved_build_meta(layout) {
        return Ok(Some(meta.user_runtime_hash));
    }
    if !allow_fallback_scan {
        return Ok(None);
    }
    let artifact_path = layout.resolve(locations::ARTIFACT_DIRECTORY);
    match hash_clean_artifact_dir(&artifact_path, uid) {
        Ok(hash) => Ok(Some(hash)),
        Err(_) => Ok(None),
    }
}

/// Returns true so RootWork::scan can use --policy-only (read_host_policy) only when
/// loaded-build.json matches both active user_runtime_hash and Valid 64-hex current-root-state-id
/// with no matching suppress-ready-record.json; any error, missing sidecar, non-Valid state, or
/// split-brain marker fails closed to false.
#[must_use]
pub fn should_use_policy_only_root_check(
    layout: &RuntimeLocations,
    root_state: &CurrentRootState,
) -> bool {
    let CurrentRootState::Valid(ref root_id) = *root_state else {
        return false;
    };
    let loaded = match read_loaded_build(layout) {
        Ok(Some(loaded)) => loaded,
        Ok(None) | Err(_) => return false,
    };
    let suppress = match read_suppress_ready_record(layout) {
        Ok(record) => record,
        // Fail closed to full root-work check if suppress marker is present but unreadable/corrupt.
        Err(_) => return false,
    };
    let active_hash = match active_user_runtime_hash(layout, suppress.is_some()) {
        Ok(Some(hash)) => hash,
        Ok(None) | Err(_) => return false,
    };
    if let Some(ref sup) = suppress {
        if sup.matches(&active_hash, root_state) {
            return false;
        }
    }
    loaded.user_runtime_hash == active_hash && loaded.root_state_id == *root_id
}

/// Ensure `~/.local/share/seeddesk/runtime/installations/` exists at mode `0700`
/// owned by the account and return its pinned directory descriptor.
pub fn ensure_installations_dir(layout: &RuntimeLocations) -> Result<File> {
    let uid = layout.uid();
    ensure!(
        unsafe { libc::geteuid() } == uid,
        "saved builds must be accessed as the desktop account"
    );
    let root = prepare_storage(layout)?;
    let name = Path::new(locations::SAVED_BUILDS_DIRECTORY)
        .file_name()
        .context("invalid SAVED_BUILDS_DIRECTORY")?;
    let dir = create_child_directory(&root, name, 0o700)?;
    let meta = dir.metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "saved builds directory must be an account-only 0700 directory"
    );
    verify_entry(
        layout,
        &layout.resolve(locations::SAVED_BUILDS_DIRECTORY),
        RuntimeEntry::Directory,
    )?;
    Ok(dir)
}

/// Lock ordering: callers holding install.lock must acquire it before installations.lock.
pub fn acquire_installations_lock(
    layout: &RuntimeLocations,
    mode: LockMode,
) -> Result<(File, HeldFlock)> {
    let uid = layout.uid();
    let dir = ensure_installations_dir(layout)?;
    let lock_file = open_or_create_lock_file_at(&dir, locations::SAVED_BUILDS_LOCK_NAME, uid)?;
    let lock = acquire_flock_blocking(lock_file, mode, CrossProcessLockPurpose::SavedBuildsStore)?;
    Ok((dir, lock))
}

/// Acquire `runtime/install.lock` with explicit mode and purpose.
pub fn acquire_install_lock(
    layout: &RuntimeLocations,
    mode: LockMode,
    nonblocking: bool,
    purpose: CrossProcessLockPurpose,
) -> Result<std::result::Result<HeldFlock, LockAttempt>> {
    let uid = layout.uid();
    ensure!(
        unsafe { libc::geteuid() } == uid,
        "install.lock must be acquired as the desktop account"
    );
    let root = prepare_storage(layout)?;
    let lock_file =
        open_or_create_lock_file_at(&root, locations::ACCOUNT_INSTALLATION_LOCK_NAME, uid)?;
    verify_entry(
        layout,
        &layout
            .private_root()
            .join(locations::ACCOUNT_INSTALLATION_LOCK_NAME),
        RuntimeEntry::RegularFile,
    )?;
    if nonblocking {
        match HeldFlock::acquire(lock_file, mode, true, purpose)? {
            Ok(lock) => Ok(Ok(lock)),
            Err((_file, attempt)) => Ok(Err(attempt)),
        }
    } else {
        Ok(Ok(acquire_flock_blocking(lock_file, mode, purpose)?))
    }
}

/// Non-blocking exclusive probe on existing `runtime/install.lock` (never creates
/// `install.lock` if absent). Returns `Ok(true)` if free/absent, `Ok(false)` if
/// currently held by another process.
pub fn probe_install_lock_free(layout: &RuntimeLocations) -> Result<bool> {
    let uid = layout.uid();
    let root = match open_directory(layout.private_root()) {
        Ok(dir) => dir,
        Err(error)
            if error.chain().any(|cause| {
                cause
                    .downcast_ref::<io::Error>()
                    .is_some_and(|io_err| io_err.kind() == io::ErrorKind::NotFound)
            }) =>
        {
            return Ok(true);
        }
        Err(error) => return Err(error),
    };
    let c_name = CString::new(locations::ACCOUNT_INSTALLATION_LOCK_NAME)?;
    // SAFETY: `c_name` is NUL-terminated and `root` is an open dirfd.
    let fd = unsafe {
        libc::openat(
            root.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(true);
        }
        return Err(error).context("open install.lock for non-blocking probe");
    }
    // SAFETY: `fd` is freshly opened and owned here.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == uid && meta.nlink() == 1 && meta.mode() & 0o077 == 0,
        "install.lock has unsafe type, ownership, mode, or link count"
    );
    match HeldFlock::acquire(
        file,
        LockMode::Exclusive,
        true,
        CrossProcessLockPurpose::LauncherLaunch,
    )? {
        Ok(_lock) => Ok(true),
        Err((_file, LockAttempt::Contended)) => Ok(false),
        Err((_file, LockAttempt::Interrupted)) => Ok(false),
        Err((_file, LockAttempt::Acquired)) => unreachable!(),
    }
}

/// Caller must hold installations.lock (Shared); pins dirfd and re-verifies (st_dev, st_ino)
/// against races.
pub fn pin_saved_build_for_load(
    installations_dir: &File,
    saved_build_id: &str,
    expected_uid: u32,
) -> Result<(File, HeldFlock)> {
    ensure!(is_valid_hex64(saved_build_id), "invalid saved_build_id");
    let saved_build_dir = open_child_directory(installations_dir, OsStr::new(saved_build_id))
        .with_context(|| format!("open saved build {saved_build_id}"))?;
    let dir_meta = saved_build_dir.metadata()?;
    ensure!(
        dir_meta.is_dir() && dir_meta.uid() == expected_uid && dir_meta.mode() & 0o077 == 0,
        "saved build directory {saved_build_id} has unsafe ownership or permissions"
    );
    let lock_file = open_or_create_lock_file_at(
        &saved_build_dir,
        locations::SAVED_BUILD_LOAD_LOCK_NAME,
        expected_uid,
    )?;
    let lock_meta = lock_file.metadata()?;
    let lock = acquire_flock_blocking(
        lock_file,
        LockMode::Shared,
        CrossProcessLockPurpose::SavedBuildsStore,
    )?;
    let current_dir = fstatat_nofollow(installations_dir.as_raw_fd(), OsStr::new(saved_build_id))?;
    let current_lock = fstatat_nofollow(
        saved_build_dir.as_raw_fd(),
        OsStr::new(locations::SAVED_BUILD_LOAD_LOCK_NAME),
    )?;
    ensure!(
        (current_dir.st_dev, current_dir.st_ino) == (dir_meta.dev(), dir_meta.ino())
            && (current_lock.st_dev, current_lock.st_ino) == (lock_meta.dev(), lock_meta.ino()),
        "saved build {saved_build_id} changed while pinning for load"
    );
    Ok((saved_build_dir, lock))
}

#[derive(Debug)]
pub enum EvictionProbe {
    Unpinned(Option<HeldFlock>),
    Pinned,
}

/// Non-blockingly probe `<saved_build_dir>/.load.lock` for eviction under
/// `installations.lock (Exclusive)`. Never creates `.load.lock`.
pub fn try_lock_saved_build_for_eviction(
    saved_build_dir: &File,
    expected_uid: u32,
) -> Result<EvictionProbe> {
    let c_name = CString::new(locations::SAVED_BUILD_LOAD_LOCK_NAME)?;
    // SAFETY: `c_name` is NUL-terminated and `saved_build_dir` is an open dirfd.
    let fd = unsafe {
        libc::openat(
            saved_build_dir.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(EvictionProbe::Unpinned(None));
        }
        return Err(error).context("open .load.lock for eviction probe");
    }
    // SAFETY: `fd` is freshly opened and owned here.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == expected_uid && meta.nlink() == 1,
        ".load.lock has unsafe type, ownership, or link count"
    );
    match HeldFlock::acquire(
        file,
        LockMode::Exclusive,
        true,
        CrossProcessLockPurpose::SavedBuildEviction,
    )? {
        Ok(lock) => Ok(EvictionProbe::Unpinned(Some(lock))),
        Err((_file, LockAttempt::Contended | LockAttempt::Interrupted)) => {
            Ok(EvictionProbe::Pinned)
        }
        Err((_file, LockAttempt::Acquired)) => unreachable!(),
    }
}

/// Remove stale `.incoming-*` and `.evicting-*` directories inside
/// `installations/`. Caller must hold `installations.lock (Exclusive)`.
pub fn sweep_transient_saved_build_dirs(installations_dir: &File, expected_uid: u32) -> Result<()> {
    let mut names = Vec::new();
    for entry in fs::read_dir(descriptor_path(installations_dir))?.take(256) {
        let entry = entry?;
        let file_name = entry.file_name();
        if let Some(name) = file_name.to_str() {
            if name.starts_with(INCOMING_PREFIX) || name.starts_with(EVICTING_PREFIX) {
                names.push(file_name);
            }
        }
    }
    for name in names {
        remove_entry_tree_at(installations_dir, &name, expected_uid)?;
    }
    Ok(())
}

/// Atomically rename `<name>` inside `installations_dir` to `.evicting-<uuid>`
/// and delete it completely. Caller must hold `installations.lock (Exclusive)`
/// and any required `.load.lock` guard.
pub fn retire_saved_build_entry_at(
    installations_dir: &File,
    name: &OsStr,
    expected_uid: u32,
) -> Result<()> {
    let evicting_name = format!("{EVICTING_PREFIX}{}", uuid::Uuid::new_v4().simple());
    renameat_in(installations_dir, name, OsStr::new(&evicting_name))?;
    let _ = installations_dir.sync_all();
    remove_entry_tree_at(installations_dir, OsStr::new(&evicting_name), expected_uid)?;
    let _ = installations_dir.sync_all();
    Ok(())
}

pub fn is_split_brain_notice(text: &str) -> bool {
    text.starts_with(SPLIT_BRAIN_PREFIX)
}

/// Evict oldest saved builds (by last_ran_at, then saved_build_id; never keep_saved_build_id or
/// .load.lock-pinned builds) until at most max_saved_builds unpinned builds remain. Caller must
/// hold installations.lock (Exclusive).
pub fn evict_oldest_saved_builds(
    installations_dir: &File,
    expected_uid: u32,
    keep_saved_build_id: &str,
    max_saved_builds: usize,
) -> Result<Vec<String>> {
    let mut valid_saved_builds: Vec<(String, String)> = Vec::new();
    for entry in fs::read_dir(descriptor_path(installations_dir))? {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_valid_hex64(name) {
            continue;
        }
        let Ok(saved_build_dir) = open_child_directory(installations_dir, &file_name) else {
            continue;
        };
        let Ok(meta) = saved_build_dir.metadata() else {
            continue;
        };
        if !meta.is_dir() || meta.uid() != expected_uid || meta.mode() & 0o077 != 0 {
            continue;
        }
        if let Ok(Some(record)) =
            read_saved_build_record_at(&saved_build_dir, expected_uid, Some(name))
        {
            valid_saved_builds.push((record.last_ran_at, record.saved_build_id));
        }
    }
    if valid_saved_builds.len() <= max_saved_builds {
        return Ok(Vec::new());
    }
    valid_saved_builds.sort();
    // Caller holds installations.lock (Exclusive); probe all candidates first to avoid
    // over-eviction, and skip damaged .load.lock.
    let mut unpinned_count = 0usize;
    let mut evictable = Vec::new();
    for (_last_ran_at, candidate_id) in &valid_saved_builds {
        let Ok(candidate_dir) = open_child_directory(installations_dir, OsStr::new(candidate_id))
        else {
            continue;
        };
        match try_lock_saved_build_for_eviction(&candidate_dir, expected_uid) {
            Ok(EvictionProbe::Unpinned(_probe_guard)) => {
                unpinned_count += 1;
                if candidate_id != keep_saved_build_id {
                    evictable.push(candidate_id.clone());
                }
            }
            Ok(EvictionProbe::Pinned) => {}
            Err(error) => {
                eprintln!(
                    "seeddesk: skipping saved build {candidate_id} during eviction because its .load.lock could not be verified: {error:#}"
                );
            }
        }
    }
    let to_evict = unpinned_count.saturating_sub(max_saved_builds);
    if to_evict == 0 {
        return Ok(Vec::new());
    }
    let mut evicted = Vec::new();
    for candidate_id in evictable {
        if evicted.len() >= to_evict {
            break;
        }
        let Ok(candidate_dir) = open_child_directory(installations_dir, OsStr::new(&candidate_id))
        else {
            continue;
        };
        match try_lock_saved_build_for_eviction(&candidate_dir, expected_uid) {
            Ok(EvictionProbe::Unpinned(_load_lock_guard)) => {
                // Keep `_load_lock_guard` alive across the atomic rename into
                // `.evicting-<uuid>` and subsequent removal.
                match retire_saved_build_entry_at(
                    installations_dir,
                    OsStr::new(&candidate_id),
                    expected_uid,
                ) {
                    Ok(()) => evicted.push(candidate_id),
                    Err(error) => {
                        eprintln!(
                            "seeddesk: could not retire saved build {candidate_id} during eviction: {error:#}"
                        );
                    }
                }
            }
            Ok(EvictionProbe::Pinned) => {}
            Err(error) => {
                eprintln!(
                    "seeddesk: skipping saved build {candidate_id} during eviction because its .load.lock could not be verified: {error:#}"
                );
            }
        }
    }
    Ok(evicted)
}

pub fn renameat_in(directory: &File, old_name: &OsStr, new_name: &OsStr) -> Result<()> {
    let old_cstr = CString::new(old_name.as_bytes())?;
    let new_cstr = CString::new(new_name.as_bytes())?;
    // SAFETY: both pointers are NUL-terminated and `directory` is an open dirfd.
    if unsafe {
        libc::renameat(
            directory.as_raw_fd(),
            old_cstr.as_ptr(),
            directory.as_raw_fd(),
            new_cstr.as_ptr(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error()).with_context(|| {
            format!(
                "rename {} to {}",
                old_name.to_string_lossy(),
                new_name.to_string_lossy()
            )
        });
    }
    Ok(())
}

/// Recursively remove a child file or directory tree below `parent_dir` without
/// ever following symlinks and refusing foreign-owned directories.
pub fn remove_entry_tree_at(parent_dir: &File, name: &OsStr, expected_uid: u32) -> Result<()> {
    let mut visited = 0usize;
    remove_entry_tree_inner(parent_dir, name, expected_uid, &mut visited, 0)
}

fn remove_entry_tree_inner(
    parent_dir: &File,
    name: &OsStr,
    expected_uid: u32,
    visited: &mut usize,
    depth: usize,
) -> Result<()> {
    *visited += 1;
    ensure!(
        *visited <= MAX_KEPT_BUILD_ENTRIES + 256 && depth <= 64,
        "saved build removal exceeds tree bounds"
    );
    let stat = match fstatat_nofollow(parent_dir.as_raw_fd(), name) {
        Ok(stat) => stat,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let c_name = CString::new(name.as_bytes())?;
    if stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
        // SAFETY: `c_name` is NUL-terminated and `parent_dir` is an open dirfd.
        if unsafe { libc::unlinkat(parent_dir.as_raw_fd(), c_name.as_ptr(), 0) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::NotFound {
                return Err(error.into());
            }
        }
        return Ok(());
    }
    ensure!(
        stat.st_uid == expected_uid,
        "refusing to remove foreign-owned directory {}",
        name.to_string_lossy()
    );
    let child_dir = open_child_directory(parent_dir, name)?;
    let child_meta = child_dir.metadata()?;
    ensure!(
        child_meta.is_dir() && child_meta.uid() == expected_uid,
        "refusing to remove foreign-owned directory {}",
        name.to_string_lossy()
    );
    child_dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    let mut children = Vec::new();
    for entry in fs::read_dir(descriptor_path(&child_dir))? {
        children.push(entry?.file_name());
    }
    for child in children {
        remove_entry_tree_inner(&child_dir, &child, expected_uid, visited, depth + 1)?;
    }
    drop(child_dir);
    // SAFETY: `c_name` is NUL-terminated and `parent_dir` is an open dirfd.
    if unsafe { libc::unlinkat(parent_dir.as_raw_fd(), c_name.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::NotFound {
            return Err(error.into());
        }
    }
    Ok(())
}

/// Pre-create an empty `0o600` lock file inside an unpublished staging directory.
pub fn precreate_load_lock_at(saved_build_dir: &File, expected_uid: u32) -> Result<()> {
    let lock = open_or_create_lock_file_at(
        saved_build_dir,
        locations::SAVED_BUILD_LOAD_LOCK_NAME,
        expected_uid,
    )?;
    lock.sync_all()?;
    Ok(())
}

fn open_or_create_lock_file_at(dir: &File, name: &str, expected_uid: u32) -> Result<File> {
    let c_name = CString::new(name)?;
    // SAFETY: open existing first without O_CREAT, falling back to O_CREAT|O_NOFOLLOW.
    let mut fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
        // SAFETY: `c_name` is NUL-terminated and `dir` is an open dirfd.
        fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDWR
                    | libc::O_CREAT
                    | libc::O_NOFOLLOW
                    | libc::O_NONBLOCK
                    | libc::O_CLOEXEC,
                0o600 as libc::mode_t,
            )
        };
    }
    if fd < 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("open lock file {name}"));
    }
    // SAFETY: `fd` is freshly opened and owned here.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == expected_uid && meta.nlink() == 1,
        "lock file {name} has unsafe type, ownership, or link count"
    );
    if meta.mode() & 0o7777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn acquire_flock_blocking(
    mut file: File,
    mode: LockMode,
    purpose: CrossProcessLockPurpose,
) -> Result<HeldFlock> {
    loop {
        match HeldFlock::acquire(file, mode, false, purpose)? {
            Ok(lock) => return Ok(lock),
            Err((unlocked, LockAttempt::Interrupted)) => file = unlocked,
            Err((_, LockAttempt::Contended)) => {
                bail!("blocking lock acquisition reported contention")
            }
            Err((_, LockAttempt::Acquired)) => unreachable!(),
        }
    }
}

fn open_regular_at(
    dir: &File,
    name: &OsStr,
    expected_uid: u32,
    require_single_link: bool,
) -> Result<File> {
    let c_name = CString::new(name.as_bytes())?;
    // SAFETY: `c_name` is NUL-terminated and `dir` is an open dirfd.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("open {}", name.to_string_lossy()));
    }
    // SAFETY: `fd` is freshly opened and owned here.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.uid() == expected_uid
            && meta.mode() & 0o022 == 0
            && (!require_single_link || meta.nlink() == 1),
        "regular file {} has unsafe type, ownership, permissions, or link count",
        name.to_string_lossy()
    );
    Ok(file)
}

fn fstat_fd(fd: RawFd) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `stat` is writable and valid for `libc::fstat`.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstat` succeeded and initialized `stat`.
    Ok(unsafe { stat.assume_init() })
}

fn fstatat_nofollow(dir_fd: RawFd, name: &OsStr) -> io::Result<libc::stat> {
    let c_name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    fstatat_cstr(dir_fd, &c_name)
}

fn fstatat_cstr(dir_fd: RawFd, c_name: &CStr) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `c_name` is NUL-terminated, `stat` is writable, and `AT_SYMLINK_NOFOLLOW` never follows links.
    if unsafe {
        libc::fstatat(
            dir_fd,
            c_name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstatat` succeeded and initialized `stat`.
    Ok(unsafe { stat.assume_init() })
}

/// Copy a read-only open file descriptor into a newly created unpublished file
/// at explicit mode (`0o500` executable or `0o400` data) inside a private
/// `.incoming-*` staging tree, using `pread` so the input cursor is untouched.
pub fn copy_open_file_into_staging(
    source: &File,
    destination_dir: &File,
    leaf_name: &OsStr,
    executable: bool,
) -> Result<u64> {
    let before = source.metadata()?;
    ensure!(
        before.is_file() && before.len() <= MAX_KEPT_BUILD_FILE_BYTES,
        "staging copy input must be a bounded regular file"
    );
    let target_path = descriptor_path(destination_dir).join(leaf_name);
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&target_path)
        .with_context(|| format!("create staged artifact {}", leaf_name.to_string_lossy()))?;
    let mut buffer = [0u8; 64 * 1024];
    let mut offset = 0u64;
    let total_len = before.len();
    while offset < total_len {
        let chunk = usize::try_from((total_len - offset).min(buffer.len() as u64))
            .expect("bounded chunk length");
        let read_count = source.read_at(&mut buffer[..chunk], offset)?;
        ensure!(
            read_count > 0,
            "source artifact {} truncated during staging copy",
            leaf_name.to_string_lossy()
        );
        io::Write::write_all(&mut output, &buffer[..read_count])?;
        offset += read_count as u64;
    }
    let after = source.metadata()?;
    ensure!(
        before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.len() == after.len()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec(),
        "source artifact {} changed during staging copy",
        leaf_name.to_string_lossy()
    );
    output.set_permissions(fs::Permissions::from_mode(if executable {
        0o500
    } else {
        0o400
    }))?;
    output.sync_all()?;
    Ok(total_len)
}

/// Ensure all parent subdirectories below `base_dir` exist at explicit mode
/// `0o700` and return the final parent directory descriptor and leaf name.
pub fn ensure_private_relative_parent<'a>(
    base_dir: &File,
    relative: &'a Path,
) -> Result<(File, &'a OsStr)> {
    validate_relative_artifact_path(relative)?;
    let components: Vec<&OsStr> = relative
        .components()
        .map(|part| match part {
            Component::Normal(name) => name,
            _ => unreachable!("validated normal component"),
        })
        .collect();
    let (leaf, parents) = components
        .split_last()
        .ok_or_else(|| anyhow!("relative path has no leaf component"))?;
    let mut current = base_dir.try_clone()?;
    for parent in parents {
        current = create_child_directory(&current, parent, 0o700)?;
    }
    Ok((current, leaf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[track_caller]
    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[track_caller]
    fn create_saved_build(
        inst_dir: &File,
        uid: u32,
        hash_seed: u8,
        root_fill: &str,
        index: u8,
    ) -> String {
        let user_hash = format!("{hash_seed:064x}");
        let root_id = root_fill.repeat(64);
        let saved_build_id = compute_saved_build_id(&user_hash, &root_id).unwrap();
        let saved_build_dir =
            create_child_directory(inst_dir, OsStr::new(&saved_build_id), 0o700).unwrap();
        precreate_load_lock_at(&saved_build_dir, uid).unwrap();
        let ts = format!("2026-11-{:02}T00:00:00Z", index + 1);
        let record = SavedBuildRecord {
            version: 1,
            saved_build_id: saved_build_id.clone(),
            user_runtime_hash: user_hash,
            root_state_id: root_id,
            first_ran_at: ts.clone(),
            last_ran_at: ts,
            build_id: "0123456789abcdef0123456789abcdef01234567".into(),
            commit_subject: format!("commit {index}"),
            acceptance: Acceptance::Gated,
            spoken_login_contracts: vec![1],
        };
        write_saved_build_record_at(&saved_build_dir, &record).unwrap();
        saved_build_id
    }

    fn saved_build_path(layout: &RuntimeLocations, id: &str) -> PathBuf {
        layout.resolve(locations::SAVED_BUILDS_DIRECTORY).join(id)
    }

    #[test]
    fn canonical_user_runtime_hash_and_saved_build_id_match_python_cli() {
        let dir = tempfile::tempdir().unwrap();
        let artifact = dir.path().join("artifact");
        for sub in [
            "applications",
            "fonts",
            "session",
            "active-applications",
            "generation-snapshots",
        ] {
            fs::create_dir_all(artifact.join(sub)).unwrap();
        }
        for (rel, bytes, mode) in [
            ("seeddesk", b"broker-bytes".as_slice(), 0o500),
            ("seeddeskctl", b"ctl-bytes".as_slice(), 0o500),
            ("applications/settings", b"settings-bytes".as_slice(), 0o500),
            ("fonts/cjk.otf", b"font-bytes".as_slice(), 0o400),
            // Excluded entries that must not change user_runtime_hash:
            (
                ".installation-nonce-v1",
                b"0123456789abcdef0123456789abcdef".as_slice(),
                0o600,
            ),
            (".rollback-predecessor", b".install-old".as_slice(), 0o600),
            (".saved-build-meta.json", b"{}".as_slice(), 0o600),
            (
                "session/seeddesk-session",
                b"session-copy".as_slice(),
                0o500,
            ),
            ("active-applications/live", b"live".as_slice(), 0o400),
            ("generation-snapshots/snap", b"snap".as_slice(), 0o400),
        ] {
            let path = artifact.join(rel);
            seeddesk_atomic_file::write(&path, bytes).unwrap();
            chmod(&path, mode);
        }
        let uid = unsafe { libc::geteuid() };
        let rust_hash = hash_clean_artifact_dir(&artifact, uid).unwrap();
        let py = Command::new("python3")
            .args([
                "-B",
                "-c",
                "import sys; from pathlib import Path; sys.path.insert(0, str(Path(sys.argv[1]) / 'root' / 'saved_builds')); import cli; print(cli.compute_clean_artifact_hash(Path(sys.argv[2]), int(sys.argv[3])))",
            ])
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .arg(&artifact)
            .arg(uid.to_string())
            .output()
            .unwrap();
        assert!(
            py.status.success(),
            "{}",
            String::from_utf8_lossy(&py.stderr)
        );
        let py_hash = String::from_utf8(py.stdout).unwrap().trim().to_owned();
        assert_eq!(rust_hash, py_hash);

        let root_id = "b".repeat(64);
        let saved_build_id = compute_saved_build_id(&rust_hash, &root_id).unwrap();
        assert!(is_valid_hex64(&saved_build_id));
        assert_ne!(
            saved_build_id,
            compute_saved_build_id(&rust_hash, "").unwrap()
        );
    }

    #[test]
    fn hash_open_files_uses_pread_without_moving_cursor_and_sorts_utf8_posix() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = BTreeMap::new();
        // Deliberately test a name where component-wise Path::cmp differs from
        // UTF-8 POSIX str::cmp: "a-b/file" vs "a/file" ('-' = 0x2d < '/' = 0x2f!).
        for (rel, content) in [
            ("a/file", b"slash".as_slice()),
            ("a-b/file", b"dash".as_slice()),
        ] {
            let path = dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(&path, content).unwrap();
            chmod(&path, 0o400);
            let mut file = File::open(&path).unwrap();
            // Advance cursor on one handle to prove pread ignores and preserves it.
            let mut one = [0u8; 1];
            file.read_exact(&mut one).unwrap();
            files.insert(PathBuf::from(rel), file);
        }
        let hashed = hash_open_files(&files).unwrap();
        let expected = hash_clean_artifact_dir(dir.path(), unsafe { libc::geteuid() }).unwrap();
        assert_eq!(hashed, expected);
        let mut rest = Vec::new();
        files
            .get_mut(Path::new("a/file"))
            .unwrap()
            .read_to_end(&mut rest)
            .unwrap();
        assert_eq!(rest, b"lash");
    }

    #[test]
    fn current_root_state_traverses_search_only_root_directory_and_classifies_all_four_states() {
        let host = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        assert_eq!(
            read_current_root_state_at(host.path(), uid),
            CurrentRootState::Absent
        );
        let seeddesk_dir = host.path().join("var/lib/seeddesk");
        fs::create_dir_all(&seeddesk_dir).unwrap();
        for ancestor in [
            host.path().join("var"),
            host.path().join("var/lib"),
            seeddesk_dir.clone(),
        ] {
            chmod(&ancestor, 0o755);
        }
        let id_path = seeddesk_dir.join("current-root-state-id");
        let valid_id = "c".repeat(64);
        seeddesk_atomic_file::write(&id_path, format!("{valid_id}\n")).unwrap();
        chmod(&id_path, 0o644);
        // Restrict /var/lib/seeddesk to search-only (0o111) to prove O_PATH traversal.
        chmod(&seeddesk_dir, 0o111);
        let read_valid = read_current_root_state_at(host.path(), uid);
        chmod(&seeddesk_dir, 0o755);
        assert_eq!(read_valid, CurrentRootState::Valid(valid_id.clone()));

        // Every mode other than exact 0o644 must be rejected as Unverified to
        // match Python readers (`cli.py`, `root_state_ready`, `root_work_status.py`).
        for bad_mode in [0o600u32, 0o640, 0o755, 0o1644, 0o4644] {
            if fs::set_permissions(&id_path, fs::Permissions::from_mode(bad_mode)).is_ok() {
                assert!(
                    matches!(
                        read_current_root_state_at(host.path(), uid),
                        CurrentRootState::Unverified(_)
                    ),
                    "mode {bad_mode:04o} must be rejected as Unverified"
                );
            }
        }
        chmod(&id_path, 0o644);
        assert_eq!(
            read_current_root_state_at(host.path(), uid),
            CurrentRootState::Valid(valid_id)
        );

        // Symlinked or group-writable host root must be refused as Unverified.
        let link_parent = tempfile::tempdir().unwrap();
        let host_link = link_parent.path().join("host-link");
        std::os::unix::fs::symlink(host.path(), &host_link).unwrap();
        assert!(matches!(
            read_current_root_state_at(&host_link, uid),
            CurrentRootState::Unverified(_)
        ));
        chmod(host.path(), 0o775);
        assert!(matches!(
            read_current_root_state_at(host.path(), uid),
            CurrentRootState::Unverified(_)
        ));
        chmod(host.path(), 0o700);

        seeddesk_atomic_file::write(&id_path, "pending\n").unwrap();
        chmod(&id_path, 0o644);
        assert_eq!(
            read_current_root_state_at(host.path(), uid),
            CurrentRootState::Pending
        );

        seeddesk_atomic_file::write(&id_path, "not-hex\n").unwrap();
        assert!(matches!(
            read_current_root_state_at(host.path(), uid),
            CurrentRootState::Unverified(_)
        ));

        fs::remove_file(&id_path).unwrap();
        let target = seeddesk_dir.join("real");
        seeddesk_atomic_file::write(&target, format!("{}\n", "d".repeat(64))).unwrap();
        std::os::unix::fs::symlink(&target, &id_path).unwrap();
        assert!(matches!(
            read_current_root_state_at(host.path(), uid),
            CurrentRootState::Unverified(_)
        ));
    }

    #[test]
    fn eviction_removes_oldest_unpinned_saved_builds_and_skips_pinned_and_active() {
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        let (inst_dir, _inst_lock) =
            acquire_installations_lock(&layout, LockMode::Exclusive).unwrap();
        let ids: Vec<String> = (0..12u8)
            .map(|i| create_saved_build(&inst_dir, uid, i, "e", i))
            .collect();
        let (_pinned_dir, _pin_guard) = pin_saved_build_for_load(&inst_dir, &ids[0], uid).unwrap();
        // With 12 total saved builds and index 0 pinned, 11 are unpinned -> evict only index 1
        // so 10 unpinned saved builds + 1 pinned saved build remain.
        let evicted =
            evict_oldest_saved_builds(&inst_dir, uid, &ids[11], MAX_SAVED_BUILDS).unwrap();
        assert_eq!(evicted, vec![ids[1].clone()]);
        assert!(saved_build_path(&layout, &ids[0]).is_dir());
        assert!(!saved_build_path(&layout, &ids[1]).exists());
        assert!(saved_build_path(&layout, &ids[11]).is_dir());
    }

    #[test]
    fn a_split_brain_notice_is_recognised_by_its_prefix() {
        let current = format_split_brain_notice(&"a".repeat(64), &"b".repeat(64));
        assert!(is_split_brain_notice(&current));
        assert!(!is_split_brain_notice(
            "SeedDesk could not start the newest build."
        ));
    }

    #[test]
    fn eviction_does_not_over_evict_when_a_newer_saved_build_is_pinned_and_skips_damaged_lock() {
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        let (inst_dir, _inst_lock) =
            acquire_installations_lock(&layout, LockMode::Exclusive).unwrap();
        let make_saved_build = |i: u8| create_saved_build(&inst_dir, uid, i + 100, "f", i);
        let mut ids: Vec<String> = (0..11u8).map(make_saved_build).collect();
        // Pin index 9 (a newer saved_build, NOT index 0): only 10 unpinned saved builds exist
        // (indices 0..=8 plus keep index 10), so ZERO saved builds may be evicted.
        let (_pinned_dir, _pin_guard) = pin_saved_build_for_load(&inst_dir, &ids[9], uid).unwrap();
        let evicted =
            evict_oldest_saved_builds(&inst_dir, uid, &ids[10], MAX_SAVED_BUILDS).unwrap();
        assert!(evicted.is_empty(), "expected no eviction, got {evicted:?}");

        // Add builds 11-12 and replace build 0's .load.lock with a symlink: build 0 is skipped as
        // non-evictable (never aborting), leaving 2 non-evictable (0, 9) and 11 unpinned, so only
        // build 1 is evicted.
        ids.push(make_saved_build(11));
        ids.push(make_saved_build(12));
        let damaged_lock =
            saved_build_path(&layout, &ids[0]).join(locations::SAVED_BUILD_LOAD_LOCK_NAME);
        fs::remove_file(&damaged_lock).unwrap();
        std::os::unix::fs::symlink("/dev/null", &damaged_lock).unwrap();
        let evicted =
            evict_oldest_saved_builds(&inst_dir, uid, &ids[12], MAX_SAVED_BUILDS).unwrap();
        assert_eq!(evicted, vec![ids[1].clone()]);
        assert!(saved_build_path(&layout, &ids[0]).is_dir());
        assert!(!saved_build_path(&layout, &ids[1]).exists());
        assert!(saved_build_path(&layout, &ids[9]).is_dir());
    }

    #[test]
    fn loaded_build_and_timestamp_validation_reject_unidentified_build_and_malformed_dates() {
        assert!(is_valid_timestamp("2026-11-29T00:00:00Z"));
        for bad in [
            "",
            "zzzz",
            "2026-13-01T00:00:00Z",
            "2026-11-32T00:00:00Z",
            "2026-11-29T24:00:00Z",
            "2026-11-29 00:00:00Z",
        ] {
            assert!(!is_valid_timestamp(bad), "{bad:?} must be rejected");
        }
        let user_hash = "1".repeat(64);
        let root_id = "2".repeat(64);
        let loaded = LoadedBuild {
            version: 1,
            saved_build_id: compute_saved_build_id(&user_hash, &root_id).unwrap(),
            user_runtime_hash: user_hash,
            root_state_id: root_id,
            build_id: crate::build_identity::UNIDENTIFIED_BUILD_ID.into(),
            loaded_at: "2026-11-29T00:00:00Z".into(),
        };
        assert!(loaded.validate().is_err());
    }

    #[test]
    fn policy_only_root_check_requires_valid_matching_pin_without_split_brain() {
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        prepare_storage(&layout).unwrap();
        let artifact_dir = layout.resolve(locations::ARTIFACT_DIRECTORY);
        fs::create_dir(&artifact_dir).unwrap();
        chmod(&artifact_dir, 0o700);
        let user_hash = "1".repeat(64);
        let root_id = "2".repeat(64);
        let saved_build_id = compute_saved_build_id(&user_hash, &root_id).unwrap();
        let meta = SavedBuildMeta {
            version: 1,
            user_runtime_hash: user_hash.clone(),
            build_id: "0123456789abcdef0123456789abcdef01234567".into(),
            commit_subject: "pinned".into(),
            acceptance: Acceptance::Gated,
            spoken_login_contracts: vec![1],
        };
        let artifact_fd = open_directory(&artifact_dir).unwrap();
        write_private_json_at(
            &artifact_fd,
            locations::ACCOUNT_SAVED_BUILD_META_NAME,
            &meta,
        )
        .unwrap();
        let loaded = LoadedBuild {
            version: 1,
            saved_build_id,
            user_runtime_hash: user_hash.clone(),
            root_state_id: root_id.clone(),
            build_id: meta.build_id.clone(),
            loaded_at: "2026-11-29T00:00:00Z".into(),
        };
        write_loaded_build(&layout, &loaded).unwrap();

        assert!(should_use_policy_only_root_check(
            &layout,
            &CurrentRootState::Valid(root_id.clone())
        ));
        for state in [
            CurrentRootState::Pending,
            CurrentRootState::Absent,
            CurrentRootState::Unverified("corrupt".into()),
            CurrentRootState::Valid("3".repeat(64)),
        ] {
            assert!(!should_use_policy_only_root_check(&layout, &state));
        }

        // Matching split-brain suppress marker forces full root-work check.
        write_suppress_ready_record(
            &layout,
            &SuppressReadyRecord {
                version: 1,
                user_runtime_hash: user_hash,
                root_state_id: root_id.clone(),
                previous_root_state_id: "4".repeat(64),
            },
        )
        .unwrap();
        assert!(!should_use_policy_only_root_check(
            &layout,
            &CurrentRootState::Valid(root_id)
        ));
    }

    #[test]
    fn sanitize_commit_subject_strips_controls_and_bounds_utf8() {
        assert_eq!(sanitize_commit_subject("fix: foo\nbody line"), "fix: foo");
        assert_eq!(
            sanitize_commit_subject("hi\x07\x1b[31mthere"),
            "hi[31mthere"
        );
        let long = "é".repeat(200);
        let bounded = sanitize_commit_subject(&long);
        assert!(bounded.len() <= MAX_COMMIT_SUBJECT_BYTES);
        assert!(bounded.chars().all(|ch| ch == 'é'));
    }
}

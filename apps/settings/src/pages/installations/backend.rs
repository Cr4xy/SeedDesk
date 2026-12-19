//! Invokes `/usr/lib/seeddesk/seeddesk-saved-build` with sanitized env, bounded-timeout listing,
//! and unlinked regular-file stdio for `load` so closing Settings mid-switch never delivers
//! `SIGPIPE` to package-manager or user-space switch transactions.

use std::collections::hash_map::RandomState;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustix::fs::{open, unlink, Mode, OFlags};
use seeddesk_wait::{self as wait, Bounded, Output};

use super::model::{
    is_valid_hex64, parse_list_json, sanitize_multiline_tail, sanitize_single_line, Failure,
    Snapshot, StatusMessage, MAX_DETAIL_BYTES, MAX_DETAIL_LINES, MAX_SUCCESS_BYTES,
};

pub const HELPER_PATH: &str = "/usr/lib/seeddesk/seeddesk-saved-build";

const MAX_LIST_OUTPUT_BYTES: usize = 1024 * 1024;
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const STDIO_TAIL_BYTES: usize = 64 * 1024;

/// Exact line emitted by `/usr/lib/seeddesk/seeddesk-saved-build` only when Polkit
/// authorization did not complete and host/user state remained untouched.
const CLEAN_AUTH_CANCEL_LINE: &str =
    "Root-state authorization did not complete; user-space installation was not modified.";
const FALLBACK_SWITCH_COMPLETED_LINE: &str =
    "SeedDesk completed switching to the selected saved build.";
/// Prefix of the single completion summary line printed to stdout by
/// `seeddeskctl --saved-build-controller-v1 load-saved-build` on in-place loads.
const LOAD_SUMMARY_PREFIX: &str = "Saved build ";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Environment variables forwarded on `list` (read-only account runtime lookup).
const LIST_ALLOWED_ENV: &[&str] = &["HOME", "XDG_RUNTIME_DIR"];

/// Environment variables forwarded on `load --non-interactive` so Polkit GUI
/// authentication agents and the user's D-Bus/Wayland/X11 session remain
/// reachable without passing untrusted loader/interpreter variables.
const LOAD_ALLOWED_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_SESSION_ID",
    "XDG_SEAT",
    "XDG_VTNR",
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    "LANG",
    "LC_ALL",
    "LC_MESSAGES",
    "LANGUAGE",
];

pub trait Service: Send {
    fn list(&mut self) -> Result<Snapshot, Failure>;
    fn load(
        &mut self,
        saved_build_id: &str,
        requires_root_switch: bool,
    ) -> Result<StatusMessage, Failure>;
}

pub struct HostService {
    helper_path: String,
    list_timeout: Duration,
}

impl Default for HostService {
    fn default() -> Self {
        Self::new()
    }
}

impl HostService {
    #[must_use]
    pub fn new() -> Self {
        Self {
            helper_path: HELPER_PATH.to_owned(),
            list_timeout: LIST_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(super) fn with_helper(path: impl Into<String>) -> Self {
        Self {
            helper_path: path.into(),
            list_timeout: LIST_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(super) fn with_helper_and_list_timeout(
        path: impl Into<String>,
        list_timeout: Duration,
    ) -> Self {
        Self {
            helper_path: path.into(),
            list_timeout,
        }
    }

    fn base_command(&self, args: &[&str], allowed_env: &[&str], force_c_locale: bool) -> Command {
        let mut command = Command::new(&self.helper_path);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .current_dir("/");
        if force_c_locale {
            command.env("LC_ALL", "C");
        }
        for key in allowed_env {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command.args(args);
        command
    }

    /// Unlinked regular-file stdio avoids SIGPIPE if Settings closes mid-switch; no short timeout
    /// due to Polkit and DPkg::Lock::Timeout.
    fn run_load_helper(&self, saved_build_id: &str) -> Result<(i32, String, String), Failure> {
        let mut stdout_file = create_unlinked_temp_file().map_err(|_| Failure::Transport)?;
        let mut stderr_file = create_unlinked_temp_file().map_err(|_| Failure::Transport)?;
        let child_stdout = stdout_file.try_clone().map_err(|_| Failure::Transport)?;
        let child_stderr = stderr_file.try_clone().map_err(|_| Failure::Transport)?;

        let mut command = self.base_command(
            &["load", saved_build_id, "--non-interactive"],
            LOAD_ALLOWED_ENV,
            false,
        );
        command
            .stdout(Stdio::from(child_stdout))
            .stderr(Stdio::from(child_stderr));

        let mut child = command.spawn().map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                Failure::HelperMissing
            } else {
                Failure::CommandFailed(sanitize_multiline_tail(
                    &error.to_string(),
                    MAX_DETAIL_BYTES,
                    MAX_DETAIL_LINES,
                ))
            }
        })?;
        // Release parent's duplicate stdio handles owned by Command before waiting.
        drop(command);
        let status = child.wait().map_err(|_| Failure::Transport)?;
        let (stdout_bytes, stdout_truncated) = read_file_tail(&mut stdout_file, STDIO_TAIL_BYTES);
        let (stderr_bytes, stderr_truncated) = read_file_tail(&mut stderr_file, STDIO_TAIL_BYTES);
        Ok((
            status.code().unwrap_or(1),
            decode_tail_utf8(&stdout_bytes, stdout_truncated),
            decode_tail_utf8(&stderr_bytes, stderr_truncated),
        ))
    }
}

impl Service for HostService {
    fn list(&mut self) -> Result<Snapshot, Failure> {
        let mut stderr_file = create_unlinked_temp_file().map_err(|_| Failure::Transport)?;
        let child_stderr = stderr_file.try_clone().map_err(|_| Failure::Transport)?;
        let mut command = self.base_command(&["list", "--json"], LIST_ALLOWED_ENV, true);
        command.stderr(Stdio::from(child_stderr));

        let deadline = Instant::now() + self.list_timeout;
        let bound = || {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
        };
        match wait::bounded_output(&mut command, Output::Stdout, MAX_LIST_OUTPUT_BYTES, &bound) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(Failure::HelperMissing),
            Err(error) => Err(Failure::CommandFailed(sanitize_multiline_tail(
                &error.to_string(),
                MAX_DETAIL_BYTES,
                MAX_DETAIL_LINES,
            ))),
            Ok(Bounded::TimedOut) => Err(Failure::TimedOut),
            Ok(Bounded::TooLong) => Err(Failure::InvalidOutput),
            Ok(Bounded::Finished { status, output }) if status.success() => {
                parse_list_json(&output)
            }
            Ok(Bounded::Finished { output, .. }) => {
                let (err_bytes, err_truncated) = read_file_tail(&mut stderr_file, STDIO_TAIL_BYTES);
                let stderr = decode_tail_utf8(&err_bytes, err_truncated);
                let stdout = String::from_utf8_lossy(&output);
                Err(Failure::CommandFailed(extract_detail_tail(
                    &stderr, &stdout,
                )))
            }
        }
    }

    fn load(
        &mut self,
        saved_build_id: &str,
        _requires_root_switch: bool,
    ) -> Result<StatusMessage, Failure> {
        if !is_valid_hex64(saved_build_id) {
            return Err(Failure::InvalidOutput);
        }
        let (code, stdout, stderr) = self.run_load_helper(saved_build_id)?;
        if code == 0 {
            // Check cli.py's fallback completion banner on stderr BEFORE stdout
            // because root-switched runs always leave package-manager output in stdout.
            if stderr
                .lines()
                .any(|line| line.trim() == FALLBACK_SWITCH_COMPLETED_LINE)
            {
                return Ok(StatusMessage::SwitchCompleted);
            }
            // Extract only seeddeskctl's own trailing summary line so raw
            // apt-get/dpkg/pacman/dnf transcripts never leak into status:last.
            if let Some(summary) = extract_load_summary(&stdout) {
                return Ok(StatusMessage::HelperOutput(summary));
            }
            return Ok(StatusMessage::Prepared);
        }
        // Match exact clean-cancel banner (avoiding cached-state TOCTOU) so split-brain/unverified
        // failures are never masked as no-ops.
        if matches!(code, 126 | 127)
            && stderr
                .lines()
                .any(|line| line.trim() == CLEAN_AUTH_CANCEL_LINE)
        {
            let fallback = if code == 127 {
                extract_tty_fallback(&stderr)
            } else {
                None
            };
            return Err(Failure::AuthorizationCancelled(fallback));
        }
        let detail = extract_detail_tail(&stderr, &stdout);
        Err(Failure::CommandFailed(detail))
    }
}

fn create_unlinked_temp_file() -> io::Result<File> {
    let mut dirs: Vec<PathBuf> = Vec::with_capacity(2);
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        let candidate = PathBuf::from(runtime);
        if candidate.is_dir() {
            dirs.push(candidate);
        }
    }
    let tmp = std::env::temp_dir();
    if !dirs.iter().any(|existing| existing == &tmp) {
        dirs.push(tmp);
    }
    let mut last_error = io::Error::other("no writable temporary directory");
    for dir in &dirs {
        match create_unlinked_in(dir) {
            Ok(file) => return Ok(file),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn create_unlinked_in(dir: &Path) -> io::Result<File> {
    // Prefer an anonymous O_TMPFILE inode (zero directory entry, zero name
    // predictability), falling back to O_CREAT|O_EXCL with a randomized suffix
    // plus immediate unlink on filesystems without O_TMPFILE support.
    match open(
        dir,
        OFlags::RDWR | OFlags::TMPFILE | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    ) {
        Ok(fd) => return Ok(File::from(fd)),
        Err(
            rustix::io::Errno::OPNOTSUPP
            | rustix::io::Errno::ISDIR
            | rustix::io::Errno::INVAL
            | rustix::io::Errno::NOENT,
        ) => {}
        Err(errno) => return Err(io::Error::from(errno)),
    }

    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nonce = random_nonce(seq);
        let path = dir.join(format!(
            ".seeddesk-saved-build-stdio-{pid}-{nonce:016x}.tmp"
        ));
        match open(
            &path,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        ) {
            Ok(fd) => {
                let _ = unlink(&path);
                return Ok(File::from(fd));
            }
            Err(rustix::io::Errno::EXIST) => continue,
            Err(errno) => return Err(io::Error::from(errno)),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique stdio temporary file",
    ))
}

fn random_nonce(seq: u64) -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(seq);
    hasher.finish()
}

fn read_file_tail(file: &mut File, max_bytes: usize) -> (Vec<u8>, bool) {
    let Ok(len) = file.seek(SeekFrom::End(0)) else {
        return (Vec::new(), false);
    };
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let truncated = len > max_u64;
    let start = len.saturating_sub(max_u64);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return (Vec::new(), false);
    }
    let mut buf = Vec::new();
    let _ = file.take(max_u64).read_to_end(&mut buf);
    (buf, truncated)
}

pub(super) fn decode_tail_utf8(bytes: &[u8], truncated: bool) -> String {
    let slice = if truncated {
        // Drop any leading UTF-8 continuation bytes left over after tail seek.
        let mut start = 0;
        while start < bytes.len() && (bytes[start] & 0xC0) == 0x80 {
            start += 1;
        }
        &bytes[start..]
    } else {
        bytes
    };
    String::from_utf8_lossy(slice).into_owned()
}

fn extract_load_summary(stdout: &str) -> Option<String> {
    stdout.lines().rev().find_map(|raw| {
        let trimmed = raw.trim();
        trimmed
            .starts_with(LOAD_SUMMARY_PREFIX)
            .then(|| sanitize_single_line(trimmed, MAX_SUCCESS_BYTES))
            .filter(|line| !line.is_empty())
    })
}

fn extract_detail_tail(stderr: &str, stdout: &str) -> String {
    let err = sanitize_multiline_tail(stderr, MAX_DETAIL_BYTES, MAX_DETAIL_LINES);
    if !err.is_empty() {
        return err;
    }
    sanitize_multiline_tail(stdout, MAX_DETAIL_BYTES, MAX_DETAIL_LINES)
}

fn extract_tty_fallback(stderr: &str) -> Option<String> {
    let mut after_cancel = false;
    let mut lines = Vec::new();
    for line in stderr.lines() {
        if after_cancel {
            lines.push(line);
        } else if line.trim() == CLEAN_AUTH_CANCEL_LINE {
            after_cancel = true;
        }
    }
    let joined = lines.join("\n");
    let sanitized = sanitize_multiline_tail(&joined, MAX_DETAIL_BYTES, MAX_DETAIL_LINES);
    (!sanitized.is_empty()).then_some(sanitized)
}

//! Keeping a chat's private copy of one provider sign-in file and the
//! selected account's profile in step, for every Mutator that runs provider
//! CLIs in private homes.
//!
//! A provider CLI replaces its credential file atomically when it refreshes a
//! token, and some providers accept each refresh token only once. A chat
//! whose private copy refreshed but never reached the profile would leave the
//! profile, and every other chat and terminal that reads it, holding a token
//! the provider already retired. [`CredentialMirror`] therefore carries a
//! refresh in either direction while the chat's provider runs. For Claude, a
//! chat receives only the provider's own sign-in member, and only that member
//! is merged back into the profile, whose other members stay as they are.

use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    thread,
};

pub const MAX_MIRRORED_FILE_BYTES: u64 = 1024 * 1024;
pub const GEMINI_TOKEN_FILE_NAME: &str = "antigravity-oauth-token";
/// Claude's file also holds MCP/plugin secrets that chats must never read or overwrite.
const CLAUDE_SIGN_IN_MEMBER: &str = "claudeAiOauth";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MirroredFile {
    ClaudeCredentials,
    CodexAuth,
    GeminiToken,
}

impl MirroredFile {
    pub fn leaf(self) -> &'static str {
        match self {
            Self::ClaudeCredentials => ".credentials.json",
            Self::CodexAuth => "auth.json",
            Self::GeminiToken => GEMINI_TOKEN_FILE_NAME,
        }
    }

    /// Checks whether `bytes` match a valid CLI sign-in structure so a broken sandbox write cannot
    /// clobber the profile. Cannot verify account identity because tokens are opaque and any
    /// account field is agent-written.
    pub fn holds_sign_in(self, bytes: &[u8]) -> bool {
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            return false;
        };
        let text = |pointer: &str| {
            value
                .pointer(pointer)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
        };
        match self {
            Self::ClaudeCredentials => {
                text(&format!("/{CLAUDE_SIGN_IN_MEMBER}/accessToken"))
                    || text(&format!("/{CLAUDE_SIGN_IN_MEMBER}/refreshToken"))
            }
            Self::CodexAuth => {
                text("/tokens/access_token")
                    || text("/tokens/refresh_token")
                    || text("/OPENAI_API_KEY")
            }
            Self::GeminiToken => text("/token/access_token") || text("/token/refresh_token"),
        }
    }

    pub fn chat_copy(self, profile: &[u8]) -> Result<Option<Vec<u8>>> {
        match self {
            Self::CodexAuth | Self::GeminiToken => Ok(Some(profile.to_vec())),
            Self::ClaudeCredentials => {
                let mut object = match serde_json::from_slice::<serde_json::Value>(profile) {
                    Ok(serde_json::Value::Object(object)) => object,
                    Ok(_) | Err(_) => {
                        anyhow::bail!("the selected Claude sign-in file is not a JSON object")
                    }
                };
                let Some(member) = object.remove(CLAUDE_SIGN_IN_MEMBER) else {
                    return Ok(None);
                };
                let mut projected = serde_json::Map::with_capacity(1);
                projected.insert(CLAUDE_SIGN_IN_MEMBER.to_owned(), member);
                Ok(Some(serde_json::to_vec(&serde_json::Value::Object(
                    projected,
                ))?))
            }
        }
    }

    pub fn profile_update(self, profile: Option<&[u8]>, chat: &[u8]) -> Option<Vec<u8>> {
        if !self.holds_sign_in(chat) {
            return None;
        }
        match self {
            Self::CodexAuth | Self::GeminiToken => Some(chat.to_vec()),
            Self::ClaudeCredentials => {
                let mut chat_object = match serde_json::from_slice::<serde_json::Value>(chat) {
                    Ok(serde_json::Value::Object(object)) => object,
                    Ok(_) | Err(_) => return None,
                };
                let chat_sign_in = chat_object.remove(CLAUDE_SIGN_IN_MEMBER)?;
                let mut base = match profile {
                    None => serde_json::Map::new(),
                    Some(bytes) => match serde_json::from_slice::<serde_json::Value>(bytes) {
                        Ok(serde_json::Value::Object(object)) => object,
                        Ok(_) | Err(_) => return None,
                    },
                };
                if base.get(CLAUDE_SIGN_IN_MEMBER) == Some(&chat_sign_in) {
                    return None;
                }
                base.insert(CLAUDE_SIGN_IN_MEMBER.to_owned(), chat_sign_in);
                let serialized = serde_json::to_vec(&serde_json::Value::Object(base)).ok()?;
                if serialized.len() as u64 > MAX_MIRRORED_FILE_BYTES {
                    return None;
                }
                Some(serialized)
            }
        }
    }
}

/// Open a real directory the calling user owns, refusing a symlink or a
/// directory replaced while it was opened.
pub fn open_owned_real_directory(path: &Path, label: &str) -> Result<File> {
    #[allow(clippy::disallowed_methods)]
    // host-open: O_DIRECTORY opens only a folder, which never waits
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open {label} {}", path.display()))?;
    let opened = directory
        .metadata()
        .with_context(|| format!("inspect open {label} {}", path.display()))?;
    let named = fs::symlink_metadata(path)
        .with_context(|| format!("reinspect {label} {}", path.display()))?;
    ensure!(
        opened.is_dir()
            && opened.uid() == unsafe { libc::geteuid() }
            && named.is_dir()
            && !named.file_type().is_symlink()
            && named.uid() == opened.uid()
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "{label} {} changed while it was opened",
        path.display()
    );
    Ok(directory)
}

/// The path that names `directory` through this process's open descriptor,
/// so a path built on it cannot be redirected by a renamed or linked parent.
pub fn pinned_directory_path(directory: &File) -> PathBuf {
    PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        directory.as_raw_fd()
    ))
}

/// Read a regular, single-link file the calling user owns, of at most
/// `maximum` bytes, without following a final symlink. `None` when absent.
pub fn read_regular(path: &Path, maximum: u64) -> Result<Option<Vec<u8>>> {
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open scoped provider file"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.nlink() == 1
            && metadata.len() <= maximum,
        "unsafe scoped provider file"
    );
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(maximum + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= maximum,
        "scoped provider file exceeded its limit"
    );
    Ok(Some(bytes))
}

/// Restrict staged file to 0600 before writing bytes so secrets are never readable regardless of
/// umask.
pub fn replace_owner_only(path: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let mut replacement = seeddesk_atomic_file::Replacing::create_exact(path)?;
    let owner_only = fs::Permissions::from_mode(0o600);
    replacement.file().set_permissions(owner_only.clone())?;
    replacement.write_all(bytes.as_ref())?;
    replacement.commit_with_permissions(owner_only)
}

/// Copies one credential file (mode 0600) one-way from profile to private copy via
/// `MirroredFile::chat_copy`. Starts no watcher, never writes back to the profile, and leaves the
/// copy absent if no sign-in can be projected.
pub fn copy_credential_one_way(
    source_dir: &Path,
    dest_dir: &Path,
    file: MirroredFile,
) -> Result<()> {
    let leaf = file.leaf();
    let source = open_owned_real_directory(source_dir, "selected provider profile")?;
    let destination = open_owned_real_directory(dest_dir, "quarantine private provider profile")?;
    let source_path = pinned_directory_path(&source).join(leaf);
    let destination_path = pinned_directory_path(&destination).join(leaf);
    let copy = read_regular(&source_path, MAX_MIRRORED_FILE_BYTES)?
        .and_then(|bytes| file.chat_copy(&bytes).ok().flatten());
    if let Some(copy) = copy {
        replace_owner_only(&destination_path, &copy)?;
    } else {
        match fs::remove_file(&destination_path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("remove a previous quarantine provider login"),
        }
    }
    Ok(())
}

struct CredentialWatcher {
    stop: OwnedFd,
    worker: Option<thread::JoinHandle<()>>,
}

impl CredentialWatcher {
    fn spawn(
        thread_name: &str,
        notifications: OwnedFd,
        mut on_wake: impl FnMut() + Send + 'static,
    ) -> Result<Self> {
        let mut stop = [-1; 2];
        ensure!(
            unsafe { libc::pipe2(stop.as_mut_ptr(), libc::O_CLOEXEC) } == 0,
            "cannot create provider credential watcher stop signal"
        );
        let stop_reader = unsafe { OwnedFd::from_raw_fd(stop[0]) };
        let stop_writer = unsafe { OwnedFd::from_raw_fd(stop[1]) };
        let worker = thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                let mut descriptors = [
                    libc::pollfd {
                        fd: notifications.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: stop_reader.as_raw_fd(),
                        events: libc::POLLIN | libc::POLLHUP,
                        revents: 0,
                    },
                ];
                let mut buffer = [0_u8; 8192];
                loop {
                    let result = unsafe { libc::poll(descriptors.as_mut_ptr(), 2, -1) };
                    if result < 0 {
                        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    // A stream of unrelated native-state writes must not
                    // prevent cancellation or synchronization of the login.
                    for _ in 0..16 {
                        if unsafe {
                            libc::read(
                                notifications.as_raw_fd(),
                                buffer.as_mut_ptr().cast(),
                                buffer.len(),
                            )
                        } <= 0
                        {
                            break;
                        }
                    }
                    on_wake();
                    if descriptors[1].revents != 0 {
                        break;
                    }
                }
            })
            .context("start selected credential watcher")?;
        Ok(Self {
            stop: stop_writer,
            worker: Some(worker),
        })
    }
}

impl Drop for CredentialWatcher {
    fn drop(&mut self) {
        let _ = unsafe { libc::write(self.stop.as_raw_fd(), [1_u8].as_ptr().cast(), 1) };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn watch_pinned_directories(directories: &[&File]) -> Result<OwnedFd> {
    let descriptor = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    ensure!(descriptor >= 0, "cannot watch provider credential updates");
    let notifications = unsafe { OwnedFd::from_raw_fd(descriptor) };
    for directory in directories {
        let path = std::ffi::CString::new(
            pinned_directory_path(directory)
                .as_os_str()
                .as_encoded_bytes(),
        )?;
        let watch = unsafe {
            libc::inotify_add_watch(
                notifications.as_raw_fd(),
                path.as_ptr(),
                libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_DELETE,
            )
        };
        ensure!(
            watch >= 0,
            "cannot watch the selected provider credential directory"
        );
    }
    Ok(notifications)
}

/// One-way profile -> cell credential push; invokes on_sign_in before writing so the gateway knows
/// the token first.
pub struct CredentialPush {
    _watcher: CredentialWatcher,
}

impl CredentialPush {
    pub fn start(
        source: &Path,
        destination: &Path,
        file: MirroredFile,
        mut on_sign_in: impl FnMut(&[u8]) + Send + 'static,
    ) -> Result<Self> {
        let leaf = file.leaf();
        let source = open_owned_real_directory(source, "selected provider profile")?;
        let destination =
            open_owned_real_directory(destination, "quarantine private provider profile")?;
        let source_path = pinned_directory_path(&source).join(leaf);
        let destination_path = pinned_directory_path(&destination).join(leaf);
        // Install the watch on the profile folder before the first read so an
        // immediate renewal right after start is never missed.
        let notifications = watch_pinned_directories(&[&source])?;
        let initial = read_regular(&source_path, MAX_MIRRORED_FILE_BYTES)?
            .and_then(|bytes| file.chat_copy(&bytes).ok().flatten());
        if let Some(copy) = &initial {
            if file.holds_sign_in(copy) {
                on_sign_in(copy);
            }
            replace_owner_only(&destination_path, copy)?;
        } else {
            match fs::remove_file(&destination_path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).context("remove a previous quarantine provider login");
                }
            }
        }
        let mut previous = initial;
        let watcher =
            CredentialWatcher::spawn("quarantine-credentials", notifications, move || {
                // Retain the pinned descriptors until after the watcher stops.
                let _pins = (&source, &destination);
                let Ok(Some(raw)) = read_regular(&source_path, MAX_MIRRORED_FILE_BYTES) else {
                    return;
                };
                let Ok(Some(copy)) = file.chat_copy(&raw) else {
                    return;
                };
                if Some(&copy) == previous.as_ref() || !file.holds_sign_in(&copy) {
                    return;
                }
                on_sign_in(&copy);
                if replace_owner_only(&destination_path, &copy).is_ok() {
                    previous = Some(copy);
                }
            })?;
        Ok(Self { _watcher: watcher })
    }
}

/// Mirrors one credential file between profile and sandbox without mounting the profile, using
/// pinned directory FDs against symlinks and merging only Claude's `claudeAiOauth`. Propagates
/// valid sign-ins via `holds_sign_in` (never removals; sign-out stays in Settings), draining queued
/// events on drop.
pub struct CredentialMirror {
    _watcher: CredentialWatcher,
}

impl CredentialMirror {
    pub fn start(source: &Path, destination: &Path, file: MirroredFile) -> Result<Self> {
        let leaf = file.leaf();
        let source = open_owned_real_directory(source, "selected provider profile")?;
        let destination = open_owned_real_directory(destination, "private provider profile")?;
        let source_path = pinned_directory_path(&source).join(leaf);
        let destination_path = pinned_directory_path(&destination).join(leaf);
        let initial = read_regular(&source_path, MAX_MIRRORED_FILE_BYTES)?
            .and_then(|bytes| file.chat_copy(&bytes).ok().flatten());
        if let Some(copy) = &initial {
            replace_owner_only(&destination_path, copy)?;
        } else {
            match fs::remove_file(&destination_path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("remove a previous selected login"),
            }
        }
        let notifications = watch_pinned_directories(&[&source, &destination])?;
        let mut previous = initial;
        let watcher = CredentialWatcher::spawn("provider-credentials", notifications, move || {
            // Retain the pins until after the watcher has stopped.
            let _pins = (&source, &destination);
            if let (Ok(host), Ok(private)) = (
                read_regular(&source_path, MAX_MIRRORED_FILE_BYTES),
                read_regular(&destination_path, MAX_MIRRORED_FILE_BYTES),
            ) {
                let copy = match host.as_deref() {
                    None => Ok(None),
                    Some(bytes) => file.chat_copy(bytes),
                };
                if let Ok(copy) = copy {
                    // Host sign-in wins a concurrent refresh.
                    if copy != previous {
                        if let Some(bytes) = &copy {
                            if replace_owner_only(&destination_path, bytes).is_ok() {
                                previous = copy;
                            }
                        } else if fs::remove_file(&destination_path).is_ok()
                            || !destination_path.exists()
                        {
                            previous = None;
                        }
                    } else if let Some(bytes) = private.as_ref().filter(|_| private != previous) {
                        // A removed or unrecognisable private copy stays
                        // the chat's own; the profile keeps its sign-in.
                        if let Some(update) = file.profile_update(host.as_deref(), bytes) {
                            if replace_owner_only(&source_path, &update).is_ok() {
                                previous = file.chat_copy(&update).ok().flatten();
                            }
                        }
                    }
                }
            }
        })?;
        Ok(Self { _watcher: watcher })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct ObservedSignIn {
        bytes: Vec<u8>,
        cell_before: Option<Vec<u8>>,
    }

    struct SignInEvents {
        seen: seeddesk_wait::Shared<Vec<ObservedSignIn>>,
    }

    impl Default for SignInEvents {
        fn default() -> Self {
            Self {
                seen: seeddesk_wait::Shared::new(Vec::new()),
            }
        }
    }

    impl SignInEvents {
        fn push(&self, item: ObservedSignIn) {
            self.seen.update(|seen| seen.push(item));
        }

        fn wait_for_len(&self, expected: usize) -> Vec<ObservedSignIn> {
            self.seen
                .wait_until(&seeddesk_wait::Forever, |seen| seen.len() >= expected)
                .expect("Forever wait always yields once the condition holds")
                .clone()
        }
    }

    #[test]
    fn credential_push_notifies_before_writing_cell_and_is_strictly_one_way() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let cell = temporary.path().join("cell");
        fs::create_dir(&profile).unwrap();
        fs::create_dir(&cell).unwrap();

        let claude_v1 = br#"{"claudeAiOauth":{"accessToken":"tok-1","refreshToken":"ref-1"},"mcpOAuth":{"srv":"secret"}}"#;
        let claude_v2 = br#"{"claudeAiOauth":{"accessToken":"tok-2","refreshToken":"ref-2"},"mcpOAuth":{"srv":"secret"}}"#;
        let claude_v2b = br#"{"claudeAiOauth":{"accessToken":"tok-2b","refreshToken":"ref-2b"}}"#;
        let claude_cell_v3 =
            br#"{"claudeAiOauth":{"accessToken":"tok-cell","refreshToken":"ref-cell"}}"#;
        let expected_v1 = MirroredFile::ClaudeCredentials
            .chat_copy(claude_v1)
            .unwrap()
            .unwrap();
        let expected_v2 = MirroredFile::ClaudeCredentials
            .chat_copy(claude_v2)
            .unwrap()
            .unwrap();
        let expected_v2b = MirroredFile::ClaudeCredentials
            .chat_copy(claude_v2b)
            .unwrap()
            .unwrap();

        let profile_file = profile.join(".credentials.json");
        let cell_file = cell.join(".credentials.json");
        replace_owner_only(&profile_file, claude_v1).unwrap();

        let events = Arc::new(SignInEvents::default());
        let events_cb = Arc::clone(&events);
        let cell_file_cb = cell_file.clone();
        let push = CredentialPush::start(
            &profile,
            &cell,
            MirroredFile::ClaudeCredentials,
            move |bytes| {
                // Capture what is currently in the cell at the exact moment the
                // gateway callback runs: it MUST still hold the previous content,
                // never the new bytes yet.
                let cell_before = fs::read(&cell_file_cb).ok();
                events_cb.push(ObservedSignIn {
                    bytes: bytes.to_vec(),
                    cell_before,
                });
            },
        )
        .unwrap();

        let initial_events = events.wait_for_len(1);
        assert_eq!(initial_events[0].bytes, expected_v1);
        assert_eq!(initial_events[0].cell_before, None);
        assert_eq!(fs::read(&cell_file).unwrap(), expected_v1);

        replace_owner_only(&profile_file, claude_v2).unwrap();
        let renewed_events = events.wait_for_len(2);
        assert_eq!(renewed_events[1].bytes, expected_v2);
        assert_eq!(
            renewed_events[1].cell_before.as_deref(),
            Some(expected_v1.as_slice()),
            "on_sign_in must run before replace_owner_only updates the cell"
        );
        // Trigger a subsequent renewal and verify its callback observed v2 in the cell,
        // proving v2 was written right after v2's callback returned.
        replace_owner_only(&profile_file, claude_v2b).unwrap();
        let v2b_events = events.wait_for_len(3);
        assert_eq!(v2b_events[2].bytes, expected_v2b);
        assert_eq!(
            v2b_events[2].cell_before.as_deref(),
            Some(expected_v2.as_slice()),
            "previous renewal must have been written to cell right after its callback"
        );

        replace_owner_only(&cell_file, claude_cell_v3).unwrap();
        // Dropping ends the watcher thread cleanly (runs one final wake and joins).
        drop(push);

        assert_eq!(
            fs::read(&profile_file).unwrap(),
            claude_v2b,
            "cell changes must never flow back into the profile"
        );
        assert_eq!(
            events.seen.lock().len(),
            3,
            "cell changes must not add accepted sign-ins"
        );
    }

    #[test]
    fn credential_push_leaves_cell_untouched_when_profile_signs_out() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let cell = temporary.path().join("cell");
        fs::create_dir(&profile).unwrap();
        fs::create_dir(&cell).unwrap();

        let claude_v1 = br#"{"claudeAiOauth":{"accessToken":"tok-1","refreshToken":"ref-1"}}"#;
        let expected_v1 = MirroredFile::ClaudeCredentials
            .chat_copy(claude_v1)
            .unwrap()
            .unwrap();
        let profile_file = profile.join(".credentials.json");
        let cell_file = cell.join(".credentials.json");

        replace_owner_only(&profile_file, claude_v1).unwrap();
        let events = Arc::new(SignInEvents::default());
        let events_cb = Arc::clone(&events);
        let cell_file_cb = cell_file.clone();
        let push = CredentialPush::start(
            &profile,
            &cell,
            MirroredFile::ClaudeCredentials,
            move |bytes| {
                events_cb.push(ObservedSignIn {
                    bytes: bytes.to_vec(),
                    cell_before: fs::read(&cell_file_cb).ok(),
                });
            },
        )
        .unwrap();
        assert_eq!(events.wait_for_len(1).len(), 1);
        assert_eq!(fs::read(&cell_file).unwrap(), expected_v1);

        // Delete the profile file and drop `push`: Drop wakes the watcher so `on_wake`
        // runs with the profile absent, then joins the thread cleanly.
        fs::remove_file(&profile_file).unwrap();
        drop(push);

        assert!(!profile_file.exists());
        assert_eq!(
            fs::read(&cell_file).unwrap(),
            expected_v1,
            "deleting the profile sign-in must leave the cell's existing copy untouched"
        );
        assert_eq!(events.seen.lock().len(), 1);

        // Case 2: Profile overwritten with a signed-out JSON object (no `claudeAiOauth`),
        // followed by a later valid sign-in that proves the cell kept `expected_v1`
        // across the signed-out state.
        let claude_v2 = br#"{"claudeAiOauth":{"accessToken":"tok-2","refreshToken":"ref-2"}}"#;
        let expected_v2 = MirroredFile::ClaudeCredentials
            .chat_copy(claude_v2)
            .unwrap()
            .unwrap();
        replace_owner_only(&profile_file, claude_v1).unwrap();
        let events2 = Arc::new(SignInEvents::default());
        let events2_cb = Arc::clone(&events2);
        let cell_file_cb2 = cell_file.clone();
        let push2 = CredentialPush::start(
            &profile,
            &cell,
            MirroredFile::ClaudeCredentials,
            move |bytes| {
                events2_cb.push(ObservedSignIn {
                    bytes: bytes.to_vec(),
                    cell_before: fs::read(&cell_file_cb2).ok(),
                });
            },
        )
        .unwrap();
        assert_eq!(events2.wait_for_len(1).len(), 1);

        replace_owner_only(&profile_file, b"{}").unwrap();
        drop(push2);
        assert_eq!(
            fs::read(&cell_file).unwrap(),
            expected_v1,
            "replacing the profile with a signed-out file must leave the cell's copy untouched"
        );
        assert_eq!(events2.seen.lock().len(), 1);

        // And a fresh push that starts from `v1`, sees sign-out, then a later renewal `v2`,
        // observes `expected_v1` still in the cell right when `v2` arrives.
        replace_owner_only(&profile_file, claude_v1).unwrap();
        let events3 = Arc::new(SignInEvents::default());
        let events3_cb = Arc::clone(&events3);
        let cell_file_cb3 = cell_file.clone();
        let push3 = CredentialPush::start(
            &profile,
            &cell,
            MirroredFile::ClaudeCredentials,
            move |bytes| {
                events3_cb.push(ObservedSignIn {
                    bytes: bytes.to_vec(),
                    cell_before: fs::read(&cell_file_cb3).ok(),
                });
            },
        )
        .unwrap();
        assert_eq!(events3.wait_for_len(1).len(), 1);
        fs::remove_file(&profile_file).unwrap();
        replace_owner_only(&profile_file, claude_v2).unwrap();
        let seen3 = events3.wait_for_len(2);
        assert_eq!(seen3[1].bytes, expected_v2);
        assert_eq!(
            seen3[1].cell_before.as_deref(),
            Some(expected_v1.as_slice()),
            "cell must have retained v1 until v2 arrived"
        );
        drop(push3);
        assert_eq!(fs::read(&cell_file).unwrap(), expected_v2);
    }

    #[test]
    fn credential_push_catches_renewal_written_immediately_after_start_from_empty_profile() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let cell = temporary.path().join("cell");
        fs::create_dir(&profile).unwrap();
        fs::create_dir(&cell).unwrap();

        let codex_v1 = br#"{"tokens":{"access_token":"codex-1","account_id":"acct-1"}}"#;
        let events = Arc::new(SignInEvents::default());
        let events_cb = Arc::clone(&events);
        let push = CredentialPush::start(&profile, &cell, MirroredFile::CodexAuth, move |bytes| {
            events_cb.push(ObservedSignIn {
                bytes: bytes.to_vec(),
                cell_before: None,
            });
        })
        .unwrap();

        // Write right after start; the watch was installed before the first read.
        replace_owner_only(&profile.join("auth.json"), codex_v1).unwrap();
        let seen = events.wait_for_len(1);
        assert_eq!(seen[0].bytes, codex_v1);
        drop(push);
        assert_eq!(fs::read(cell.join("auth.json")).unwrap(), codex_v1);
    }
}

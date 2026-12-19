//! Worker-only catalog selection and lazy native image preparation; confers no caller, process,
//! launch, notification, or action authority. Neither a catalog counter nor X-Flatpak proves an
//! installation or caller.

use super::Application;
use anyhow::{ensure, Context, Result};
use seeddesk_core::{
    digest,
    launch_image::{
        ExpectedImage, LaunchImageDeclaration, PinnedSystemImage, MAX_EXECUTABLE_PATH_BYTES,
    },
    system_executables,
};
use serde::Serialize;
use std::{
    fs::{self, Metadata, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

/// Existing scanner limits still bound nodes (4096) and nesting (two levels).
/// Each read consumes at most this many bytes plus one overflow sentinel.
pub const MAX_SOURCE_BYTES: usize = 1024 * 1024;
pub const MAX_SOURCE_PATH_BYTES: usize = 4096;
pub const MAX_SOURCE_REFERENCE_BYTES: usize = 1024;
pub const MAX_DESKTOP_ID_BYTES: usize = 256;
pub const MAX_NATIVE_EXEC_BYTES: usize = 64 * 1024;
pub const MAX_NATIVE_ARGUMENTS: usize = 256;
pub const MAX_EXECUTABLE_SEARCH_DIRECTORIES: usize = 16;
const CONTENT_DOMAIN: &[u8] = b"SeedDesk selected desktop-entry content v1\0";
const LOCATION_DOMAIN: &[u8] = b"SeedDesk selected desktop-entry location v1\0";
const LAUNCH_SOURCE_DOMAIN: &[u8] = b"SeedDesk selected desktop-entry launch source v1\0";

/// Installed recipe declaration; never inferred from an app name or mailto
/// association. Native image admission and source freshness are separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmailProfile {
    Mailto,
    MailtoAttachments,
}

/// Cheap consistency evidence, including replacement and same-length writes.
/// This does not claim that writable bytes are frozen or that root is hostile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Stamp {
    device: u64,
    inode: u64,
    length: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn of(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            length: metadata.len(),
            mode: metadata.mode(),
            uid: metadata.uid(),
            gid: metadata.gid(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Consistency {
    reference: Stamp,
    target: Stamp,
}

/// One read feeds both the existing parser and the optional stronger facet.
/// Failure of a consistency observation removes only the facet; existing
/// bounded/UTF-8/parser behavior remains the ordinary catalog's decision.
pub fn read_selected_bytes(path: &Path) -> io::Result<(Vec<u8>, Option<Consistency>)> {
    read_selected_bytes_with(path, || {})
}

fn read_selected_bytes_with(
    path: &Path,
    after_read: impl FnOnce(),
) -> io::Result<(Vec<u8>, Option<Consistency>)> {
    let reference = fs::symlink_metadata(path).ok().map(|m| Stamp::of(&m));
    let target = fs::metadata(path).ok().map(|m| Stamp::of(&m));
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let before = Stamp::of(&metadata);
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_SOURCE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(io::Error::other("file exceeds the reading limit"));
    }
    after_read();
    let consistent = (|| {
        let reference = reference?;
        let target = target?;
        (target == before
            && target.length == bytes.len() as u64
            && target == Stamp::of(&file.metadata().ok()?)
            && target == Stamp::of(&fs::metadata(path).ok()?)
            && reference == Stamp::of(&fs::symlink_metadata(path).ok()?))
        .then_some(Consistency { reference, target })
    })();
    Ok((bytes, consistent))
}

/// Winning desktop-entry location, bytes, and metadata at scan time without opening any executable.
/// Location key (lowercase SHA256) survives edits; revision hashes every raw byte including
/// comments, whitespace, and line endings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledSource {
    root: PathBuf,
    path: PathBuf,
    reference: PathBuf,
    desktop_id: String,
    installation_key: String,
    content_revision: String,
    consistency: Consistency,
    direct_exec: bool,
    email_profile: Option<EmailProfile>,
}

impl InstalledSource {
    pub fn from_read(
        root: &Path,
        path: &Path,
        desktop_id: &str,
        bytes: &[u8],
        consistency: Consistency,
        direct_exec: bool,
    ) -> Option<Self> {
        let reference = path.strip_prefix(root).ok()?;
        if !clean_absolute(root)
            || !clean_absolute(path)
            || reference.as_os_str().is_empty()
            || reference.as_os_str().len() > MAX_SOURCE_REFERENCE_BYTES
            || reference
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            || desktop_id.is_empty()
            || desktop_id.len() > MAX_DESKTOP_ID_BYTES
            || bytes.len() > MAX_SOURCE_BYTES
        {
            return None;
        }
        let mut location = Vec::with_capacity(
            LOCATION_DOMAIN.len() + MAX_SOURCE_PATH_BYTES + MAX_SOURCE_REFERENCE_BYTES + 16,
        );
        location.extend_from_slice(LOCATION_DOMAIN);
        for part in [
            root.as_os_str().as_encoded_bytes(),
            reference.as_os_str().as_encoded_bytes(),
        ] {
            location.extend_from_slice(&(part.len() as u64).to_le_bytes());
            location.extend_from_slice(part);
        }
        Some(Self {
            root: root.to_owned(),
            path: path.to_owned(),
            reference: reference.to_owned(),
            desktop_id: desktop_id.to_owned(),
            installation_key: format!(
                "desktop-source-v1:{}",
                digest::hex(digest::sha256(&location))
            ),
            content_revision: content_revision(bytes),
            consistency,
            direct_exec,
            email_profile: None,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    #[cfg(test)]
    pub fn reference(&self) -> &Path {
        &self.reference
    }
    pub fn desktop_id(&self) -> &str {
        &self.desktop_id
    }
    pub fn installation_key(&self) -> &str {
        &self.installation_key
    }
    pub fn content_revision(&self) -> &str {
        &self.content_revision
    }

    pub fn with_email_profile(mut self, profile: Option<EmailProfile>) -> Self {
        self.email_profile = profile;
        self
    }

    pub fn email_profile(&self) -> Option<EmailProfile> {
        self.email_profile
    }

    /// Worker-only, bounded source re-read. Equality includes selected leaf
    /// and target inode/metadata, so identical-text replacement is stale too.
    fn ensure_current(&self) -> Result<()> {
        let (bytes, consistency) =
            read_selected_bytes(self.path()).context("read selected desktop source")?;
        ensure!(
            consistency.as_ref() == Some(&self.consistency)
                && content_revision(&bytes) == self.content_revision,
            "selected desktop source changed"
        );
        Ok(())
    }
}

fn clean_absolute(path: &Path) -> bool {
    // Path::components normalizes interior `.` and repeated separators; check
    // the actual captured spelling instead of silently changing its meaning.
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.first() == Some(&b'/')
        && bytes.len() <= MAX_SOURCE_PATH_BYTES
        && !bytes.contains(&0)
        && (bytes.len() == 1
            || bytes[1..]
                .split(|byte| *byte == b'/')
                .all(|part| !part.is_empty() && part != b"." && part != b".."))
}

/// Capture the whole ordered scanner context or refuse it; truncation could
/// silently pick a different executable. This clones paths, never probes them.
pub fn bounded_executable_search(search: &[PathBuf]) -> Option<Arc<[PathBuf]>> {
    (search.len() <= MAX_EXECUTABLE_SEARCH_DIRECTORIES
        && search.iter().all(|path| clean_absolute(path)))
    .then(|| Arc::from(search))
}

fn content_revision(bytes: &[u8]) -> String {
    let mut input = Vec::with_capacity(CONTENT_DOMAIN.len() + bytes.len());
    input.extend_from_slice(CONTENT_DOMAIN);
    input.extend_from_slice(bytes);
    digest::hex(digest::sha256(&input))
}

/// Worker-only selection provenance distinct from location/preference keys so raw edits,
/// identical-text replacements, and search-order changes cannot mislabel older launches. Inputs are
/// pre-bounded at scan time.
fn launch_source_key(source: &InstalledSource, search: &[PathBuf]) -> String {
    let mut bytes = Vec::with_capacity(4096);
    bytes.extend_from_slice(LAUNCH_SOURCE_DOMAIN);
    let mut frame = |part: &[u8]| {
        bytes.extend_from_slice(&(part.len() as u64).to_le_bytes());
        bytes.extend_from_slice(part);
    };
    frame(source.installation_key.as_bytes());
    frame(source.content_revision.as_bytes());
    frame(source.desktop_id.as_bytes());
    // Fixed-size scalar metadata; this serialization cannot contain input text.
    frame(&serde_json::to_vec(&source.consistency).expect("scalar source stamp"));
    for path in search {
        frame(path.as_os_str().as_encoded_bytes());
    }
    format!("desktop-launch-v1:{}", digest::hex(digest::sha256(&bytes)))
}

/// An immutable clone of one cached winning recipe and its selected facet.
/// The caller carries its own catalog snapshot/fingerprint and must reject
/// results if the current recipe/source/snapshot no longer matches this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedApplication {
    application: Application,
    source: InstalledSource,
    executable_search: Arc<[PathBuf]>,
    launch_declaration: Option<LaunchImageDeclaration>,
}

impl SelectedApplication {
    pub fn new(
        application: Application,
        source: InstalledSource,
        executable_search: Arc<[PathBuf]>,
        launch_declaration: Option<LaunchImageDeclaration>,
    ) -> Self {
        Self {
            application,
            source,
            executable_search,
            launch_declaration,
        }
    }
    pub fn application(&self) -> &Application {
        &self.application
    }
    pub fn source(&self) -> &InstalledSource {
        &self.source
    }
    pub fn executable_search(&self) -> &[PathBuf] {
        &self.executable_search
    }

    /// Cached selection only: no file is opened or hashed here. The broker's
    /// launch worker independently resolves protected native bytes and retains
    /// their exact revision. This initial declaration cannot approve an action.
    pub fn declaration_for_launch(&self) -> Option<&LaunchImageDeclaration> {
        self.launch_declaration.as_ref()
    }

    /// Runs synchronously on the caller's worker (never dispatch) and pins one image under core's
    /// inclusive 128 MiB limit. Produces expected-image matcher metadata only, never caller or
    /// launch authority, even when declared on a D-Bus-activatable recipe.
    pub fn prepare_native(self) -> Result<PreparedNativeApplication> {
        self.prepare_with(pin_native)
    }

    fn prepare_with(
        self,
        pin: impl FnOnce(&str) -> Result<(PathBuf, PinnedSystemImage)>,
    ) -> Result<PreparedNativeApplication> {
        let executable = self.native_candidate()?;
        self.source.ensure_current()?;
        // Pin or refuse the first PATH match; never skip an unprotected shadow for a later
        // protected binary.
        let candidate = super::autostart::executable(executable, &self.executable_search)
            .context("declared native executable is absent from its captured search path")?;
        let (executable, image) = pin(candidate
            .to_str()
            .context("native candidate path is not UTF-8")?)?;
        // Root aliases may resolve to a loader/interpreter under another name.
        ensure!(
            !unsupported_executable(&executable),
            "resolved executable is a launcher or interpreter"
        );
        self.source.ensure_current()?;
        image.ensure_consistent()?;
        let declaration = LaunchImageDeclaration {
            source_key: launch_source_key(&self.source, &self.executable_search),
            expected: ExpectedImage::System {
                executable: executable
                    .to_str()
                    .context("native executable path is not UTF-8")?
                    .to_owned(),
                revision: Some(image.revision().clone()),
            },
        };
        declaration.validate()?;
        Ok(PreparedNativeApplication {
            selected: self,
            declaration,
            executable,
            _image: image,
        })
    }

    fn native_candidate(&self) -> Result<&str> {
        let application = &self.application;
        ensure!(
            self.source.direct_exec
                && application.desktop_id == self.source.desktop_id
                && application.flatpak.is_none()
                && !application.terminal
                && !self
                    .source
                    .root()
                    .components()
                    .any(|c| c.as_os_str() == "flatpak"),
            "selected recipe is not a direct native application"
        );
        ensure!(
            !application.exec.is_empty()
                && application.exec.len() <= MAX_NATIVE_EXEC_BYTES
                && application.command.len() <= MAX_NATIVE_ARGUMENTS
                && application
                    .command
                    .iter()
                    .try_fold(0usize, |total, arg| total.checked_add(arg.len()))
                    .is_some_and(|bytes| bytes <= MAX_NATIVE_EXEC_BYTES),
            "native Exec is missing or exceeds its bounds"
        );
        let executable = application
            .command
            .first()
            .context("native Exec has no executable")?;
        // Admit one literal absolute or bare first word. Expansion remains
        // the existing Exec parser's job; quoted/escaped executable recipes
        // wait for a separately resolved policy rather than guessing a loader.
        ensure!(
            application.exec.split_ascii_whitespace().next() == Some(executable.as_str())
                && executable.len() <= MAX_EXECUTABLE_PATH_BYTES
                && !executable.contains(['%', '"', '\\', '\''])
                && (clean_absolute(Path::new(executable)) || !executable.contains('/'))
                && !unsupported_executable(Path::new(executable))
                && !application.exec.chars().any(char::is_control)
                && valid_exec_shape(&application.exec),
            "native Exec is ambiguous or names a launcher/interpreter"
        );
        Ok(executable)
    }
}

/// Scanner-worker preparation, reusing its exact executable search vector.
/// This performs the ordinary first-executable probe, never image hashing.
pub fn snapshot_launch_declaration(
    application: &Application,
    source: &InstalledSource,
    search: &Arc<[PathBuf]>,
) -> Option<LaunchImageDeclaration> {
    let selected = SelectedApplication::new(
        application.clone(),
        source.clone(),
        Arc::clone(search),
        None,
    );
    let executable = selected.native_candidate().ok()?;
    let candidate = super::autostart::executable(executable, search)?;
    // Eligibility and protected resolution belong to the launch worker. An
    // unsupported image yields no fact, preserving ordinary launch behavior.
    let declaration = LaunchImageDeclaration {
        source_key: launch_source_key(source, search),
        expected: ExpectedImage::System {
            executable: candidate.to_str()?.to_owned(),
            revision: None,
        },
    };
    declaration.validate().ok()?;
    Some(declaration)
}

// Validate only the supported shape, without interpreting another argv recipe.
fn valid_exec_shape(exec: &str) -> bool {
    let Ok(unescaped) = super::unescape(exec) else {
        return false;
    };
    let mut quoted = false;
    let mut chars = unescaped.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => {
                if chars.next().is_none() {
                    return false;
                }
            }
            '%' => {
                if !matches!(
                    chars.next(),
                    Some('%' | 'f' | 'F' | 'u' | 'U' | 'c' | 'i' | 'k')
                ) {
                    return false;
                }
            }
            '\'' | '`' | '$' | ';' | '|' | '&' | '<' | '>' => return false,
            _ => {}
        }
    }
    !quoted
}

/// This is a conservative recipe exclusion, not a universal claim that every
/// root ELF is an application. Parent policy still owns full recipe approval.
fn unsupported_executable(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return true;
    };
    matches!(
        name,
        "sh" | "bash"
            | "dash"
            | "ash"
            | "zsh"
            | "fish"
            | "ksh"
            | "csh"
            | "tcsh"
            | "env"
            | "busybox"
            | "flatpak"
            | "bwrap"
            | "snap"
            | "gio"
            | "xdg-open"
            | "gtk-launch"
            | "gtk4-launch"
            | "gapplication"
            | "systemd-run"
            | "dbus-run-session"
            | "dbus-launch"
            | "nohup"
            | "setsid"
            | "nice"
            | "ionice"
            | "systemctl"
            | "x-terminal-emulator"
            | "xterm"
            | "gnome-terminal"
            | "konsole"
            | "wezterm"
            | "alacritty"
            | "kitty"
            | "foot"
            | "chrt"
            | "taskset"
            | "timeout"
            | "xargs"
            | "sudo"
            | "su"
            | "runuser"
            | "pkexec"
            | "node"
            | "nodejs"
            | "deno"
            | "bun"
            | "java"
            | "js"
            | "gjs"
            | "qjs"
            | "mono"
            | "dotnet"
            | "wine"
            | "wine64"
            | "electron"
            | "awk"
            | "gawk"
            | "mawk"
            | "tclsh"
            | "wish"
            | "guile"
            | "racket"
            | "R"
            | "Rscript"
    ) || [
        "python", "pypy", "perl", "ruby", "lua", "php", "tclsh", "wish", "electron", "ld-linux",
        "ld-musl", "ld.so", "ld-", "ld64.",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

fn pin_native(executable: &str) -> Result<(PathBuf, PinnedSystemImage)> {
    let resolved =
        system_executables::resolved_system_executable(executable, "selected desktop application")?;
    ensure!(
        !unsupported_executable(&resolved),
        "resolved executable is a launcher or interpreter"
    );
    let image = PinnedSystemImage::open(
        resolved
            .to_str()
            .context("native executable path is not UTF-8")?,
        None,
    )?;
    Ok((resolved, image))
}

#[derive(Debug)]
pub struct PreparedNativeApplication {
    selected: SelectedApplication,
    declaration: LaunchImageDeclaration,
    executable: PathBuf,
    // Keep the exact file pinned throughout the prepared object's lifetime.
    _image: PinnedSystemImage,
}

impl PreparedNativeApplication {
    pub fn selected(&self) -> &SelectedApplication {
        &self.selected
    }
    pub fn declaration(&self) -> &LaunchImageDeclaration {
        &self.declaration
    }
    pub fn executable(&self) -> &Path {
        &self.executable
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn revision(&self) -> &seeddesk_core::launch_image::ImageRevision {
        self._image.revision()
    }
    pub fn image(&self) -> &PinnedSystemImage {
        &self._image
    }

    /// Worker-only freshness check immediately before committing a prepared
    /// launch. Catalog membership and caller authority remain with the owner.
    pub fn ensure_consistent(&self) -> Result<()> {
        self.selected.source.ensure_current()?;
        self._image.ensure_consistent()
    }
}

#[cfg(test)]
#[path = "installed_source_tests.rs"]
mod tests;

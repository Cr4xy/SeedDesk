//! Bounded declarations and exact executable-image fingerprints.
//!
//! These are descriptions, never capabilities. Deserializing an authenticated
//! fact does not authenticate its sender or the named process. Callers must
//! independently establish process lifetime, actual executable, launch ancestry,
//! domain and holder/bus authority. No process files are read here.
//!
//! Resolve and hash on a worker, outside dispatch. A retained file prevents inode
//! reuse; it does not freeze writable bytes. Protected system paths and metadata
//! consistency are admission checks, not a claim that root cannot change a file.

use crate::{
    desktop_protocol::{validate_application_spec, ApplicationSpec},
    process_facts::ProcessReference,
    system_executables,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::Path,
    str::FromStr,
};

pub const MAX_SOURCE_KEY_BYTES: usize = 256;
pub const MAX_EXECUTABLE_PATH_BYTES: usize = 1024;
/// Sanity bound on one fingerprinted executable, far above any real program;
/// hashing streams through a fixed buffer, so it is never allocated.
pub const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub const MAX_APPLICATION_RECIPE_BYTES: usize = 256 * 1024;
const HASH_BUFFER_BYTES: usize = 64 * 1024;
/// Revision v1 is SHA-256 of this exact prefix followed by every executable byte,
/// including its ELF header. No path, metadata, registry spec or build ID enters
/// the digest. The NUL terminates the versioned domain, not the executable.
const REVISION_DOMAIN: &[u8] = b"SeedDesk executable-image revision v1\0";

/// Opaque, canonical 64-character lowercase hexadecimal SHA-256 revision.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ImageRevision(String);

impl ImageRevision {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ImageRevision {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        ensure!(
            value.len() == 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "image revision must be 64 lowercase hexadecimal characters"
        );
        Ok(Self(value.to_owned()))
    }
}

impl TryFrom<String> for ImageRevision {
    type Error = anyhow::Error;
    fn try_from(value: String) -> Result<Self> {
        value.parse()
    }
}

impl fmt::Display for ImageRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ImageRevision {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = ImageRevision;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("64 lowercase hexadecimal characters")
            }
            fn visit_str<E: serde::de::Error>(
                self,
                value: &str,
            ) -> std::result::Result<Self::Value, E> {
                value.parse().map_err(E::custom)
            }
        }
        d.deserialize_str(Visitor)
    }
}

/// Revision of the complete declared application recipe, not executable bytes.
/// Like an image revision, this is a description and grants no authority.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApplicationRecipeRevision(ImageRevision);

impl ApplicationRecipeRevision {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl FromStr for ApplicationRecipeRevision {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        Ok(Self(value.parse()?))
    }
}

impl TryFrom<String> for ApplicationRecipeRevision {
    type Error = anyhow::Error;
    fn try_from(value: String) -> Result<Self> {
        value.parse()
    }
}

impl fmt::Display for ApplicationRecipeRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// SHA-256 of `SeedDesk application-recipe revision v1\0` plus compact JSON of the full validated
/// spec (fixed field/BTreeMap order, no path resolution/substitution/I/O, independent of background
/// portal digest). Call on a worker; stops at 256 KiB before shared validation formats untrusted
/// fields.
pub fn application_recipe_revision(spec: &ApplicationSpec) -> Result<ApplicationRecipeRevision> {
    struct BoundedHash {
        hash: Sha256,
        bytes: usize,
    }
    impl io::Write for BoundedHash {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > MAX_APPLICATION_RECIPE_BYTES - self.bytes {
                return Err(io::Error::other("application recipe exceeds 256 KiB"));
            }
            self.bytes += bytes.len();
            self.hash.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut writer = BoundedHash {
        hash: Sha256::new(),
        bytes: 0,
    };
    writer
        .hash
        .update(b"SeedDesk application-recipe revision v1\0");
    serde_json::to_writer(&mut writer, spec).context("serialize bounded application recipe")?;
    validate_application_spec(spec).context("validate application recipe")?;
    Ok(ApplicationRecipeRevision(ImageRevision(
        crate::digest::hex(writer.hash.finalize()),
    )))
}

/// Select an expected image. Resolution and admission remain the caller's job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExpectedImage {
    /// Select the accepted registry's resolved executable, not a caller path.
    Registered {
        #[serde(deserialize_with = "deserialize_application_id")]
        application_id: String,
        /// Optional exact native-byte precondition; absence selects the current
        /// accepted registry payload. This grants no launch rights.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<ImageRevision>,
    },
    /// Select a protected, resolved native ELF through [`PinnedSystemImage`].
    System {
        #[serde(deserialize_with = "deserialize_executable_path")]
        executable: String,
        /// None gathers best-effort metadata without failing launch; Some requires pinning that
        /// exact revision.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<ImageRevision>,
    },
}

impl ExpectedImage {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Registered { application_id, .. } => validate_application_id(application_id),
            Self::System { executable, .. } => validate_executable_path(executable),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchImageDeclaration {
    /// Opaque printable ASCII; separators carry no policy namespace semantics.
    #[serde(deserialize_with = "deserialize_source_key")]
    pub source_key: String,
    pub expected: ExpectedImage,
}

impl LaunchImageDeclaration {
    pub fn validate(&self) -> Result<()> {
        validate_source_key(&self.source_key)?;
        self.expected.validate()
    }
}

/// Descriptive wire fact; neither construction nor decoding grants authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthenticatedImage {
    #[serde(deserialize_with = "deserialize_source_key")]
    pub source_key: String,
    pub revision: ImageRevision,
    /// Original actual target spec captured for this launch, never inferred
    /// from the selected expected image or a replacement registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_recipe: Option<ApplicationRecipeRevision>,
    #[serde(deserialize_with = "deserialize_nonzero_identity")]
    pub device: u64,
    #[serde(deserialize_with = "deserialize_nonzero_identity")]
    pub inode: u64,
    #[serde(deserialize_with = "deserialize_subject")]
    pub subject: ProcessReference,
}

impl AuthenticatedImage {
    pub fn validate(&self) -> Result<()> {
        validate_source_key(&self.source_key)?;
        ensure!(
            self.device != 0 && self.inode != 0,
            "image fact must name a nonzero device and inode"
        );
        validate_subject(self.subject)
    }
}

fn deserialize_nonzero_identity<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<u64, D::Error> {
    let value = u64::deserialize(d)?;
    if value == 0 {
        return Err(serde::de::Error::custom(
            "image device and inode must be nonzero",
        ));
    }
    Ok(value)
}

fn validate_source_key(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= MAX_SOURCE_KEY_BYTES
            && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b':')),
        "image source key must contain 1 to 256 ASCII letters, digits or . _ - / :"
    );
    Ok(())
}

fn validate_application_id(value: &str) -> Result<()> {
    // The registry's private desktop-protocol validator uses this grammar.
    ensure!(
        !value.is_empty()
            && value.len() <= 64
            && !value.bytes().all(|b| b == b'.')
            && value.bytes().all(|b| b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'-' | b'_' | b'.')),
        "image application identifier must use the registry's lowercase identifier grammar"
    );
    Ok(())
}

fn validate_executable_path(value: &str) -> Result<()> {
    // Check raw segments: Path::components normalizes away interior `.`.
    ensure!(
        value.len() <= MAX_EXECUTABLE_PATH_BYTES
            && value.starts_with('/')
            && value.len() > 1
            && !value.chars().any(char::is_control)
            && value[1..]
                .split('/')
                .all(|c| !c.is_empty() && c != "." && c != ".."),
        "image executable must be a clean absolute UTF-8 path of at most 1024 bytes"
    );
    Ok(())
}

fn validate_subject(subject: ProcessReference) -> Result<()> {
    ensure!(
        subject.pid != 0 && subject.start_ticks != 0,
        "image subject must name a nonzero process and birth time"
    );
    Ok(())
}

fn deserialize_subject<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<ProcessReference, D::Error> {
    let subject = ProcessReference::deserialize(d)?;
    validate_subject(subject).map_err(serde::de::Error::custom)?;
    Ok(subject)
}

fn deserialize_string<'de, D: serde::Deserializer<'de>>(
    d: D,
    validate: fn(&str) -> Result<()>,
) -> std::result::Result<String, D::Error> {
    struct Visitor(fn(&str) -> Result<()>);
    impl serde::de::Visitor<'_> for Visitor {
        type Value = String;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded image declaration string")
        }
        fn visit_str<E: serde::de::Error>(self, value: &str) -> std::result::Result<String, E> {
            (self.0)(value).map_err(E::custom)?;
            Ok(value.to_owned())
        }
    }
    d.deserialize_str(Visitor(validate))
}

fn deserialize_source_key<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<String, D::Error> {
    deserialize_string(d, validate_source_key)
}
fn deserialize_application_id<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<String, D::Error> {
    deserialize_string(d, validate_application_id)
}
fn deserialize_executable_path<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<String, D::Error> {
    deserialize_string(d, validate_executable_path)
}

/// Snapshot of an already trusted open image; retain that file alongside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFingerprint {
    pub revision: ImageRevision,
    pub device: u64,
    pub inode: u64,
}

/// Hashes an already-admitted open file via positional reads (leaving the shared FD cursor
/// unchanged) without verifying path, owner, or directory authority; caller must protect bytes from
/// untrusted mutation for the binding's lifetime. ELF shape is checked, but ELF
/// loaders/interpreters must be excluded by recipe policy.
pub fn fingerprint_trusted_file(file: &File) -> Result<ImageFingerprint> {
    fingerprint_with(file, MAX_IMAGE_BYTES, |buffer, offset| {
        file.read_at(buffer, offset)
    })
}

/// Cheap worker-only eligibility check, reading just the native ELF header.
/// This verifies no path authority and computes no revision. A later use must
/// independently resolve/pin the trusted file and fingerprint its full bytes.
fn validate_trusted_native_file(file: &File) -> Result<()> {
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_IMAGE_BYTES,
        "native image is not a bounded regular file"
    );
    let before = MetadataStamp::of(&metadata);
    let mut header = [0; 64];
    file.read_exact_at(&mut header, 0)?;
    validate_native_elf(&header, metadata.len())?;
    ensure!(
        before == MetadataStamp::of(&file.metadata()?),
        "native image changed during eligibility check"
    );
    Ok(())
}

#[derive(Debug)]
pub struct PinnedSystemImage {
    consistency: MetadataStamp,
    file: File,
    fingerprint: ImageFingerprint,
}

impl PinnedSystemImage {
    /// Resolve protected system aliases using the existing verifier, open the
    /// resolved leaf read-only/no-follow/close-on-exec, and pin its exact image.
    /// An expected revision mismatch refuses admission. Run this off dispatch.
    pub fn open(executable: &str, expected_revision: Option<&ImageRevision>) -> Result<Self> {
        validate_executable_path(executable)?;
        let resolved = system_executables::resolved_system_executable(executable, "launch image")?;
        let before = MetadataStamp::of(&fs::symlink_metadata(&resolved)?);
        let file = open_image(&resolved)?;
        // Re-verify path and inode stability across open and hashing.
        system_executables::verify_stable_system_executable(&resolved, "launch image")?;
        let pinned = Self::from_trusted_file(file, expected_revision)?;
        system_executables::verify_stable_system_executable(&resolved, "launch image")?;
        ensure!(
            before == MetadataStamp::of(&pinned.file.metadata()?)
                && before == MetadataStamp::of(&fs::symlink_metadata(&resolved)?),
            "system image changed during admission"
        );
        Ok(pinned)
    }

    // Private trusted-file boundary also lets fixtures exercise pin ownership
    // without a production switch that relaxes immutable-root verification.
    fn from_trusted_file(file: File, expected_revision: Option<&ImageRevision>) -> Result<Self> {
        let consistency = MetadataStamp::of(&file.metadata()?);
        validate_trusted_native_file(&file)?;
        let fingerprint = fingerprint_trusted_file(&file)?;
        ensure!(
            consistency == MetadataStamp::of(&file.metadata()?),
            "system image changed while pinning"
        );
        ensure!(
            expected_revision.is_none_or(|expected| expected == &fingerprint.revision),
            "executable image revision differs from the expected revision"
        );
        Ok(Self {
            file,
            fingerprint,
            consistency,
        })
    }

    /// Cheap hash-time metadata evidence, not proof of byte immutability.
    /// A retained descriptor prevents inode reuse but cannot freeze writes.
    pub fn ensure_consistent(&self) -> Result<()> {
        ensure!(
            self.consistency == MetadataStamp::of(&self.file.metadata()?),
            "retained system image changed"
        );
        Ok(())
    }

    pub fn revision(&self) -> &ImageRevision {
        &self.fingerprint.revision
    }
    pub fn device(&self) -> u64 {
        self.fingerprint.device
    }
    pub fn inode(&self) -> u64 {
        self.fingerprint.inode
    }
    pub fn file(&self) -> &File {
        &self.file
    }
}

fn open_image(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        // O_NONBLOCK prevents blocking on a raced special file before checking it is a regular
        // file.
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

#[derive(Debug, PartialEq, Eq)]
struct MetadataStamp {
    device: u64,
    inode: u64,
    length: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    links: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl MetadataStamp {
    fn of(m: &Metadata) -> Self {
        Self {
            device: m.dev(),
            inode: m.ino(),
            length: m.len(),
            mode: m.mode(),
            uid: m.uid(),
            gid: m.gid(),
            links: m.nlink(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}

fn fingerprint_with(
    file: &File,
    limit: u64,
    mut read_at: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
) -> Result<ImageFingerprint> {
    let metadata = file.metadata().context("inspect executable image")?;
    ensure!(metadata.is_file(), "executable image is not a regular file");
    ensure!(
        metadata.len() != 0 && metadata.len() <= limit,
        "executable image is empty or exceeds its byte limit"
    );
    let before = MetadataStamp::of(&metadata);
    let mut hash = Sha256::new();
    hash.update(REVISION_DOMAIN);
    let mut buffer = [0; HASH_BUFFER_BYTES];
    let mut header = [0; 64];
    let mut offset = 0;
    while offset < before.length {
        let length = (before.length - offset).min(buffer.len() as u64) as usize;
        let count = match read_at(&mut buffer[..length], offset) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result.context("read executable image")?,
        };
        ensure!(
            count != 0 && count <= length,
            "executable image changed while reading"
        );
        if offset < header.len() as u64 {
            let start = offset as usize;
            let copied = count.min(header.len() - start);
            header[start..start + copied].copy_from_slice(&buffer[..copied]);
        }
        hash.update(&buffer[..count]);
        offset += count as u64;
    }
    // At most one byte beyond the inclusive bound is ever read.
    let mut extra = [0];
    let extra_count = loop {
        match read_at(&mut extra, offset) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => break result.context("check executable image end")?,
        }
    };
    ensure!(
        extra_count == 0 && before == MetadataStamp::of(&file.metadata()?),
        "executable image changed while fingerprinting"
    );
    validate_native_elf(&header, before.length)?;
    Ok(ImageFingerprint {
        revision: ImageRevision(crate::digest::hex(hash.finalize())),
        device: before.device,
        inode: before.inode,
    })
}

fn validate_native_elf(header: &[u8; 64], length: u64) -> Result<()> {
    let class = if cfg!(target_pointer_width = "64") {
        2
    } else {
        1
    };
    let endian = if cfg!(target_endian = "little") { 1 } else { 2 };
    let word = |start| u16::from_ne_bytes([header[start], header[start + 1]]);
    let machine = match std::env::consts::ARCH {
        "x86_64" => 62,
        "aarch64" => 183,
        "x86" => 3,
        "arm" => 40,
        "riscv64" => 243,
        _ => bail!("native ELF image validation is unavailable for this architecture"),
    };
    ensure!(
        length >= header.len() as u64
            && &header[..4] == b"\x7fELF"
            && header[4] == class
            && header[5] == endian
            && header[6] == 1
            && matches!(word(16), 2 | 3)
            && word(18) == machine
            && u32::from_ne_bytes(header[20..24].try_into().expect("ELF version word")) == 1,
        "executable image must be a native ELF executable, not a script or foreign image"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::{
        ApplicationDisplayServer, ApplicationLauncher, ApplicationSource, ApplicationValue,
        ApplicationWorkingDirectory,
    };
    use serde_json::{json, Value};
    use std::{
        io::{Seek, SeekFrom, Write},
        os::{fd::AsRawFd, unix::fs::PermissionsExt},
    };

    fn elf() -> [u8; 64] {
        let mut bytes = [0; 64];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = if cfg!(target_pointer_width = "64") {
            2
        } else {
            1
        };
        bytes[5] = if cfg!(target_endian = "little") { 1 } else { 2 };
        bytes[6] = 1;
        bytes[16..18].copy_from_slice(&2u16.to_ne_bytes());
        let machine: u16 = match std::env::consts::ARCH {
            "x86_64" => 62,
            "aarch64" => 183,
            "x86" => 3,
            "arm" => 40,
            "riscv64" => 243,
            _ => panic!("fixture needs a native ELF machine"),
        };
        bytes[18..20].copy_from_slice(&machine.to_ne_bytes());
        bytes[20..24].copy_from_slice(&1u32.to_ne_bytes());
        bytes
    }

    fn image(bytes: &[u8]) -> File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file
    }

    fn declaration(source: &str, expected: Value) -> Value {
        json!({"source_key": source, "expected": expected})
    }

    fn recipe() -> ApplicationSpec {
        ApplicationSpec {
            id: "native-app".into(),
            source: ApplicationSource::Bundled {
                artifact: "native".into(),
            },
            launcher: None,
            arguments: Vec::new(),
            environment: Default::default(),
            working_directory: ApplicationWorkingDirectory::ProjectRoot,
            display_server: ApplicationDisplayServer::Wayland,
            background: None,
        }
    }

    fn literal(text: &str) -> ApplicationValue {
        ApplicationValue::Literal { text: text.into() }
    }

    fn launch_param(name: &str, prefix: &str, suffix: &str) -> ApplicationValue {
        ApplicationValue::LaunchParameter {
            name: name.into(),
            prefix: prefix.into(),
            suffix: suffix.into(),
        }
    }

    fn bundled_launcher(artifact: &str, args: &[&str]) -> Option<ApplicationLauncher> {
        Some(ApplicationLauncher {
            source: ApplicationSource::Bundled {
                artifact: artifact.into(),
            },
            arguments: args.iter().map(|arg| (*arg).into()).collect(),
        })
    }

    #[test]
    fn recipe_revisions_validate_canonical_serde_and_bind_complete_spec() {
        let spec = recipe();
        let original = application_recipe_revision(&spec).unwrap();
        assert_eq!(
            original,
            application_recipe_revision(&spec.clone()).unwrap()
        );
        assert_eq!(original.to_string(), original.as_str());
        assert_eq!(
            original
                .as_str()
                .parse::<ApplicationRecipeRevision>()
                .unwrap(),
            original
        );
        assert_eq!(
            serde_json::from_value::<ApplicationRecipeRevision>(
                serde_json::to_value(&original).unwrap()
            )
            .unwrap(),
            original
        );
        assert!("0".repeat(64).parse::<ApplicationRecipeRevision>().is_ok());
        for invalid in [
            "".into(),
            "a".repeat(63),
            "a".repeat(65),
            "A".repeat(64),
            "g".repeat(64),
        ] {
            assert!(invalid.parse::<ApplicationRecipeRevision>().is_err());
            assert!(serde_json::from_value::<ApplicationRecipeRevision>(json!(invalid)).is_err());
        }
        for invalid in [json!(null), json!(4), json!({"revision":original.as_str()})] {
            assert!(serde_json::from_value::<ApplicationRecipeRevision>(invalid).is_err());
        }
        // Freeze the v1 domain and compact full-spec encoding independently of
        // the production serializer invocation and the background portal hash.
        let canonical = br#"{"id":"native-app","source":{"source":"bundled","artifact":"native"},"arguments":[],"working_directory":"project_root","environment":{},"display_server":"wayland","background":null}"#;
        assert_eq!(serde_json::to_vec(&spec).unwrap(), canonical);
        let mut hash = Sha256::new();
        hash.update(b"SeedDesk application-recipe revision v1\0");
        hash.update(canonical);
        assert_eq!(original.as_str(), crate::digest::hex(hash.finalize()));
        assert_ne!(
            original.as_str(),
            crate::digest::hex(Sha256::digest(canonical))
        );
        assert_ne!(
            original.as_str(),
            crate::background_portal::registered_startup_recipe_digest(&spec).unwrap()
        );
        let edits: [fn(&mut ApplicationSpec); 12] = [
            |s| s.id = "other-app".into(),
            |s| {
                s.source = ApplicationSource::System {
                    executable: "/usr/bin/native".into(),
                };
            },
            |s| s.arguments = vec![literal("--mode"), literal("one")],
            |s| s.arguments = vec![literal("one"), literal("--mode")],
            |s| {
                s.environment.insert("MODE".into(), literal("one"));
            },
            |s| s.working_directory = ApplicationWorkingDirectory::SessionHome,
            |s| s.display_server = ApplicationDisplayServer::XWayland,
            |s| s.background = Some(Vec::new()),
            |s| s.background = Some(vec![literal("--background")]),
            |s| s.launcher = bundled_launcher("holder", &["--"]),
            |s| s.launcher = bundled_launcher("holder", &["--", "other"]),
            |s| s.launcher = bundled_launcher("other-holder", &["--", "other"]),
        ];
        let mut variants: Vec<ApplicationSpec> = edits
            .into_iter()
            .map(|edit| {
                let mut changed = spec.clone();
                edit(&mut changed);
                changed
            })
            .collect();
        // Dynamic values bind the declaration, including names and affixes,
        // without substituting any runtime environment or launch parameter.
        for value in [
            ApplicationValue::SessionHome {
                prefix: "--home=".into(),
                suffix: "/data".into(),
            },
            ApplicationValue::ProjectRoot {
                prefix: "--home=".into(),
                suffix: "/data".into(),
            },
            launch_param("file", "--file=", ".txt"),
            ApplicationValue::OptionalLaunchParameter {
                name: "file".into(),
                prefix: "--file=".into(),
                suffix: ".txt".into(),
            },
            launch_param("other", "--file=", ".txt"),
            launch_param("file", "--other=", ".txt"),
            launch_param("file", "--file=", ".md"),
        ] {
            let mut changed = spec.clone();
            changed.arguments.push(value);
            variants.push(changed);
        }
        let mut distinct = std::collections::BTreeSet::from([original]);
        for changed in variants {
            assert!(
                distinct.insert(application_recipe_revision(&changed).unwrap()),
                "{changed:?}"
            );
        }
    }

    #[test]
    fn recipe_environment_order_is_canonical_and_shared_validation_stays_strict() {
        let mut first = recipe();
        first.environment.insert("Z_LAST".into(), literal("last"));
        first.environment.insert("A_FIRST".into(), literal("first"));
        let mut second = recipe();
        second
            .environment
            .insert("A_FIRST".into(), literal("first"));
        second.environment.insert("Z_LAST".into(), literal("last"));
        assert_eq!(
            application_recipe_revision(&first).unwrap(),
            application_recipe_revision(&second).unwrap()
        );
        second
            .environment
            .insert("Z_LAST".into(), literal("changed"));
        assert_ne!(
            application_recipe_revision(&first).unwrap(),
            application_recipe_revision(&second).unwrap()
        );
        for invalid in [
            ApplicationSpec {
                id: "BAD".into(),
                ..recipe()
            },
            ApplicationSpec {
                arguments: vec![literal("bad\nargument")],
                ..recipe()
            },
            ApplicationSpec {
                environment: std::collections::BTreeMap::from([("HOME".into(), literal("/tmp"))]),
                ..recipe()
            },
            ApplicationSpec {
                source: ApplicationSource::System {
                    executable: "relative".into(),
                },
                ..recipe()
            },
        ] {
            assert!(application_recipe_revision(&invalid).is_err());
        }
    }

    #[test]
    fn recipe_serialization_limit_is_inclusive_and_precedes_validation_errors() {
        let mut spec = recipe();
        spec.arguments = vec![literal(&"x".repeat(4096)); 64];
        let total = serde_json::to_vec(&spec).unwrap().len();
        assert!(
            total > MAX_APPLICATION_RECIPE_BYTES && total <= MAX_APPLICATION_RECIPE_BYTES + 4096
        );
        let ApplicationValue::Literal { text } = spec.arguments.last_mut().unwrap() else {
            unreachable!()
        };
        text.truncate(4096 - (total - MAX_APPLICATION_RECIPE_BYTES));
        assert_eq!(
            serde_json::to_vec(&spec).unwrap().len(),
            MAX_APPLICATION_RECIPE_BYTES
        );
        application_recipe_revision(&spec).unwrap();
        let ApplicationValue::Literal { text } = spec.arguments.last_mut().unwrap() else {
            unreachable!()
        };
        text.push('x');
        assert_eq!(
            serde_json::to_vec(&spec).unwrap().len(),
            MAX_APPLICATION_RECIPE_BYTES + 1
        );
        let error = application_recipe_revision(&spec).unwrap_err();
        assert!(format!("{error:#}").contains("exceeds 256 KiB"));
        // Invalid identifiers and environment names would be copied into
        // validator error text. Oversized inputs stop before that path.
        for invalid in [
            ApplicationSpec {
                id: "!".repeat(MAX_APPLICATION_RECIPE_BYTES + 1),
                ..recipe()
            },
            ApplicationSpec {
                environment: std::collections::BTreeMap::from([(
                    "!".repeat(MAX_APPLICATION_RECIPE_BYTES + 1),
                    literal("value"),
                )]),
                ..recipe()
            },
            ApplicationSpec {
                arguments: vec![literal(&"\t".repeat(MAX_APPLICATION_RECIPE_BYTES / 2))],
                ..recipe()
            },
        ] {
            let error = application_recipe_revision(&invalid).unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("exceeds 256 KiB"));
            assert!(message.len() < 128);
        }
    }

    #[test]
    fn declarations_enforce_canonical_bounds_and_deny_unknown_fields() {
        let registered = |id: &str| json!({"kind":"registered", "application_id":id});
        let system =
            |path: &str| json!({"kind":"system", "executable":path, "revision":"a1".repeat(32)});
        let decode = |value| serde_json::from_value::<LaunchImageDeclaration>(value);
        let key = "a".repeat(MAX_SOURCE_KEY_BYTES);
        let path = format!("/{}", "a".repeat(MAX_EXECUTABLE_PATH_BYTES - 1));
        for expected in [
            registered(&"a".repeat(64)),
            registered("app-1_2.name"),
            system(&path),
        ] {
            let value = decode(declaration(&key, expected)).unwrap();
            value.validate().unwrap();
            assert_eq!(
                decode(serde_json::to_value(&value).unwrap()).unwrap(),
                value
            );
        }
        // Source separators are opaque: no namespace or filesystem semantics.
        decode(declaration("UPPER:../_a-1", registered("a"))).unwrap();
        for key in ["", "a b", "a\n", "é", "a@b", &"a".repeat(257)] {
            assert!(
                decode(declaration(key, registered("a"))).is_err(),
                "key {key:?}"
            );
        }
        for id in ["", ".", "..", "...", "A", "a/b", &"a".repeat(65)] {
            assert!(
                decode(declaration("key", registered(id))).is_err(),
                "ID {id:?}"
            );
        }
        for path in [
            "",
            "/",
            "relative",
            "/a/./b",
            "/a/../b",
            "/a//b",
            "/a/",
            "/a\0b",
            "/a\n",
            "/a\u{85}",
            &format!("/{path}"),
        ] {
            assert!(
                decode(declaration("key", system(path))).is_err(),
                "path {path:?}"
            );
        }
        let mut value = declaration("key", registered("a"));
        value["unknown"] = json!(true);
        assert!(decode(value).is_err());
        let mut value = declaration("key", registered("a"));
        value["expected"]["revision"] = json!("00".repeat(32));
        let pinned = decode(value.clone()).unwrap();
        assert!(matches!(
            pinned.expected,
            ExpectedImage::Registered {
                revision: Some(_),
                ..
            }
        ));
        assert_eq!(serde_json::to_value(&pinned).unwrap(), value);
        value["expected"]["revision"] = json!("invalid");
        assert!(decode(value).is_err());
        let mut value = declaration("key", registered("a"));
        value["expected"]["unknown"] = json!(true);
        assert!(decode(value).is_err());
        let mut value = declaration("key", system("/usr/bin/tool"));
        value["expected"]["application_id"] = json!("a");
        assert!(decode(value).is_err());
        let invalid = LaunchImageDeclaration {
            source_key: " ".into(),
            expected: ExpectedImage::Registered {
                application_id: "a".into(),
                revision: None,
            },
        };
        assert!(
            invalid.validate().is_err(),
            "direct construction also needs validation"
        );
    }

    #[test]
    fn revisions_and_authenticated_facts_are_validated_descriptions() {
        let unprepared = ExpectedImage::System {
            executable: "/usr/bin/true".into(),
            revision: None,
        };
        unprepared.validate().unwrap();
        let encoded = serde_json::to_value(&unprepared).unwrap();
        assert!(encoded.get("revision").is_none());
        assert_eq!(
            serde_json::from_value::<ExpectedImage>(encoded).unwrap(),
            unprepared
        );
        for revision in [
            "",
            &"0".repeat(63),
            &"0".repeat(65),
            &"A".repeat(64),
            &"g".repeat(64),
        ] {
            assert!(revision.parse::<ImageRevision>().is_err());
            assert!(serde_json::from_value::<ImageRevision>(json!(revision)).is_err());
        }
        let revision: ImageRevision = "01".repeat(32).parse().unwrap();
        assert_eq!(
            serde_json::to_value(&revision).unwrap(),
            json!(revision.as_str())
        );
        assert!("0".repeat(64).parse::<ImageRevision>().is_ok());
        let fact = AuthenticatedImage {
            source_key: "source".into(),
            revision,
            launch_recipe: Some(application_recipe_revision(&recipe()).unwrap()),
            device: 7,
            inode: 9,
            subject: ProcessReference {
                pid: 12,
                start_ticks: 3,
            },
        };
        fact.validate().unwrap();
        let value = serde_json::to_value(&fact).unwrap();
        assert_eq!(
            serde_json::from_value::<AuthenticatedImage>(value.clone()).unwrap(),
            fact
        );
        for (field, replacement) in [
            ("source_key", json!("bad key")),
            ("device", json!(0)),
            ("inode", json!(0)),
            ("launch_recipe", json!("A".repeat(64))),
            ("unknown", json!(true)),
            ("subject", json!({"pid":0,"start_ticks":3})),
            ("subject", json!({"pid":12,"start_ticks":0})),
            ("subject", json!({"pid":12,"start_ticks":3,"unknown":true})),
        ] {
            let mut changed = value.clone();
            changed[field] = replacement;
            assert!(serde_json::from_value::<AuthenticatedImage>(changed).is_err());
        }
        let mut legacy = value.clone();
        legacy.as_object_mut().unwrap().remove("launch_recipe");
        let decoded = serde_json::from_value::<AuthenticatedImage>(legacy.clone()).unwrap();
        assert!(decoded.launch_recipe.is_none());
        assert_eq!(serde_json::to_value(&decoded).unwrap(), legacy);
        assert_ne!(decoded, fact);
        for bad in [
            AuthenticatedImage {
                device: 0,
                ..fact.clone()
            },
            AuthenticatedImage {
                inode: 0,
                ..fact.clone()
            },
            AuthenticatedImage {
                subject: ProcessReference {
                    pid: 0,
                    start_ticks: 3,
                },
                ..fact
            },
        ] {
            assert!(bad.validate().is_err());
        }
    }

    #[test]
    fn fingerprints_cover_exact_bytes_and_preserve_the_shared_cursor() {
        let mut bytes = elf().to_vec();
        bytes.resize(HASH_BUFFER_BYTES + 19, 0xa5);
        let mut first = image(&bytes);
        first.seek(SeekFrom::Start(17)).unwrap();
        let copy = image(&bytes);
        validate_trusted_native_file(&first).unwrap();
        let a = fingerprint_trusted_file(&first).unwrap();
        let b = fingerprint_trusted_file(&copy).unwrap();
        assert_eq!(first.stream_position().unwrap(), 17);
        assert_eq!(a.revision, b.revision);
        assert_ne!((a.device, a.inode), (b.device, b.inode));
        let mut hash = Sha256::new();
        hash.update(b"SeedDesk executable-image revision v1\0");
        hash.update(&bytes);
        assert_eq!(a.revision.as_str(), crate::digest::hex(hash.finalize()));
        assert_ne!(
            a.revision.as_str(),
            crate::digest::hex(Sha256::digest(&bytes))
        );
        let mut changed = bytes.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert_ne!(
            a.revision,
            fingerprint_trusted_file(&image(&changed)).unwrap().revision
        );
        for bytes in [&b"#!/bin/sh\nexit 0\n"[..], &b""[..], &bytes[..4]] {
            assert!(validate_trusted_native_file(&image(bytes)).is_err());
            assert!(fingerprint_trusted_file(&image(bytes)).is_err());
        }
        for offset in [0, 4, 5, 6, 16, 18, 20] {
            let mut foreign = elf();
            foreign[offset] ^= 0xff;
            assert!(
                fingerprint_trusted_file(&image(&foreign)).is_err(),
                "ELF field {offset}"
            );
        }
    }

    #[test]
    fn the_image_size_limit_is_inclusive_and_special_files_are_refused() {
        let file = image(&elf());
        // Hashing reads every byte, so inclusiveness is proven against a small
        // limit through the same hashing path; the production bound is then
        // exercised by sparse extension, which is refused before any read.
        let small = 1024 * 1024;
        file.set_len(small).unwrap();
        fingerprint_with(&file, small, |buffer, offset| file.read_at(buffer, offset)).unwrap();
        file.set_len(small + 1).unwrap();
        assert!(
            fingerprint_with(&file, small, |buffer, offset| file.read_at(buffer, offset)).is_err()
        );
        file.set_len(MAX_IMAGE_BYTES).unwrap();
        validate_trusted_native_file(&file).unwrap();
        file.set_len(MAX_IMAGE_BYTES + 1).unwrap();
        assert!(validate_trusted_native_file(&file).is_err());
        assert!(fingerprint_trusted_file(&file).is_err());
        let directory = tempfile::tempdir().unwrap();
        assert!(fingerprint_trusted_file(&File::open(directory.path()).unwrap()).is_err());
    }

    #[test]
    fn metadata_changes_and_short_reads_refuse_admission_without_a_race() {
        let file = image(&elf());
        let mut changed = false;
        let result = fingerprint_with(&file, MAX_IMAGE_BYTES, |buffer, offset| {
            let count = file.read_at(buffer, offset)?;
            if !changed {
                // Deterministic same-length metadata change, independent of
                // timestamp resolution and scheduling.
                file.set_permissions(fs::Permissions::from_mode(0o700))?;
                changed = true;
            }
            Ok(count)
        });
        assert!(result.unwrap_err().to_string().contains("changed"));
        assert!(fingerprint_with(&file, MAX_IMAGE_BYTES, |_, _| Ok(0)).is_err());
        let result = fingerprint_with(&file, MAX_IMAGE_BYTES, |buffer, offset| {
            let count = file.read_at(buffer, offset)?;
            if offset == 0 {
                file.set_len(65)?;
            }
            Ok(count)
        });
        assert!(result.unwrap_err().to_string().contains("changed"));
    }

    #[test]
    fn pins_own_read_only_cloexec_files_and_refuse_changed_expected_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("image");
        seeddesk_atomic_file::write(&path, elf()).unwrap();
        let file = open_image(&path).unwrap();
        // fcntl only inspects the borrowed descriptor and never closes it.
        unsafe {
            assert_ne!(
                libc::fcntl(file.as_raw_fd(), libc::F_GETFD) & libc::FD_CLOEXEC,
                0
            );
            assert_eq!(
                libc::fcntl(file.as_raw_fd(), libc::F_GETFL) & libc::O_ACCMODE,
                libc::O_RDONLY
            );
        }
        let revision = fingerprint_trusted_file(&file).unwrap().revision;
        let pin = PinnedSystemImage::from_trusted_file(file, Some(&revision)).unwrap();
        fs::remove_file(&path).unwrap();
        let mut retained = [0; 64];
        pin.file().read_exact_at(&mut retained, 0).unwrap();
        assert_eq!(retained, elf());
        assert_eq!(
            (pin.device(), pin.inode()),
            (
                pin.file().metadata().unwrap().dev(),
                pin.file().metadata().unwrap().ino()
            )
        );
        assert_eq!(pin.revision(), &revision);
        assert!(
            pin.ensure_consistent().is_err(),
            "unlink changed hash-time metadata"
        );
        let mutable = image(&elf());
        let pin = PinnedSystemImage::from_trusted_file(mutable.try_clone().unwrap(), None).unwrap();
        pin.ensure_consistent().unwrap();
        mutable.set_len(65).unwrap();
        assert!(pin.ensure_consistent().is_err());
        let mut changed = elf();
        changed[63] = 1;
        assert!(PinnedSystemImage::from_trusted_file(image(&changed), Some(&revision)).is_err());
        seeddesk_atomic_file::write(&path, elf()).unwrap();
        let alias = directory.path().join("alias");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        assert!(open_image(&alias).is_err(), "final symlinks are refused");
        assert!(
            PinnedSystemImage::open(path.to_str().unwrap(), None).is_err(),
            "trusted-file fixtures do not relax production path protection"
        );
    }
}

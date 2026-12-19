//! Exact expected native images retained by one launch, independent of reload.
//!
//! This leaf supplies image descriptions, never caller authentication or launch
//! rights. Only the existing launch worker hashes bytes. A retained open file
//! prevents inode reuse; it does not make writable executable bytes immutable.

use super::{service_principals, ActiveApplication, ApplicationRegistry};
use anyhow::{anyhow, ensure, Context, Result};
use rustix::fs::{AtFlags, Mode, OFlags, Statx, StatxFlags};
use seeddesk_core::{
    desktop_protocol::ApplicationSpec,
    launch_image::{
        application_recipe_revision, fingerprint_trusted_file, ApplicationRecipeRevision,
        AuthenticatedImage, ExpectedImage, ImageFingerprint, LaunchImageDeclaration,
        PinnedSystemImage,
    },
    process_facts::ProcessReference,
};
use std::{
    fs::{File, Metadata, OpenOptions},
    io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Captured while the accepted registry is still the one making the choice.
/// The open file and directory custody survive a replacement before the worker
/// starts. No later lookup may reinterpret a registered reference.
pub(super) struct LaunchImagePreparation {
    declaration: LaunchImageDeclaration,
    registered: Option<RegisteredImage>,
    launch_spec: Option<ApplicationSpec>,
}

struct RegisteredImage {
    file: File,
    consistency: ImageMetadata,
    registry_directory: Option<PathBuf>,
}

impl LaunchImagePreparation {
    pub(super) fn snapshot(
        declaration: Option<LaunchImageDeclaration>,
        registry: &ApplicationRegistry,
    ) -> Result<Option<Self>> {
        Self::snapshot_from(declaration, |id| registry.applications.get(id))
    }

    fn snapshot_from<'a>(
        declaration: Option<LaunchImageDeclaration>,
        registered: impl FnOnce(&str) -> Option<&'a ActiveApplication>,
    ) -> Result<Option<Self>> {
        let Some(declaration) = declaration else {
            return Ok(None);
        };
        declaration.validate()?;
        let registered = match &declaration.expected {
            ExpectedImage::Registered {
                application_id,
                revision,
            } => {
                let application = registered(application_id)
                    .context("expected image references an undeclared application")?;
                // executable is the native application payload. The separate
                // launcher executable may be a holder and is never selected.
                let pinned = (|| -> Result<RegisteredImage> {
                    let file = OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                        .open(&application.executable)
                        .context("pin declared application image")?;
                    let consistency = ImageMetadata::of(&file.metadata()?);
                    Ok(RegisteredImage {
                        file,
                        consistency,
                        registry_directory: application.registry_directory.clone(),
                    })
                })();
                match pinned {
                    Ok(image) => Some(image),
                    // Validation and registry resolution above stay strict.
                    // Optional metadata cannot turn an otherwise supported
                    // ordinary launch into an image-inspection failure.
                    Err(_) if revision.is_none() => return Ok(None),
                    Err(error) => return Err(error),
                }
            }
            ExpectedImage::System { .. } => None,
        };
        Ok(Some(Self {
            declaration,
            registered,
            launch_spec: None,
        }))
    }

    /// Capture the already-selected ACTUAL target, which may differ from the
    /// application whose image the declaration selected. Clone only on dispatch;
    /// the launch worker validates and hashes this snapshot in prepare().
    pub(super) fn with_launch_spec(mut self, spec: ApplicationSpec) -> Self {
        self.launch_spec = Some(spec);
        self
    }

    pub(super) fn registry_directory(&self) -> Option<&PathBuf> {
        self.registered.as_ref()?.registry_directory.as_ref()
    }

    /// Optional initial image metadata cannot prevent an otherwise ordinary
    /// launch. A missing fact grants no identity. Explicit byte preconditions
    /// retain their strict failure semantics.
    pub(super) fn prepare_for_launch(self) -> Result<Option<Arc<RetainedLaunchImage>>> {
        let optional = matches!(
            self.declaration.expected,
            ExpectedImage::System { revision: None, .. }
                | ExpectedImage::Registered { revision: None, .. }
        );
        match self.prepare() {
            Ok(image) => Ok(Some(image)),
            Err(_) if optional => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Run on the existing launch worker before starting any application code.
    pub(super) fn prepare(self) -> Result<Arc<RetainedLaunchImage>> {
        let Self {
            declaration,
            registered,
            launch_spec,
        } = self;
        let launch_recipe = launch_spec
            .as_ref()
            .map(application_recipe_revision)
            .transpose()?;
        let (image, fingerprint, registry_directory) = match declaration.expected {
            ExpectedImage::Registered { revision, .. } => {
                let registered = registered.expect("registered image was snapshotted");
                let fingerprint = fingerprint_trusted_file(&registered.file)?;
                ensure!(
                    revision
                        .as_ref()
                        .is_none_or(|expected| expected == &fingerprint.revision),
                    "registered executable image revision differs from the expected revision"
                );
                ensure!(
                    registered.consistency == ImageMetadata::of(&registered.file.metadata()?),
                    "declared application image changed after dispatch"
                );
                (
                    RetainedFile::Registered(registered.file, Mutex::new(registered.consistency)),
                    fingerprint,
                    registered.registry_directory,
                )
            }
            ExpectedImage::System {
                executable,
                revision,
            } => {
                let pinned = PinnedSystemImage::open(&executable, revision.as_ref())?;
                let fingerprint = ImageFingerprint {
                    revision: pinned.revision().clone(),
                    device: pinned.device(),
                    inode: pinned.inode(),
                };
                // Reopen the already-hashed file as an O_PATH descriptor and
                // close the readable descriptor here on the worker, so dropping
                // the launch on the broker's loop never waits on a remote server.
                // descriptor-path: in-process reopens our own pinned image descriptor with O_PATH
                let descriptor_path = format!("/proc/self/fd/{}", pinned.file().as_raw_fd());
                let retained_fd = rustix::fs::open(
                    &descriptor_path,
                    OFlags::PATH | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .context("reopen the pinned system executable with O_PATH")?;
                let stamp = ImageMetadata::cached_of(&retained_fd)
                    .context("read the pinned system executable metadata")?;
                ensure!(
                    stamp.device == fingerprint.device && stamp.inode == fingerprint.inode,
                    "reopened system executable identity differs from the hashed file"
                );
                pinned.ensure_consistent()?;
                drop(pinned);
                (RetainedFile::System(retained_fd, stamp), fingerprint, None)
            }
        };
        let retained = Arc::new(RetainedLaunchImage {
            source_key: declaration.source_key,
            launch_recipe,
            fingerprint,
            image,
            registry_directory,
        });
        retained.ensure_consistent()?;
        Ok(retained)
    }
}

#[derive(Debug)]
enum RetainedFile {
    Registered(File, Mutex<ImageMetadata>),
    System(OwnedFd, ImageMetadata),
}

#[derive(Debug)]
pub(super) struct RetainedLaunchImage {
    source_key: String,
    launch_recipe: Option<ApplicationRecipeRevision>,
    fingerprint: ImageFingerprint,
    image: RetainedFile,
    registry_directory: Option<PathBuf>,
}

// Equality is only descriptive (for headless launch records), not authority.
impl PartialEq for RetainedLaunchImage {
    fn eq(&self, other: &Self) -> bool {
        self.source_key == other.source_key
            && self.launch_recipe == other.launch_recipe
            && self.fingerprint == other.fingerprint
            && self.registry_directory == other.registry_directory
    }
}

impl RetainedLaunchImage {
    pub(super) fn registry_directory(&self) -> Option<&PathBuf> {
        self.registry_directory.as_ref()
    }

    /// Kernel-cached `statx` (`AT_STATX_DONT_SYNC`) evidence only: never hash
    /// executable bytes or wait on a network or FUSE server on dispatch.
    pub(super) fn ensure_consistent(&self) -> Result<()> {
        self.ensure_consistent_with(&service_principals::kernel_statx)
    }

    fn ensure_consistent_with(
        &self,
        ask: &impl Fn(BorrowedFd<'_>, &Path, AtFlags, StatxFlags) -> io::Result<Statx>,
    ) -> Result<()> {
        match &self.image {
            RetainedFile::Registered(file, stamp) => {
                // Never hold the short stamp lock across an I/O operation.
                let expected = *stamp
                    .lock()
                    .map_err(|_| anyhow!("image stamp lock poisoned"))?;
                ensure!(
                    expected == ImageMetadata::cached_of_with(file, ask)?,
                    "retained application image changed"
                );
            }
            RetainedFile::System(descriptor, expected) => {
                ensure!(
                    *expected == ImageMetadata::cached_of_with(descriptor, ask)?,
                    "retained system application image changed"
                );
            }
        }
        Ok(())
    }

    /// Run ONLY ON A WORKER after trusted registry hardlink/chmod/unlink: rehash the retained file
    /// (never a replacement path) and publish a stamp only for the original revision, dev/ino, and
    /// unchanged content/security metadata.
    /// Dispatch refuses facts until this succeeds; reconciliation starts no process and preserves
    /// launch, recipe, and source key.
    pub(super) fn reconcile_registered_metadata_on_worker(&self) -> Result<()> {
        let RetainedFile::Registered(file, stamp) = &self.image else {
            return self.ensure_consistent();
        };
        let original = *stamp
            .lock()
            .map_err(|_| anyhow!("image stamp lock poisoned"))?;
        let before = ImageMetadata::of(&file.metadata()?);
        if original == before {
            return Ok(());
        }
        ensure!(
            original.same_content_and_security(&before),
            "retained application content or security metadata changed"
        );
        let fingerprint = fingerprint_trusted_file(file)?;
        let after = ImageMetadata::of(&file.metadata()?);
        ensure!(
            before == after && fingerprint == self.fingerprint,
            "retained application image changed during reconciliation"
        );
        let mut current = stamp
            .lock()
            .map_err(|_| anyhow!("image stamp lock poisoned"))?;
        ensure!(
            *current == original,
            "another worker reconciled the image stamp"
        );
        *current = after;
        Ok(())
    }

    /// Call ONLY AFTER independently authenticating caller birth/pidfd, launch domain/ancestry, and
    /// any relay proof; raw dev/ino arguments and this function authenticate nobody.
    /// Inspects no process paths and infers no policy from the opaque source key.
    pub(super) fn authenticated(
        &self,
        subject: ProcessReference,
        actual_device: u64,
        actual_inode: u64,
    ) -> Option<AuthenticatedImage> {
        if (actual_device, actual_inode) != (self.fingerprint.device, self.fingerprint.inode) {
            return None;
        }
        self.ensure_consistent().ok()?;
        let fact = AuthenticatedImage {
            source_key: self.source_key.clone(),
            revision: self.fingerprint.revision.clone(),
            launch_recipe: self.launch_recipe.clone(),
            device: actual_device,
            inode: actual_inode,
            subject,
        };
        fact.validate().ok()?;
        Some(fact)
    }
}

/// The exact nine metadata fields checked for a launch's declared image.
/// Access time (`STATX_ATIME`) is deliberately omitted: `STATX_BASIC_STATS`
/// includes it, and some filesystems leave it unset.
const IMAGE_STATX_MASK: StatxFlags = StatxFlags::TYPE
    .union(StatxFlags::MODE)
    .union(StatxFlags::NLINK)
    .union(StatxFlags::UID)
    .union(StatxFlags::GID)
    .union(StatxFlags::MTIME)
    .union(StatxFlags::CTIME)
    .union(StatxFlags::INO)
    .union(StatxFlags::SIZE);

/// Includes change time as well as modification time: an open file pins an
/// inode, not its contents. Access time is deliberately irrelevant to reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImageMetadata {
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

impl ImageMetadata {
    fn same_content_and_security(&self, other: &Self) -> bool {
        let mut compared = *other;
        // Link bookkeeping alone may differ, including the ctime changed by a
        // no-op chmod. A worker must still prove the exact original bytes.
        compared.links = self.links;
        compared.changed = self.changed;
        self == &compared
    }

    fn of(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            length: metadata.len(),
            mode: metadata.mode(),
            uid: metadata.uid(),
            gid: metadata.gid(),
            links: metadata.nlink(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    fn from_statx(stat: &Statx) -> Self {
        Self {
            device: rustix::fs::makedev(stat.stx_dev_major, stat.stx_dev_minor),
            inode: stat.stx_ino,
            length: stat.stx_size,
            mode: u32::from(stat.stx_mode),
            uid: stat.stx_uid,
            gid: stat.stx_gid,
            links: u64::from(stat.stx_nlink),
            modified: (stat.stx_mtime.tv_sec, i64::from(stat.stx_mtime.tv_nsec)),
            changed: (stat.stx_ctime.tv_sec, i64::from(stat.stx_ctime.tv_nsec)),
        }
    }

    fn cached_of_with(
        fd: &impl AsFd,
        ask: &impl Fn(BorrowedFd<'_>, &Path, AtFlags, StatxFlags) -> io::Result<Statx>,
    ) -> Result<Self> {
        let stat = service_principals::cached_statx_fd_with(fd, IMAGE_STATX_MASK, ask)?;
        Ok(Self::from_statx(&stat))
    }

    fn cached_of(fd: &impl AsFd) -> Result<Self> {
        let stat = service_principals::cached_statx_fd(fd, IMAGE_STATX_MASK)?;
        Ok(Self::from_statx(&stat))
    }
}

#[cfg(test)]
pub(in crate::compositor) mod tests {
    use super::*;
    use crate::desktop_protocol::{
        ApplicationDisplayServer, ApplicationLauncher, ApplicationSource, ApplicationSpec,
        ApplicationValue, ApplicationWorkingDirectory,
    };
    use std::{
        collections::{BTreeMap, BTreeSet},
        fs,
        io::Write,
        os::unix::fs::PermissionsExt,
    };

    fn native_image(tag: u8) -> [u8; 64] {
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
        bytes[63] = tag;
        bytes
    }

    fn application(directory: &std::path::Path, tag: u8) -> ActiveApplication {
        fs::create_dir_all(directory).unwrap();
        let executable = directory.join("native");
        seeddesk_atomic_file::write(&executable, native_image(tag)).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let holder = directory.join("holder");
        seeddesk_atomic_file::write(&holder, b"#!/bin/sh\nexit 0\n").unwrap();
        ActiveApplication {
            executable,
            launcher_executable: Some(holder),
            launcher_registry_directory: Some(directory.to_owned()),
            cooperation_host_launcher: None,
            registry_directory: Some(directory.to_owned()),
            build_id: None,
            app_sandbox: None,
            spec: ApplicationSpec {
                id: "native-app".into(),
                source: ApplicationSource::Bundled {
                    artifact: "native".into(),
                },
                launcher: Some(ApplicationLauncher {
                    source: ApplicationSource::Bundled {
                        artifact: "holder".into(),
                    },
                    arguments: Vec::new(),
                }),
                arguments: Vec::new(),
                environment: BTreeMap::new(),
                working_directory: ApplicationWorkingDirectory::ProjectRoot,
                display_server: ApplicationDisplayServer::Wayland,
                background: None,
            },
        }
    }

    fn declaration() -> LaunchImageDeclaration {
        LaunchImageDeclaration {
            source_key: "OPAQUE:../source_key".into(),
            expected: ExpectedImage::Registered {
                application_id: "native-app".into(),
                revision: None,
            },
        }
    }

    fn snapshot(application: &ActiveApplication) -> LaunchImagePreparation {
        LaunchImagePreparation::snapshot_from(Some(declaration()), |id| {
            assert_eq!(id, "native-app");
            Some(application)
        })
        .unwrap()
        .unwrap()
        .with_launch_spec(application.spec.clone())
    }

    pub(in crate::compositor) fn prepared_image_fixture(
        directory: &std::path::Path,
    ) -> Arc<RetainedLaunchImage> {
        let selected = application(directory, 1);
        // Descriptor-only fixtures declare no actual target spec. Keep their
        // recipe absent rather than inferring it from the selected image.
        LaunchImagePreparation::snapshot_from(Some(declaration()), |_| Some(&selected))
            .unwrap()
            .unwrap()
            .prepare()
            .unwrap()
    }

    fn subject() -> ProcessReference {
        // Synthetic shape only: no test claims to authenticate a real caller.
        ProcessReference {
            pid: 17,
            start_ticks: 23,
        }
    }

    #[test]
    fn absent_declaration_preserves_legacy_without_resolving_an_image() {
        assert!(LaunchImagePreparation::snapshot_from(None, |_| {
            panic!("legacy launch must not acquire an image fact")
        })
        .unwrap()
        .is_none());
    }

    #[test]
    fn missing_actual_spec_never_infers_a_recipe_from_the_selected_image() {
        let root = tempfile::tempdir().unwrap();
        let selected = application(root.path(), 1);
        let retained =
            LaunchImagePreparation::snapshot_from(Some(declaration()), |_| Some(&selected))
                .unwrap()
                .unwrap()
                .prepare()
                .unwrap();
        assert!(retained.launch_recipe.is_none());
        let image = &retained.fingerprint;
        assert!(retained
            .authenticated(subject(), image.device, image.inode)
            .unwrap()
            .launch_recipe
            .is_none());
    }

    #[test]
    fn actual_target_recipe_is_distinct_from_selected_image_and_same_byte_recipes() {
        let root = tempfile::tempdir().unwrap();
        let selected = application(&root.path().join("selected"), 1);
        let mut target = application(&root.path().join("target"), 2);
        target.spec.id = "actual-target".into();
        target.spec.arguments.push(ApplicationValue::Literal {
            text: "--actual".into(),
        });
        let original = application_recipe_revision(&target.spec).unwrap();
        assert_ne!(
            original,
            application_recipe_revision(&selected.spec).unwrap()
        );
        let preparing =
            LaunchImagePreparation::snapshot_from(Some(declaration()), |_| Some(&selected))
                .unwrap()
                .unwrap()
                .with_launch_spec(target.spec.clone());
        // Replacement after dispatch cannot change the captured target spec.
        target.spec.environment.insert(
            "MODE".into(),
            ApplicationValue::Literal { text: "new".into() },
        );
        let retained = preparing.prepare().unwrap();
        let newer = LaunchImagePreparation::snapshot_from(Some(declaration()), |_| Some(&selected))
            .unwrap()
            .unwrap()
            .with_launch_spec(target.spec.clone())
            .prepare()
            .unwrap();
        // Exactly the same selected file and bytes; only the actual launch
        // recipe changed. Equality and wire facts must retain that distinction.
        assert_eq!(retained.fingerprint, newer.fingerprint);
        assert_ne!(retained, newer);
        let identity = &retained.fingerprint;
        let fact = retained
            .authenticated(subject(), identity.device, identity.inode)
            .unwrap();
        let newer_fact = newer
            .authenticated(subject(), identity.device, identity.inode)
            .unwrap();
        assert_eq!(fact.launch_recipe, Some(original));
        assert_eq!(
            newer_fact.launch_recipe,
            Some(application_recipe_revision(&target.spec).unwrap())
        );
        assert_ne!(fact.launch_recipe, newer_fact.launch_recipe);
        assert_eq!(fact.revision, newer_fact.revision);
        assert_eq!(fact.source_key, newer_fact.source_key);
        assert_eq!(
            retained.authenticated(subject(), identity.device, identity.inode),
            Some(fact)
        );
    }

    #[test]
    fn explicit_invalid_and_unknown_registered_declarations_are_refused() {
        let mut invalid = declaration();
        invalid.source_key = "invalid key".into();
        assert!(LaunchImagePreparation::snapshot_from(Some(invalid), |_| {
            panic!("validate before registry resolution")
        })
        .is_err());
        let mut invalid = declaration();
        invalid.expected = ExpectedImage::Registered {
            application_id: "../invalid".into(),
            revision: None,
        };
        assert!(LaunchImagePreparation::snapshot_from(Some(invalid), |_| None).is_err());
        assert!(LaunchImagePreparation::snapshot_from(Some(declaration()), |_| None).is_err());
    }

    #[test]
    fn registered_image_is_exact_native_payload_never_its_launcher() {
        let root = tempfile::tempdir().unwrap();
        let application = application(&root.path().join("registry"), 1);
        let expected =
            fingerprint_trusted_file(&File::open(&application.executable).unwrap()).unwrap();
        let retained = snapshot(&application)
            .prepare_for_launch()
            .unwrap()
            .unwrap();
        assert_eq!(retained.fingerprint, expected);
        assert_eq!(
            retained.registry_directory(),
            application.registry_directory.as_ref()
        );
        let fact = retained
            .authenticated(subject(), expected.device, expected.inode)
            .unwrap();
        assert_eq!(fact.source_key, declaration().source_key);
        assert_eq!(fact.revision, expected.revision);
        assert_eq!(
            fact.launch_recipe,
            Some(application_recipe_revision(&application.spec).unwrap())
        );
        assert_eq!((fact.device, fact.inode), (expected.device, expected.inode));
        assert_eq!(fact.subject, subject());
        let holder = fs::metadata(application.launcher_executable.as_ref().unwrap()).unwrap();
        assert!(retained
            .authenticated(subject(), holder.dev(), holder.ino())
            .is_none());
        assert!(retained
            .authenticated(
                ProcessReference {
                    pid: 0,
                    ..subject()
                },
                expected.device,
                expected.inode
            )
            .is_none());
        let RetainedFile::Registered(file, _) = &retained.image else {
            panic!("registered image")
        };
        use std::os::fd::AsRawFd;
        // fcntl inspects only this borrowed descriptor; it transfers no ownership.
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
    }

    #[test]
    fn explicit_scripts_and_symlink_replacements_are_not_native_images() {
        let root = tempfile::tempdir().unwrap();
        let mut application = application(root.path(), 1);
        application.executable = application.launcher_executable.clone().unwrap();
        assert!(snapshot(&application).prepare().is_err());
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&application.executable, &alias).unwrap();
        application.executable = alias;
        let mut exact = declaration();
        let ExpectedImage::Registered { revision, .. } = &mut exact.expected else {
            unreachable!();
        };
        *revision = Some("a".repeat(64).parse().unwrap());
        assert!(
            LaunchImagePreparation::snapshot_from(Some(exact), |_| Some(&application)).is_err()
        );
    }

    #[test]
    fn unsupported_registered_initial_metadata_grants_no_fact_but_exact_revisions_refuse() {
        let root = tempfile::tempdir().unwrap();
        for (index, bytes) in [
            b"#!/bin/sh\nexit 0\n".to_vec(),
            b"unsupported executable format".to_vec(),
        ]
        .into_iter()
        .enumerate()
        {
            let application = application(&root.path().join(index.to_string()), 1);
            let revision = fingerprint_trusted_file(&File::open(&application.executable).unwrap())
                .unwrap()
                .revision;
            seeddesk_atomic_file::write(&application.executable, bytes).unwrap();
            fs::set_permissions(&application.executable, fs::Permissions::from_mode(0o755))
                .unwrap();
            assert!(
                snapshot(&application)
                    .prepare_for_launch()
                    .unwrap()
                    .is_none(),
                "unsupported optional image contributes no fact"
            );
            let exact = LaunchImageDeclaration {
                expected: ExpectedImage::Registered {
                    application_id: "native-app".into(),
                    revision: Some(revision),
                },
                ..declaration()
            };
            assert!(
                LaunchImagePreparation::snapshot_from(Some(exact), |_| Some(&application))
                    .unwrap()
                    .unwrap()
                    .prepare_for_launch()
                    .is_err(),
                "unsupported historical image stays strict"
            );
        }
    }

    #[test]
    fn registered_initial_pin_failures_grant_no_fact_but_exact_revisions_refuse() {
        let root = tempfile::tempdir().unwrap();
        for case in ["missing", "symlink"] {
            let mut application = application(&root.path().join(case), 1);
            let revision = fingerprint_trusted_file(&File::open(&application.executable).unwrap())
                .unwrap()
                .revision;
            let unsupported = root.path().join(format!("{case}-image"));
            if case == "symlink" {
                std::os::unix::fs::symlink(&application.executable, &unsupported).unwrap();
            }
            application.executable = unsupported;
            assert!(
                LaunchImagePreparation::snapshot_from(Some(declaration()), |_| Some(&application))
                    .unwrap()
                    .is_none()
            );
            let exact = LaunchImageDeclaration {
                expected: ExpectedImage::Registered {
                    application_id: "native-app".into(),
                    revision: Some(revision),
                },
                ..declaration()
            };
            assert!(
                LaunchImagePreparation::snapshot_from(Some(exact), |_| Some(&application)).is_err()
            );
        }
        // Even optional metadata never masks malformed or unknown references.
        let mut malformed = declaration();
        malformed.source_key = "bad key".into();
        assert!(
            LaunchImagePreparation::snapshot_from(Some(malformed), |_| unreachable!()).is_err()
        );
        assert!(LaunchImagePreparation::snapshot_from(Some(declaration()), |_| None).is_err());
    }

    #[test]
    fn changes_between_dispatch_preparation_and_use_refuse_the_image() {
        let root = tempfile::tempdir().unwrap();
        let application = application(root.path(), 1);
        let preparing = snapshot(&application);
        let mut writer = OpenOptions::new()
            .write(true)
            .open(&application.executable)
            .unwrap();
        writer.write_all(&native_image(2)).unwrap();
        // A deliberate mode change makes refusal independent of clock resolution.
        writer
            .set_permissions(fs::Permissions::from_mode(0o700))
            .unwrap();
        assert!(preparing.prepare().is_err());
        let retained = snapshot(&application).prepare().unwrap();
        retained.ensure_consistent().unwrap();
        writer.set_len(65).unwrap();
        assert!(retained.ensure_consistent().is_err());
        assert!(retained
            .authenticated(
                subject(),
                retained.fingerprint.device,
                retained.fingerprint.inode
            )
            .is_none());
    }

    #[test]
    fn replacement_registry_cannot_refresh_a_snapshotted_or_live_image() {
        let root = tempfile::tempdir().unwrap();
        let old = application(&root.path().join("old"), 1);
        let preparing = snapshot(&old);
        let mut registry = BTreeMap::from([("native-app", old.clone())]);
        let mut replacement = application(&root.path().join("new"), 2);
        replacement.spec.arguments.push(ApplicationValue::Literal {
            text: "--new-recipe".into(),
        });
        registry.insert("native-app", replacement.clone());
        let retained = preparing.prepare().unwrap();
        let expected = fingerprint_trusted_file(&File::open(&old.executable).unwrap()).unwrap();
        let original_fact = retained
            .authenticated(subject(), expected.device, expected.inode)
            .unwrap();
        assert_eq!(
            original_fact.launch_recipe,
            Some(application_recipe_revision(&old.spec).unwrap())
        );
        let newer = snapshot(&registry["native-app"]).prepare().unwrap();
        assert_eq!(retained.fingerprint, expected);
        assert_ne!(retained.fingerprint.revision, newer.fingerprint.revision);
        assert_ne!(retained.launch_recipe, newer.launch_recipe);
        // Retirement/reload preserves the declaration's selected directory, even
        // when the target application came from a different registry directory.
        let mut retired = vec![old.registry_directory.clone().unwrap()];
        let custody = BTreeSet::from([retained.registry_directory().unwrap().clone()]);
        super::super::application_registry::cleanup_retired_application_directories(
            &mut retired,
            replacement.registry_directory.as_ref().unwrap(),
            &custody,
        );
        retained.ensure_consistent().unwrap();
        assert!(old.executable.exists());
        assert_eq!(
            retained
                .authenticated(subject(), expected.device, expected.inode)
                .unwrap()
                .source_key,
            declaration().source_key
        );
        // A rejected candidate has no operation that can alter the live record.
        let mut invalid = declaration();
        invalid.source_key.clear();
        assert!(
            LaunchImagePreparation::snapshot_from(Some(invalid), |_| Some(&replacement)).is_err()
        );
        assert_eq!(retained.fingerprint, expected);
        assert_eq!(
            retained.authenticated(subject(), expected.device, expected.inode),
            Some(original_fact)
        );
        drop(retained);
        super::super::application_registry::cleanup_retired_application_directories(
            &mut retired,
            replacement.registry_directory.as_ref().unwrap(),
            &BTreeSet::new(),
        );
        assert!(!old.executable.exists());
    }

    #[test]
    fn registered_revision_precondition_refuses_replacement_bytes_before_startup() {
        let root = tempfile::tempdir().unwrap();
        let first = application(&root.path().join("first"), 1);
        let second = application(&root.path().join("second"), 2);
        let expected = fingerprint_trusted_file(&File::open(&first.executable).unwrap())
            .unwrap()
            .revision;
        let declared = LaunchImageDeclaration {
            expected: ExpectedImage::Registered {
                application_id: "native-app".into(),
                revision: Some(expected.clone()),
            },
            ..declaration()
        };
        let accepted =
            LaunchImagePreparation::snapshot_from(Some(declared.clone()), |_| Some(&first))
                .unwrap()
                .unwrap()
                .prepare()
                .unwrap();
        assert_eq!(accepted.fingerprint.revision, expected);
        let refused = LaunchImagePreparation::snapshot_from(Some(declared), |_| Some(&second))
            .unwrap()
            .unwrap()
            .prepare_for_launch();
        assert!(
            refused.is_err(),
            "unchanged registry ID cannot substitute new bytes"
        );
        assert!(
            snapshot(&second).prepare().is_ok(),
            "omission explicitly chooses the current accepted bytes"
        );
    }

    #[test]
    fn worker_reconciles_link_creation_and_rejected_registry_unlink_on_same_image() {
        let root = tempfile::tempdir().unwrap();
        let application = application(root.path(), 1);
        let retained = snapshot(&application).prepare().unwrap();
        let identity = &retained.fingerprint;
        let original = retained
            .authenticated(subject(), identity.device, identity.inode)
            .unwrap();
        assert_eq!(
            original.launch_recipe,
            Some(application_recipe_revision(&application.spec).unwrap())
        );
        let linked = root.path().join("candidate-link");
        fs::hard_link(&application.executable, &linked).unwrap();
        fs::set_permissions(&linked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            retained
                .authenticated(subject(), identity.device, identity.inode)
                .is_none(),
            "facts are unavailable while reconciliation is pending"
        );
        retained.reconcile_registered_metadata_on_worker().unwrap();
        assert_eq!(
            retained.authenticated(subject(), identity.device, identity.inode),
            Some(original.clone())
        );
        // Rejecting and deleting the candidate changes the same inode again.
        fs::remove_file(linked).unwrap();
        assert!(retained.ensure_consistent().is_err());
        retained.reconcile_registered_metadata_on_worker().unwrap();
        assert_eq!(
            retained.authenticated(subject(), identity.device, identity.inode),
            Some(original)
        );
    }

    #[test]
    fn worker_reconciliation_never_blesses_changed_bytes_with_restored_content_metadata() {
        let root = tempfile::tempdir().unwrap();
        let application = application(root.path(), 1);
        let mut writer = OpenOptions::new()
            .write(true)
            .open(&application.executable)
            .unwrap();
        // An explicit fixture timestamp keeps the test independent of the
        // wall clock and makes restoring mtime an exact, deterministic input.
        let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1);
        writer
            .set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
        let retained = snapshot(&application).prepare().unwrap();
        let expected = retained.fingerprint.clone();
        fs::hard_link(&application.executable, root.path().join("candidate-link")).unwrap();
        writer.write_all(&native_image(2)).unwrap();
        writer
            .set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
        let RetainedFile::Registered(file, stamp) = &retained.image else {
            panic!("registered image")
        };
        let original_stamp = *stamp.lock().unwrap();
        assert!(
            original_stamp.same_content_and_security(&ImageMetadata::of(&file.metadata().unwrap()))
        );
        assert!(retained.reconcile_registered_metadata_on_worker().is_err());
        assert_eq!(
            *stamp.lock().unwrap(),
            original_stamp,
            "a failed reconciliation publishes nothing"
        );
        assert_eq!(retained.fingerprint, expected);
        assert!(retained
            .authenticated(subject(), expected.device, expected.inode)
            .is_none());
    }

    #[test]
    fn system_declarations_use_protected_path_admission() {
        let actual = ApplicationSpec {
            id: "system-app".into(),
            source: ApplicationSource::System {
                executable: "/usr/bin/true".into(),
            },
            launcher: None,
            arguments: Vec::new(),
            environment: BTreeMap::new(),
            working_directory: ApplicationWorkingDirectory::ProjectRoot,
            display_server: ApplicationDisplayServer::Wayland,
            background: None,
        };
        let selected = LaunchImagePreparation::snapshot_from(
            Some(LaunchImageDeclaration {
                source_key: "protected-selection".into(),
                expected: ExpectedImage::System {
                    executable: "/usr/bin/true".into(),
                    revision: None,
                },
            }),
            |_| panic!("a system declaration must not consult the registry"),
        )
        .unwrap()
        .unwrap()
        .with_launch_spec(actual.clone())
        .prepare_for_launch()
        .unwrap()
        .unwrap();
        let expected = &selected.fingerprint;
        let fact = selected
            .authenticated(subject(), expected.device, expected.inode)
            .unwrap();
        assert_eq!(fact.revision, expected.revision);
        assert_eq!(
            fact.launch_recipe,
            Some(application_recipe_revision(&actual).unwrap())
        );
        let mut exact = LaunchImageDeclaration {
            source_key: selected.source_key.clone(),
            expected: ExpectedImage::System {
                executable: "/usr/bin/true".into(),
                revision: Some(expected.revision.clone()),
            },
        };
        assert!(
            LaunchImagePreparation::snapshot_from(Some(exact.clone()), |_| unreachable!())
                .unwrap()
                .unwrap()
                .prepare()
                .is_ok()
        );
        let ExpectedImage::System { revision, .. } = &mut exact.expected else {
            unreachable!();
        };
        let wrong: seeddesk_core::launch_image::ImageRevision =
            if expected.revision.as_str() == "a".repeat(64) {
                "b"
            } else {
                "a"
            }
            .repeat(64)
            .parse()
            .unwrap();
        *revision = Some(wrong);
        assert!(
            LaunchImagePreparation::snapshot_from(Some(exact), |_| unreachable!())
                .unwrap()
                .unwrap()
                .prepare_for_launch()
                .is_err()
        );
        let root = tempfile::tempdir().unwrap();
        let application = application(root.path(), 1);
        let revision = fingerprint_trusted_file(&File::open(&application.executable).unwrap())
            .unwrap()
            .revision;
        let declared = LaunchImageDeclaration {
            source_key: "system-source".into(),
            expected: ExpectedImage::System {
                executable: application.executable.to_str().unwrap().into(),
                revision: Some(revision),
            },
        };
        let mut optional = declared.clone();
        let ExpectedImage::System { revision, .. } = &mut optional.expected else {
            unreachable!();
        };
        *revision = None;
        assert!(
            LaunchImagePreparation::snapshot_from(Some(optional), |_| unreachable!())
                .unwrap()
                .unwrap()
                .prepare_for_launch()
                .unwrap()
                .is_none(),
            "unsupported initial metadata grants no fact and preserves ordinary startup"
        );
        let preparing = LaunchImagePreparation::snapshot_from(Some(declared), |_| {
            panic!("a system declaration must not consult the registry")
        })
        .unwrap()
        .unwrap();
        assert!(
            preparing.prepare().is_err(),
            "matching bytes do not admit an unprotected path"
        );
    }

    #[test]
    fn retained_registered_and_system_images_verify_through_non_sync_statx_and_system_uses_o_path()
    {
        let root = tempfile::tempdir().unwrap();
        let app = application(root.path(), 1);
        let plain_registered = ImageMetadata::of(&fs::metadata(&app.executable).unwrap());
        let registered = snapshot(&app).prepare().unwrap();
        let RetainedFile::Registered(reg_file, _) = &registered.image else {
            panic!("expected registered image");
        };
        assert_eq!(
            ImageMetadata::cached_of(reg_file).unwrap(),
            plain_registered
        );
        assert!(registered
            .ensure_consistent_with(&service_principals::kernel_statx)
            .is_ok());
        assert!(registered
            .ensure_consistent_with(&|fd, path, flags, mask| {
                let mut answer = service_principals::kernel_statx(fd, path, flags, mask)?;
                answer.stx_size = answer.stx_size.wrapping_add(1);
                Ok(answer)
            })
            .is_err());

        let plain_system = ImageMetadata::of(&fs::metadata("/usr/bin/true").unwrap());
        let system = LaunchImagePreparation::snapshot_from(
            Some(LaunchImageDeclaration {
                source_key: "protected-selection".into(),
                expected: ExpectedImage::System {
                    executable: "/usr/bin/true".into(),
                    revision: None,
                },
            }),
            |_| panic!("a system declaration must not consult the registry"),
        )
        .unwrap()
        .unwrap()
        .prepare()
        .unwrap();
        let RetainedFile::System(sys_fd, _) = &system.image else {
            panic!("expected system image");
        };
        assert!(rustix::fs::fcntl_getfl(sys_fd)
            .unwrap()
            .contains(OFlags::PATH));
        assert_eq!(ImageMetadata::cached_of(sys_fd).unwrap(), plain_system);
        assert!(system
            .ensure_consistent_with(&service_principals::kernel_statx)
            .is_ok());
        assert!(system
            .ensure_consistent_with(&|fd, path, flags, mask| {
                let mut answer = service_principals::kernel_statx(fd, path, flags, mask)?;
                answer.stx_size = answer.stx_size.wrapping_add(1);
                Ok(answer)
            })
            .is_err());
        for bit in [
            StatxFlags::TYPE,
            StatxFlags::MODE,
            StatxFlags::NLINK,
            StatxFlags::UID,
            StatxFlags::GID,
            StatxFlags::MTIME,
            StatxFlags::CTIME,
            StatxFlags::INO,
            StatxFlags::SIZE,
        ] {
            assert!(
                system
                    .ensure_consistent_with(&|fd, path, flags, mask| {
                        let mut answer = service_principals::kernel_statx(fd, path, flags, mask)?;
                        answer.stx_mask &= !bit.bits();
                        Ok(answer)
                    })
                    .is_err(),
                "missing bit {bit:?} must be refused"
            );
        }
    }
}

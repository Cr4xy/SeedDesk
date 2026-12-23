//! Exact accepted theme deltas and owner-scoped preview transactions.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Seek, SeekFrom, Write},
    ops::Deref,
    os::fd::AsRawFd,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use seeddesk_asset_repositories::{
    assets::SourceError,
    configuration,
    lock::{self, LockPurpose, Wait},
    theme_installation::CheckedPreview,
    Locations,
};
use seeddesk_ui::appearance::{
    self,
    service::{Operation, Reply, Request},
    theme::{
        bundle::{AssetThemeSource, WasmTrustContext},
        repository::{
            self, AvailableThemes, RepositoryTheme, RepositoryThemes, ThemePreview,
            MAX_CATALOGUE_BYTES,
        },
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use seeddesk_core::clock::Watchdog;

use super::artifacts::protected::ProtectedArtifactDirectory;
use crate::{AppWorktreeWork, ChatWorkspace};

pub(crate) mod bundle;

use bundle::{Offered, ProgramRefusal};

pub const RETAINED: &str = "theme-preview.json";

/// Uses the proof's read-only preview document prefix so validation admits it and executable copy
/// skips it.
const BUNDLE_DOCUMENT_PREFIX: &str = "app-preview-catalog-theme-bundle-";
const BUNDLE_DOCUMENT_SCHEMA: u32 = 1;
/// Two hexadecimal digits per byte of the source and every file, with room
/// for the document's own fields.
const MAX_BUNDLE_DOCUMENT_BYTES: u64 =
    2 * (bundle::MAX_TOTAL_BYTES + repository::MAX_THEME_BYTES as u64) + 1024 * 1024;

fn bundle_document_name(reference: &str) -> String {
    format!(
        "{BUNDLE_DOCUMENT_PREFIX}{}.json",
        bundle::sha256_hex(reference.as_bytes())
    )
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetainedBundle {
    schema: u32,
    reference: String,
    commit: String,
    /// The theme source, hexadecimal.
    source: String,
    /// Every declared file by its declared path, hexadecimal.
    files: BTreeMap<String, String>,
}

fn decode_hex(text: &str) -> Result<Vec<u8>> {
    ensure!(
        text.len().is_multiple_of(2),
        "a retained theme bundle is malformed"
    );
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(anyhow::anyhow!("a retained theme bundle is malformed")),
    };
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    pairs
        .iter()
        .map(|[high, low]| Ok((digit(*high)? << 4) | digit(*low)?))
        .collect()
}

/// The accepted theme delta together with the retained bundle documents of
/// its bundled themes, opened from the proof that accepted them.
#[derive(Debug)]
pub struct AcceptedThemes {
    delta: ThemePreview,
    bundles: Vec<(String, fs::File)>,
}

impl AcceptedThemes {
    pub fn delta(&self) -> &ThemePreview {
        &self.delta
    }
}

impl Deref for AcceptedThemes {
    type Target = ThemePreview;
    fn deref(&self) -> &ThemePreview {
        &self.delta
    }
}

fn open_document(path: &Path) -> Result<Option<fs::File>> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open the retained theme bundle"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_BUNDLE_DOCUMENT_BYTES,
        "a retained theme bundle must be a bounded regular file"
    );
    Ok(Some(file))
}

fn read_document(mut file: &fs::File) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    file.take(MAX_BUNDLE_DOCUMENT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_BUNDLE_DOCUMENT_BYTES,
        "a retained theme bundle exceeds its size limit"
    );
    Ok(bytes)
}

/// Previews are never drawn as approved because files come from a chat worktree regardless of
/// commit name.
fn preview_offered(locations: &Locations, repository: &str, commit: &str) -> Offered {
    ListedTrusts::read(locations).offered(repository, commit)
}

/// Whether the asset repository list names each repository it lists as
/// co-developed; nothing while it cannot be read.
struct ListedTrusts(Option<BTreeMap<String, bool>>);

impl ListedTrusts {
    fn read(locations: &Locations) -> Self {
        Self(configuration::read(locations).ok().map(|configuration| {
            configuration
                .repositories
                .iter()
                .map(|entry| (entry.name.to_string(), entry.trust.is_co_dev()))
                .collect()
        }))
    }

    fn co_developed(&self, repository: &str) -> bool {
        self.0
            .as_ref()
            .is_some_and(|listed| listed.get(repository) == Some(&true))
    }

    fn offered(&self, repository: &str, commit: &str) -> Offered {
        Offered {
            trust: WasmTrustContext::for_asset_repository(AssetThemeSource {
                co_developed: self.co_developed(repository),
                preview: true,
                commit,
                approved: None,
                approved_commit: None,
                sighted: false,
            }),
            program: match &self.0 {
                None => ProgramRefusal::PreviewUnreadable,
                Some(listed) if listed.contains_key(repository) => ProgramRefusal::Preview,
                Some(_) => ProgramRefusal::PreviewUnlisted,
            },
        }
    }
}

/// Reads and verifies each declared bundle file from its worktree without following symlinks,
/// enforcing the trust-specific byte limit under `offered`.
#[allow(clippy::too_many_arguments)]
fn retain_bundle(
    proof: &ProtectedArtifactDirectory,
    reference: &str,
    commit: &str,
    package: &Path,
    source: &[u8],
    spec: &appearance::theme::bundle::ThemeBundleSpec,
    sounds: &appearance::theme::sounds::Sounds,
    offered: Offered,
) -> Result<()> {
    let root = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(package)
        .context("open the accepted theme package")?;
    let files = bundle::collect_for_sounds(spec, Some(sounds), offered, |declared| {
        bundle::open_beneath(&root, &declared.path)
            .and_then(|file| bundle::read_bounded(file, declared.read_limit))
            .map_err(|error| {
                SourceError::Refused(format!(
                    "The theme bundle file {:?} cannot be previewed: {error}",
                    declared.path
                ))
            })
    })
    .map_err(|error| anyhow::anyhow!("{reference}: {error}"))?;
    let document = RetainedBundle {
        schema: BUNDLE_DOCUMENT_SCHEMA,
        reference: reference.to_owned(),
        commit: commit.to_owned(),
        source: seeddesk_core::digest::hex(source),
        files: files
            .iter()
            .map(|(path, bytes)| (path.clone(), seeddesk_core::digest::hex(bytes)))
            .collect(),
    };
    drop(files);
    proof.store_document(
        std::ffi::OsStr::new(&bundle_document_name(reference)),
        &serde_json::to_vec(&document)?,
    )
}

/// One bundled preview theme, verified again from its retained document.
struct LoadedBundle<'a> {
    entry: &'a RepositoryTheme,
    source: Vec<u8>,
    files: bundle::Files,
    offered: Offered,
}

fn load_bundles<'a>(
    locations: &Locations,
    delta: &'a ThemePreview,
    bundles: &[(String, fs::File)],
) -> Result<Vec<LoadedBundle<'a>>> {
    let mut loaded = Vec::new();
    for entry in &delta.themes {
        let Some(spec) = &entry.theme.bundle else {
            continue;
        };
        let reference =
            repository::reference(&entry.repository, &entry.id).map_err(anyhow::Error::msg)?;
        let name = bundle_document_name(&reference);
        let (_, file) = bundles
            .iter()
            .find(|(document, _)| *document == name)
            .context("the accepted theme bundle is missing; run make check again")?;
        let document: RetainedBundle = serde_json::from_slice(&read_document(file)?)
            .context("read the retained theme bundle")?;
        ensure!(
            document.schema == BUNDLE_DOCUMENT_SCHEMA
                && document.reference == reference
                && document.commit == entry.commit,
            "the retained theme bundle does not belong to the accepted theme"
        );
        let source = decode_hex(&document.source)?;
        ensure!(
            source.len() <= repository::MAX_THEME_BYTES,
            "the retained theme source exceeds its size limit"
        );
        if let Some(request) = &entry.request {
            ensure!(
                request.source_sha256 == bundle::sha256_hex(&source),
                "the permission request belongs to a different theme file"
            );
        }
        let theme = repository::validate_theme(&entry.id, std::str::from_utf8(&source)?)
            .map_err(anyhow::Error::msg)?;
        ensure!(
            theme == entry.theme,
            "the retained theme bundle does not belong to the accepted theme"
        );
        let files = document
            .files
            .iter()
            .map(|(path, bytes)| Ok((path.clone(), decode_hex(bytes)?)))
            .collect::<Result<bundle::Files>>()?;
        let offered = preview_offered(locations, &entry.repository, &entry.commit);
        bundle::verify_for_sounds(spec, Some(&entry.theme.sounds), offered, &files)
            .map_err(|error| anyhow::anyhow!("{reference}: {error}"))?;
        loaded.push(LoadedBundle {
            entry,
            source,
            files,
            offered,
        });
    }
    Ok(loaded)
}

/// Callers hold the installation lock; an unreadable preview leaves bundle directories untouched.
fn prune_preview_bundles(home: &Path) -> Result<()> {
    let keep = match read_optional(&repository::preview_path(home))? {
        Some(bytes) => match ThemePreview::read(&bytes) {
            Ok(preview) => preview
                .themes
                .iter()
                .filter(|theme| theme.theme.bundle.is_some())
                .map(|theme| {
                    (
                        theme.repository.clone(),
                        theme.id.clone(),
                        theme.commit.clone(),
                    )
                })
                .collect(),
            Err(_) => return Ok(()),
        },
        None => BTreeSet::new(),
    };
    bundle::retain_only(&repository::preview_bundles_root(home), &keep)
        .context("remove retired theme preview bundles")
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            metadata.is_file() && metadata.len() <= MAX_CATALOGUE_BYTES as u64,
            "theme snapshot must be a bounded regular file"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect theme snapshot"),
    }
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open theme snapshot"),
    };
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    ensure!(
        opened.is_file()
            && named.is_file()
            && opened.dev() == named.dev()
            && opened.ino() == named.ino(),
        "theme snapshot must be a regular file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_CATALOGUE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_CATALOGUE_BYTES,
        "theme snapshot exceeds its size limit"
    );
    Ok(Some(bytes))
}

pub(in crate::gate) fn references(
    workspace: &ChatWorkspace,
    work: &[AppWorktreeWork],
) -> Result<Vec<String>> {
    let checkouts = work
        .iter()
        .map(
            |source| seeddesk_core::repository_apps::AssetRepositoryCheckout {
                name: source.repository.clone(),
                checkout: source.path.clone(),
            },
        )
        .collect::<Vec<_>>();
    let paths = work
        .iter()
        .flat_map(AppWorktreeWork::composed_paths)
        .collect::<Vec<_>>();
    Ok(
        seeddesk_core::repository_apps::classify_preview_with_repositories(
            &workspace.path,
            &checkouts,
            &paths,
        )?
        .theme_references()
        .to_vec(),
    )
}

/// Materialize only the exact references the accepted range owns, including tombstones.
pub(in crate::gate) fn retain(
    workspace: &ChatWorkspace,
    proof: &ProtectedArtifactDirectory,
    references: &[String],
    work: &[AppWorktreeWork],
) -> Result<()> {
    if references.is_empty() {
        return Ok(());
    }
    retain_in(
        &Locations::of_this_user()?,
        workspace,
        proof,
        references,
        work,
    )
}

fn retain_in(
    locations: &Locations,
    workspace: &ChatWorkspace,
    proof: &ProtectedArtifactDirectory,
    references: &[String],
    work: &[AppWorktreeWork],
) -> Result<()> {
    if references.is_empty() {
        return Ok(());
    }
    let mut delta = ThemePreview {
        schema: 1,
        owner: workspace.identity.clone(),
        themes: Vec::new(),
        removed: Vec::new(),
    };
    for reference in references {
        let (name, id) =
            repository::split_reference(reference).context("invalid preview theme reference")?;
        let source = work
            .iter()
            .find(|source| source.repository == name)
            .context("theme preview has no accepted repository worktree")?;
        let discovered = seeddesk_asset_repositories::assets::discover(&source.path)
            .map_err(anyhow::Error::msg)?;
        if let Some(problem) = discovered
            .problems
            .iter()
            .find(|problem| problem.directory == Path::new(id))
        {
            anyhow::bail!("{}: {}", reference, problem.message);
        }
        if let Some(package) = discovered.packages.iter().find(|package| {
            package.id == id
                && package.kind == seeddesk_asset_repositories::assets::AssetKind::Theme
        }) {
            let (file, size) = seeddesk_core::beneath::open_regular_file(
                &source.path,
                &package.directory.join(&package.file),
            )?;
            ensure!(
                size <= repository::MAX_THEME_BYTES as u64,
                "accepted theme exceeds its source size limit"
            );
            let mut written = Vec::new();
            file.take(repository::MAX_THEME_BYTES as u64 + 1)
                .read_to_end(&mut written)?;
            ensure!(
                written.len() <= repository::MAX_THEME_BYTES,
                "accepted theme exceeds its source size limit"
            );
            let theme = repository::validate_theme(id, std::str::from_utf8(&written)?)
                .map_err(anyhow::Error::msg)?;
            let commit = source
                .head_oid
                .clone()
                .context("theme repository has no commit")?;
            if let Some(spec) = &theme.bundle {
                retain_bundle(
                    proof,
                    reference,
                    &commit,
                    &source.path.join(&package.directory),
                    &written,
                    spec,
                    &theme.sounds,
                    preview_offered(locations, name, &commit),
                )?;
            }
            delta.themes.push(RepositoryTheme {
                repository: name.to_owned(),
                id: id.to_owned(),
                commit,
                request: bundle::requested_access(&package.theme_permissions, &written),
                theme,
            });
        } else {
            delta.removed.push(reference.clone());
        }
    }
    let bytes = delta.to_bytes().map_err(anyhow::Error::msg)?;
    proof.store_document(std::ffi::OsStr::new(RETAINED), &bytes)?;
    Ok(())
}

pub fn accepted(
    workspace: &ChatWorkspace,
    proof: &ProtectedArtifactDirectory,
    references: &[String],
) -> Result<Option<AcceptedThemes>> {
    if references.is_empty() {
        return Ok(None);
    }
    let bytes = read_optional(&proof.publication_path(RETAINED))?
        .context("the accepted theme delta is missing; run make check again")?;
    let delta = ThemePreview::read(&bytes).map_err(anyhow::Error::msg)?;
    let mut actual = delta
        .themes
        .iter()
        .map(|theme| repository::reference(&theme.repository, &theme.id))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(anyhow::Error::msg)?;
    actual.extend(delta.removed.iter().cloned());
    actual.sort();
    actual.dedup();
    let mut expected = references.to_vec();
    expected.sort();
    expected.dedup();
    ensure!(
        delta.owner == workspace.identity && actual == expected,
        "the retained theme delta does not match the accepted scope"
    );
    let mut bundles = Vec::new();
    for theme in delta
        .themes
        .iter()
        .filter(|theme| theme.theme.bundle.is_some())
    {
        let reference =
            repository::reference(&theme.repository, &theme.id).map_err(anyhow::Error::msg)?;
        let name = bundle_document_name(&reference);
        let file = open_document(&proof.publication_path(&name))?
            .context("the accepted theme bundle is missing; run make check again")?;
        bundles.push((name, file));
    }
    Ok(Some(AcceptedThemes { delta, bundles }))
}

/// Completing a deferred payload build preserves the delta accepted earlier.
pub(in crate::gate) fn copy_accepted(
    workspace: &ChatWorkspace,
    proof: &ProtectedArtifactDirectory,
    references: &[String],
) -> Result<()> {
    if references.is_empty() {
        return Ok(());
    }
    let (_, previous) = super::artifacts::receipts::restore_protected_build(workspace)?
        .context("the deferred preview has lost its accepted theme delta")?;
    let accepted =
        accepted(workspace, &previous, references)?.context("missing accepted theme delta")?;
    for (name, file) in &accepted.bundles {
        proof.store_document(std::ffi::OsStr::new(name), &read_document(file)?)?;
    }
    proof.store_document(
        std::ffi::OsStr::new(RETAINED),
        &accepted.delta.to_bytes().map_err(anyhow::Error::msg)?,
    )
}

fn write_exact(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = pin_parent(path, true)?;
    let target = pinned_entry(&parent, path)?;
    let mut replacing = seeddesk_atomic_file::Replacing::create_exact(target)?;
    replacing.write_all(bytes)?;
    replacing.commit()?;
    Ok(())
}

fn pinned_entry(parent: &fs::File, path: &Path) -> Result<PathBuf> {
    Ok(
        // descriptor-path: in-process rename/unlink through the held parent; never passed to a child
        PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd())).join(
            path.file_name()
                .context("theme snapshot has no file name")?,
        ),
    )
}

/// Pin the trusted home-data directory through publication. Existing home
/// directory aliases remain supported; no worktree-controlled parent is used.
fn pin_parent(path: &Path, create: bool) -> Result<fs::File> {
    let parent = path.parent().context("theme snapshot has no parent")?;
    if create {
        fs::create_dir_all(parent)?;
    }
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(parent)
        .context("pin theme snapshot parent")
}

fn remove_exact(path: &Path) -> Result<()> {
    let parent = pin_parent(path, false)?;
    match fs::remove_file(pinned_entry(&parent, path)?) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Restore {
    owner: String,
    candidate: String,
    digest: String,
    previous_selection: String,
    introduced: Vec<String>,
}

fn restore_path(home: &Path) -> PathBuf {
    repository::preview_path(home).with_file_name("preview-restore.json")
}

fn digest(bytes: &[u8]) -> String {
    seeddesk_core::digest::hex(Sha256::digest(bytes))
}

fn serial(home: &Path) -> Result<seeddesk_asset_repositories::lock::HeldLock> {
    let locations = Locations::under_home(home);
    lock::acquire(
        &lock::installation_lock(&locations),
        LockPurpose::Installation,
        Wait::Yes,
    )?
    .context("theme installation lock was unavailable")
}

/// Bounds one whole exchange with the desktop's appearance service: the
/// desktop answers a Poll when its job is done, and this is how long the
/// preview waits for that answer before it gives up.
const APPEARANCE_SERVICE: Watchdog = Watchdog::named("theme_preview.appearance_service");
const APPEARANCE_SERVICE_BOUND: Duration = Duration::from_secs(30);

fn ask(call: &mut impl FnMut(Operation) -> Result<Reply>, operation: Operation) -> Result<Reply> {
    let deadline = APPEARANCE_SERVICE.deadline(APPEARANCE_SERVICE_BOUND);
    appearance::service::exchange(operation, &mut *call, || {
        !APPEARANCE_SERVICE.expired(deadline)
    })
}

pub(crate) fn service(operation: Operation) -> Result<Reply> {
    let body = serde_json::to_vec(&Request::new(operation))?;
    let bytes = seeddesk_core::desktop_service::call(
        &seeddesk_core::desktop_service::socket_path(unsafe { libc::geteuid() }),
        &body,
        None,
        None,
        Duration::from_secs(10),
    )?;
    serde_json::from_slice(&bytes).context("read appearance service reply")
}

pub struct Overlay {
    home: PathBuf,
    written: Vec<u8>,
    previous: Option<Vec<u8>>,
    previous_restore: Option<Vec<u8>>,
    selection_restore: Restore,
    committed: bool,
}

impl Overlay {
    pub fn begin(home: &Path, accepted: &AcceptedThemes, candidate: &str) -> Result<Self> {
        Self::begin_asking(home, &accepted.delta, &accepted.bundles, candidate, service)
    }

    /// Query runs under the installation lock because the desktop keeps only one pending Query per
    /// caller process.
    fn begin_asking(
        home: &Path,
        delta: &ThemePreview,
        bundles: &[(String, fs::File)],
        candidate: &str,
        mut call: impl FnMut(Operation) -> Result<Reply>,
    ) -> Result<Self> {
        let _lock = serial(home)?;
        let before = match ask(&mut call, Operation::Query)? {
            Reply::Current { snapshot, .. } | Reply::Saved { snapshot } => snapshot,
            _ => anyhow::bail!("Appearance could not be read before the theme preview"),
        };
        Self::begin_locked(
            home,
            delta,
            bundles,
            candidate,
            before.preferences.theme.as_str(),
        )
    }

    #[cfg(test)]
    fn begin_with(
        home: &Path,
        delta: &ThemePreview,
        bundles: &[(String, fs::File)],
        candidate: &str,
        selection: &str,
    ) -> Result<Self> {
        let _lock = serial(home)?;
        Self::begin_locked(home, delta, bundles, candidate, selection)
    }

    /// Caller holds the installation lock; bundles land before the preview file so failure leaves
    /// the prior preview intact.
    fn begin_locked(
        home: &Path,
        delta: &ThemePreview,
        bundles: &[(String, fs::File)],
        candidate: &str,
        selection: &str,
    ) -> Result<Self> {
        let loaded = load_bundles(&Locations::under_home(home), delta, bundles)?;
        let path = repository::preview_path(home);
        let _directory = pin_parent(&path, true)?;
        let previous = read_optional(&path)?;
        let previous_restore = read_optional(&restore_path(home))?;
        let installed = match read_optional(&repository::catalogue_path(home))? {
            Some(bytes) => RepositoryThemes::read(&bytes).map_err(anyhow::Error::msg)?,
            None => RepositoryThemes {
                schema: 1,
                themes: Vec::new(),
            },
        };
        let available = AvailableThemes::of(&installed, None);
        let written = delta.to_bytes().map_err(anyhow::Error::msg)?;
        let restore = Restore {
            owner: delta.owner.clone(),
            candidate: candidate.to_owned(),
            digest: digest(&written),
            previous_selection: if available.contains(selection) {
                selection
            } else {
                "original"
            }
            .to_owned(),
            introduced: delta
                .themes
                .iter()
                .filter_map(|theme| repository::reference(&theme.repository, &theme.id).ok())
                .filter(|reference| !available.contains(reference))
                .collect(),
        };
        let restore_bytes = serde_json::to_vec(&restore)?;
        let materialized = loaded.iter().try_for_each(|loaded| {
            let entry = loaded.entry;
            let spec = entry
                .theme
                .bundle
                .as_ref()
                .expect("loaded bundles have one");
            bundle::materialize(
                &repository::preview_bundle_dir(home, &entry.repository, &entry.id, &entry.commit),
                &loaded.source,
                spec,
                loaded.offered.trust,
                &loaded.files,
            )
        });
        drop(loaded);
        if let Err(error) = materialized {
            prune_preview_bundles(home)?;
            return Err(error).context("write the theme preview bundles");
        }
        if let Err(error) = write_exact(&restore_path(home), &restore_bytes) {
            prune_preview_bundles(home)?;
            return Err(error);
        }
        if let Err(error) = write_exact(&path, &written) {
            replace_optional(&restore_path(home), previous_restore.as_deref())?;
            prune_preview_bundles(home)?;
            return Err(error).context("publish theme preview");
        }
        Ok(Self {
            home: home.to_owned(),
            written,
            previous,
            previous_restore,
            selection_restore: Restore {
                previous_selection: selection.to_owned(),
                ..restore
            },
            committed: false,
        })
    }

    pub fn rollback(mut self) -> Result<()> {
        self.rollback_with(service)
    }

    fn rollback_with(&mut self, mut call: impl FnMut(Operation) -> Result<Reply>) -> Result<()> {
        let _lock = serial(&self.home)?;
        let path = repository::preview_path(&self.home);
        if read_optional(&path)?.as_deref() != Some(&self.written) {
            self.committed = true;
            return prune_preview_bundles(&self.home);
        }
        replace_optional(&path, self.previous.as_deref())?;
        replace_optional(&restore_path(&self.home), self.previous_restore.as_deref())?;
        self.committed = true;
        prune_preview_bundles(&self.home)?;
        let installed = match read_optional(&repository::catalogue_path(&self.home))? {
            Some(bytes) => RepositoryThemes::read(&bytes).map_err(anyhow::Error::msg)?,
            None => RepositoryThemes::default(),
        };
        let previous = self
            .previous
            .as_deref()
            .map(ThemePreview::read)
            .transpose()
            .map_err(anyhow::Error::msg)?;
        let available = AvailableThemes::of(&installed, previous.as_ref());
        let queried = ask(&mut call, Operation::Query);
        match choose_again(
            &mut call,
            queried,
            self.selection_restore.clone(),
            &available,
        ) {
            Restoration::Restored | Restoration::Untouched => Ok(()),
            Restoration::Failed(reason) => Err(anyhow::anyhow!(
                "the theme preview was withdrawn, but the earlier theme could not be chosen \
                 again: {reason}"
            )),
        }
    }

    /// Keep this preview; the bundles only the replaced preview named go.
    pub fn commit(mut self) {
        self.committed = true;
        let prune = || -> Result<()> {
            let _lock = serial(&self.home)?;
            prune_preview_bundles(&self.home)
        };
        if let Err(error) = prune() {
            let _ = crate::diagnostic_line(format!(
                "mutator_theme_preview_bundles_uncollected reason={error:?}\n"
            ));
        }
    }
}

fn replace_optional(path: &Path, bytes: Option<&[u8]>) -> Result<()> {
    match bytes {
        Some(bytes) => write_exact(path, bytes)?,
        None => remove_exact(path)?,
    }
    Ok(())
}

impl Drop for Overlay {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let rollback = || -> Result<()> {
            let _lock = serial(&self.home)?;
            let path = repository::preview_path(&self.home);
            if read_optional(&path)?.as_deref() == Some(&self.written) {
                replace_optional(&path, self.previous.as_deref())?;
                replace_optional(&restore_path(&self.home), self.previous_restore.as_deref())?;
            }
            prune_preview_bundles(&self.home)
        };
        if let Err(error) = rollback() {
            let _ = crate::diagnostic_line(format!(
                "mutator_theme_preview_rollback_failed reason={error:?}\n"
            ));
        }
    }
}

/// Remove only this exact active overlay; a newer preview remains authoritative.
pub fn teardown(candidate: &str) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    if let Err(error) = teardown_with(&home, candidate, service) {
        let _ = crate::diagnostic_line(format!(
            "mutator_theme_preview_teardown_failed reason={error:?}\n"
        ));
    }
}

/// Ends the preview of `candidate`. The overlay goes even when the earlier
/// selection cannot be chosen again, which is then the error: a preview
/// nobody retries must not stay published.
fn teardown_with(
    home: &Path,
    candidate: &str,
    call: impl FnMut(Operation) -> Result<Reply>,
) -> Result<()> {
    // Serialize through selection restoration as well as file removal: a
    // newer overlay cannot start between the owner check and the CAS Apply.
    let _lock = serial(home)?;
    match teardown_locked(home, candidate, call)? {
        Restoration::Restored | Restoration::Untouched => Ok(()),
        Restoration::Failed(reason) => Err(anyhow::anyhow!(
            "the theme preview was removed, but the earlier theme could not be chosen again: \
             {reason}"
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Restoration {
    /// It was chosen again, or needed no change.
    Restored,
    /// There was no such preview, so nothing was done.
    Untouched,
    /// The preview was removed, but the selection could not be read or
    /// written, for this reason.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WithdrawnPreview {
    pub repository: String,
    pub id: String,
    pub restore_failed: Option<String>,
    /// Whether the program the theme brings is what it was withdrawn for.
    pub program: bool,
    pub reason: String,
}

/// Caller holds the installation lock after publishing the catalogue.
pub(crate) fn hold_preview_to_trust(
    home: &Path,
    checked: &mut Option<CheckedPreview>,
    validator: &dyn Fn(bool) -> String,
    call: &mut dyn FnMut(Operation) -> Result<Reply>,
) -> PreviewHeld {
    match hold_preview_to_trust_with(home, checked, validator, call) {
        Ok(held) => {
            if let PreviewHeld::Withdrawn(withdrawn) = &held {
                let co_developed = ListedTrusts::read(&Locations::under_home(home))
                    .co_developed(&withdrawn.repository);
                let _ = crate::diagnostic_line(format!(
                    "mutator_theme_preview_withdrawn_beyond_trust reference={:?} reason={}\n",
                    format!("{}:{}", withdrawn.repository, withdrawn.id),
                    if co_developed {
                        format!("{:?}", withdrawn.reason)
                    } else {
                        crate::external_repository_text(&withdrawn.reason)
                    }
                ));
            }
            held
        }
        Err(error) => {
            let _ = crate::diagnostic_line(format!(
                "mutator_theme_preview_trust_check_failed reason={error:?}\n"
            ));
            PreviewHeld::Unknown
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreviewHeld {
    Absent,
    Shown,
    Withdrawn(WithdrawnPreview),
    /// The preview could not be checked; the next pass looks again.
    Unknown,
}

fn hold_preview_to_trust_with(
    home: &Path,
    checked: &mut Option<CheckedPreview>,
    validator: &dyn Fn(bool) -> String,
    call: &mut dyn FnMut(Operation) -> Result<Reply>,
) -> Result<PreviewHeld> {
    let (Some(restore), Some(current)) = (
        read_optional(&restore_path(home))?,
        read_optional(&repository::preview_path(home))?,
    ) else {
        *checked = None;
        return Ok(PreviewHeld::Absent);
    };
    let restore: Restore = serde_json::from_slice(&restore)?;
    let preview = ThemePreview::read(&current).map_err(anyhow::Error::msg)?;
    let trusts = ListedTrusts::read(&Locations::under_home(home));
    let digest = digest(&current);
    // What the same preview's bundles already passed; a new preview starts
    // afresh.
    let passed = checked
        .take()
        .filter(|checked| checked.digest == digest)
        .map(|checked| checked.bundles)
        .unwrap_or_default();
    let mut bundles = BTreeMap::new();
    let mut refusal = None;
    for theme in &preview.themes {
        let Some(spec) = theme.theme.bundle.as_ref() else {
            continue;
        };
        let reference =
            repository::reference(&theme.repository, &theme.id).map_err(anyhow::Error::msg)?;
        let validator = validator(trusts.co_developed(&theme.repository));
        if passed.get(&reference) == Some(&validator) {
            bundles.insert(reference, validator);
            continue;
        }
        let target =
            repository::preview_bundle_dir(home, &theme.repository, &theme.id, &theme.commit);
        match bundle::check_materialized_for_sounds(
            &target,
            spec,
            Some(&theme.theme.sounds),
            trusts.offered(&theme.repository, &theme.commit),
        ) {
            bundle::Materialized::Passes => {
                bundles.insert(reference, validator);
            }
            // Left unrecorded so the next pass re-checks it without re-reading already-recorded
            // bundles.
            bundle::Materialized::Unreadable => {}
            bundle::Materialized::Refused { reason, program } => {
                refusal = Some(WithdrawnPreview {
                    repository: theme.repository.clone(),
                    id: theme.id.clone(),
                    restore_failed: None,
                    program,
                    reason,
                });
                break;
            }
        }
    }
    let Some(withdrawn) = refusal else {
        *checked = Some(CheckedPreview { digest, bundles });
        return Ok(PreviewHeld::Shown);
    };
    let restoration = teardown_locked(home, &restore.candidate, call)?;
    *checked = None;
    Ok(PreviewHeld::Withdrawn(WithdrawnPreview {
        restore_failed: match restoration {
            Restoration::Failed(reason) => Some(reason),
            Restoration::Restored | Restoration::Untouched => None,
        },
        ..withdrawn
    }))
}

#[cfg(test)]
pub(crate) fn publish_preview_for_tests(
    home: &Path,
    candidate: &str,
    selection: &str,
    themes: Vec<(RepositoryTheme, Vec<u8>, bundle::Files)>,
) {
    let mut delta = ThemePreview {
        schema: 1,
        owner: "a".repeat(32),
        themes: Vec::new(),
        removed: Vec::new(),
    };
    for (entry, source, files) in themes {
        let spec = entry.theme.bundle.as_ref().expect("a bundled theme");
        bundle::materialize(
            &repository::preview_bundle_dir(home, &entry.repository, &entry.id, &entry.commit),
            &source,
            spec,
            preview_offered(
                &Locations::under_home(home),
                &entry.repository,
                &entry.commit,
            )
            .trust,
            &files,
        )
        .unwrap();
        delta.themes.push(entry);
    }
    let written = delta.to_bytes().unwrap();
    let restore = Restore {
        owner: delta.owner.clone(),
        candidate: candidate.to_owned(),
        digest: digest(&written),
        previous_selection: selection.to_owned(),
        introduced: delta
            .themes
            .iter()
            .map(|theme| repository::reference(&theme.repository, &theme.id).unwrap())
            .collect(),
    };
    let _directory = pin_parent(&repository::preview_path(home), true).unwrap();
    write_exact(&restore_path(home), &serde_json::to_vec(&restore).unwrap()).unwrap();
    write_exact(&repository::preview_path(home), &written).unwrap();
}

/// [`teardown_with`] for a caller already holding the installation lock.
fn teardown_locked(
    home: &Path,
    candidate: &str,
    mut call: impl FnMut(Operation) -> Result<Reply>,
) -> Result<Restoration> {
    let restore = {
        let Some(bytes) = read_optional(&restore_path(home))? else {
            return Ok(Restoration::Untouched);
        };
        let restore: Restore = serde_json::from_slice(&bytes)?;
        if restore.candidate != candidate {
            return Ok(Restoration::Untouched);
        }
        let path = repository::preview_path(home);
        let Some(current) = read_optional(&path)? else {
            return Ok(Restoration::Untouched);
        };
        if digest(&current) != restore.digest
            || ThemePreview::read(&current)
                .map_err(anyhow::Error::msg)?
                .owner
                != restore.owner
        {
            return Ok(Restoration::Untouched);
        }
        restore
    };
    // The selection is read before the preview goes, so that the theme it
    // names is still offered while it is read; the preview goes either way.
    let queried = ask(&mut call, Operation::Query);
    remove_exact(&repository::preview_path(home))?;
    remove_exact(&restore_path(home))?;
    prune_preview_bundles(home)?;
    let installed = match read_optional(&repository::catalogue_path(home))? {
        Some(bytes) => RepositoryThemes::read(&bytes).map_err(anyhow::Error::msg)?,
        None => RepositoryThemes {
            schema: 1,
            themes: Vec::new(),
        },
    };
    let available = AvailableThemes::of(&installed, None);
    Ok(choose_again(&mut call, queried, restore, &available))
}

/// Re-selects `restore`'s theme only if `queried` names one `available` no longer offers; requires
/// desktop save confirmation (a timeout while `Pending` fails), unless a concurrent change already
/// chose an offered theme.
fn choose_again(
    call: &mut impl FnMut(Operation) -> Result<Reply>,
    queried: Result<Reply>,
    mut restore: Restore,
    available: &AvailableThemes,
) -> Restoration {
    let snapshot = match queried {
        Ok(Reply::Current { snapshot, .. } | Reply::Saved { snapshot }) => snapshot,
        Ok(Reply::Unavailable { reason }) => {
            return Restoration::Failed(said(reason, READ_ANSWER_GONE))
        }
        Ok(_) => {
            return Restoration::Failed("the desktop did not say which theme is chosen".into())
        }
        Err(error) => return Restoration::Failed(format!("{error:#}")),
    };
    if available.contains(snapshot.preferences.theme.as_str()) {
        return Restoration::Restored;
    }
    if !available.contains(&restore.previous_selection) {
        restore.previous_selection = "original".into();
    }
    let Some(preferences) = restored_preferences(&restore, &snapshot) else {
        return Restoration::Restored;
    };
    let reason = match ask(
        call,
        Operation::Apply {
            expected: snapshot.revision,
            preferences,
        },
    ) {
        Ok(Reply::Saved { .. }) => return Restoration::Restored,
        Ok(Reply::Unavailable { reason }) => said(reason, SAVE_UNCONFIRMED),
        Ok(Reply::Pending { .. }) => {
            "the desktop did not finish choosing the earlier theme again".to_owned()
        }
        Ok(_) => "the desktop did not say whether it chose the earlier theme again".to_owned(),
        Err(error) => format!("{error:#}"),
    };
    // A change made elsewhere between the Query and the Apply wins over
    // ours, and is no failure while the theme it chose is one offered.
    match ask(call, Operation::Query) {
        Ok(Reply::Current { snapshot, .. } | Reply::Saved { snapshot })
            if available.contains(snapshot.preferences.theme.as_str()) =>
        {
            Restoration::Restored
        }
        _ => Restoration::Failed(reason),
    }
}

const READ_ANSWER_GONE: &str = "the desktop no longer has the answer to which theme is chosen";
const SAVE_UNCONFIRMED: &str = "the desktop could not confirm whether the change was saved";

fn said(reason: String, answer_gone: &str) -> String {
    if appearance::service::reloaded(&reason) {
        "the desktop was reloaded before it answered".into()
    } else if appearance::service::replaced(&reason) {
        answer_gone.into()
    } else {
        reason
    }
}

fn restored_preferences(
    restore: &Restore,
    snapshot: &appearance::Snapshot,
) -> Option<appearance::Preferences> {
    if !restore
        .introduced
        .iter()
        .any(|reference| reference == snapshot.preferences.theme.as_str())
    {
        return None;
    }
    let mut preferences = snapshot.preferences.clone();
    preferences.theme = appearance::theme::ThemeName::new(&restore.previous_selection).ok()?;
    Some(preferences)
}

#[cfg(test)]
mod tests;

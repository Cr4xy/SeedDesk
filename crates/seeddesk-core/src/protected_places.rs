//! SeedDesk's own folders and checkout, identified by device and inode so
//! every route that hands a folder or file to a sandboxed repository app or a
//! Flatpak asks the same question.
//!
//! Comparing by `(st_dev, st_ino)` rather than path text catches links that
//! lead into or through SeedDesk's own places, and recording every folder a
//! walk looks up a name in catches folders that hold a link on the way to a
//! place as well as folders that hold a store that does not exist yet.

use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::Read,
    os::unix::{ffi::OsStringExt, fs::OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::link_free::{self, LinkWalk};

/// Host-relative lock-card store below an account home.
pub const LOCK_CARDS_HOST_RELATIVE: &str = ".local/state/seeddesk-lock-cards";

/// SeedDesk's own configuration, data and state below the home: every folder
/// of its own an app's `<app_id>` or `seeddesk-<app_id>` could name. No app's
/// earlier data is ever found in one, so a co-developed app is given nothing
/// from inside, around or below any of them.
pub const SEEDDESK_OWN_FOLDERS_RELATIVE: [&str; 5] = [
    ".config/seeddesk",
    ".local/share/seeddesk",
    ".local/state/seeddesk",
    LOCK_CARDS_HOST_RELATIVE,
    ".local/state/seeddesk-window-checkpoints",
];

/// SeedDesk's host build and cache tree below an account home, which holds
/// programs built outside any sandbox. Kept apart from
/// [`SEEDDESK_OWN_FOLDERS_RELATIVE`], which also decides which folders may
/// never be treated as an app's earlier data.
pub const SEEDDESK_CACHE_RELATIVE: &str = ".cache/seeddesk";

/// Shared worktree storage directory name kept beside a checkout or inside a
/// configured storage base.
pub const MUTATOR_WORKTREE_STORAGE_ROOT_NAME: &str = ".seeddesk-mutator-worktrees";

/// Directory below `<common Git folder>/seeddesk/` holding per-chat storage
/// location records.
pub const LOCATION_DIRECTORY: &str = "mutator-storage";

/// Shared quarantine storage directory name kept beside a checkout.
pub const QUARANTINE_STORAGE_ROOT_NAME: &str = ".seeddesk-mutator-quarantine";

const MAX_GIT_POINTER_BYTES: u64 = 4 * 1024;
const MAX_LOCATION_RECORD_BYTES: u64 = 8 * 1024;

/// How an opened path stands with respect to SeedDesk's own places.
///
/// The path carried by [`Self::Store`] and [`Self::HoldsStore`] is for
/// diagnostics and logs only; it is skipped when serialized across the desktop
/// protocol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// The object is one of SeedDesk's stores or lies inside one.
    Store(PathBuf),
    /// The object holds a store or the checkout (including a folder holding a
    /// link on the way to one, or the nearest existing ancestor of a store
    /// that does not exist yet).
    HoldsStore(PathBuf),
    /// The object is SeedDesk's checkout working tree or lies inside it.
    Checkout,
    /// Everything else.
    Free,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireStanding {
    Store,
    HoldsStore,
    Checkout,
    Free,
}

impl Serialize for Standing {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let wire = match self {
            Self::Store(_) => WireStanding::Store,
            Self::HoldsStore(_) => WireStanding::HoldsStore,
            Self::Checkout => WireStanding::Checkout,
            Self::Free => WireStanding::Free,
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Standing {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        Ok(match WireStanding::deserialize(deserializer)? {
            WireStanding::Store => Self::Store(PathBuf::new()),
            WireStanding::HoldsStore => Self::HoldsStore(PathBuf::new()),
            WireStanding::Checkout => Self::Checkout,
            WireStanding::Free => Self::Free,
        })
    }
}

impl Standing {
    /// Whether this path is outside SeedDesk's protected places.
    #[must_use]
    pub fn is_free(&self) -> bool {
        matches!(self, Self::Free)
    }

    /// The protected place matched for logging, if any.
    #[must_use]
    pub fn place(&self) -> Option<&Path> {
        match self {
            Self::Store(path) | Self::HoldsStore(path) if !path.as_os_str().is_empty() => {
                Some(path.as_path())
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct Place {
    /// The walked real path when the place exists, otherwise the path asked
    /// for (used for logs).
    label: PathBuf,
    /// The walked real path when the walk succeeded.
    real: Option<PathBuf>,
    /// The object's `(st_dev, st_ino)` when the walk succeeded.
    id: Option<(u64, u64)>,
    /// Every folder `(st_dev, st_ino)` in which the walk looked up a name.
    passed: BTreeSet<(u64, u64)>,
}

impl Place {
    fn walk(path: PathBuf) -> Self {
        let mut passed = BTreeSet::new();
        match link_free::walk_links_recording(&path, |_, _| true, &mut passed) {
            Ok(walk) => Self {
                label: walk.walked.clone(),
                real: Some(walk.walked),
                id: Some((walk.device, walk.inode)),
                passed,
            },
            Err(_) => Self {
                label: path,
                real: None,
                id: None,
                passed,
            },
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct WorktreeStorageSettings {
    #[serde(default)]
    worktree_storage_bases: Vec<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct ChatLocationRecord {
    worktree: PathBuf,
}

#[derive(Debug, Deserialize)]
struct IntegrationLocationRecord {
    destination: PathBuf,
}

/// SeedDesk's protected places for one session.
#[derive(Clone, Debug, Default)]
pub struct ProtectedPlaces {
    stores: Vec<Place>,
    checkout: Option<Place>,
    common_git: Option<PathBuf>,
}

impl ProtectedPlaces {
    /// Builds the session's protected places for `home`, `uid` and optional
    /// SeedDesk `checkout`, returning any non-fatal settings/pointer read
    /// errors for the caller to log while keeping every other place in force.
    #[must_use]
    pub fn for_session(
        home: &Path,
        uid: u32,
        checkout: Option<&Path>,
    ) -> (Self, Vec<anyhow::Error>) {
        let mut runtime_folders = vec![
            PathBuf::from(format!("/run/user/{uid}")),
            PathBuf::from(crate::locations::RUNTIME_DIRECTORY),
            PathBuf::from(crate::locations::PRIVILEGED_SERVICE_RUNTIME_DIRECTORY),
            PathBuf::from(crate::locations::NETWORK_SERVICE_RUNTIME_DIRECTORY),
        ];
        if let Some(parent) =
            Path::new(crate::locations::DISPLAY_MANAGER_PREPARER_SOCKET_PATH).parent()
        {
            runtime_folders.push(parent.to_path_buf());
        }
        Self::new(home, &runtime_folders, checkout)
    }

    /// Builds protected places from explicit `home`, `runtime_folders` and
    /// optional `checkout`.
    #[must_use]
    pub fn new(
        home: &Path,
        runtime_folders: &[PathBuf],
        checkout: Option<&Path>,
    ) -> (Self, Vec<anyhow::Error>) {
        let mut errors = Vec::new();
        let mut store_paths: Vec<PathBuf> = Vec::new();
        let mut stores: Vec<Place> = Vec::new();
        let mut checkout_place: Option<Place> = None;
        let mut common_git: Option<PathBuf> = None;

        if let Some(checkout) = checkout {
            let walked_checkout = Place::walk(checkout.to_path_buf());
            let real_checkout = walked_checkout
                .real
                .clone()
                .unwrap_or_else(|| checkout.to_path_buf());
            checkout_place = Some(walked_checkout);

            // The checkout's Git folder (or linked gitdir + commondir).
            let dot_git = real_checkout.join(".git");
            match fs::symlink_metadata(&dot_git) {
                Ok(metadata) if metadata.is_file() => {
                    match parse_gitdir_file(&dot_git, &real_checkout) {
                        Ok(gitdir) => {
                            let gitdir_place = Place::walk(gitdir.clone());
                            let real_gitdir = gitdir_place.real.clone().unwrap_or(gitdir);
                            stores.push(gitdir_place);
                            let commondir_file = real_gitdir.join("commondir");
                            match read_commondir_file(&commondir_file, &real_gitdir) {
                                Ok(Some(commondir)) => {
                                    let commondir_place = Place::walk(commondir.clone());
                                    let real_common =
                                        commondir_place.real.clone().unwrap_or(commondir);
                                    stores.push(commondir_place);
                                    common_git = Some(real_common);
                                }
                                Ok(None) => {
                                    common_git = Some(real_gitdir);
                                }
                                Err(error) => {
                                    errors.push(error);
                                    common_git = Some(real_gitdir);
                                }
                            }
                        }
                        Err(error) => {
                            errors.push(error);
                            store_paths.push(dot_git);
                        }
                    }
                }
                _ => {
                    let dot_git_place = Place::walk(dot_git.clone());
                    let real_gitdir = dot_git_place.real.clone().unwrap_or(dot_git);
                    stores.push(dot_git_place);
                    let commondir_file = real_gitdir.join("commondir");
                    match read_commondir_file(&commondir_file, &real_gitdir) {
                        Ok(Some(commondir)) => {
                            let commondir_place = Place::walk(commondir.clone());
                            let real_common = commondir_place.real.clone().unwrap_or(commondir);
                            stores.push(commondir_place);
                            common_git = Some(real_common);
                        }
                        Ok(None) => {
                            common_git = Some(real_gitdir);
                        }
                        Err(error) => {
                            errors.push(error);
                            common_git = Some(real_gitdir);
                        }
                    }
                }
            }

            // Worktree and quarantine storage beside the real checkout.
            if let Some(parent) = real_checkout.parent() {
                store_paths.push(parent.join(MUTATOR_WORKTREE_STORAGE_ROOT_NAME));
                store_paths.push(parent.join(QUARANTINE_STORAGE_ROOT_NAME));
            }

            // Extra worktree storage bases from Mutator Settings.
            if let Some(common) = &common_git {
                match crate::vm_slots::read_mutator_settings::<WorktreeStorageSettings>(
                    &common.join("seeddesk"),
                ) {
                    Ok(Some((_, settings))) => {
                        for base in settings.worktree_storage_bases {
                            if base.is_absolute() {
                                store_paths.push(base.join(MUTATOR_WORKTREE_STORAGE_ROOT_NAME));
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(error) => errors.push(error),
                }
            }
        }

        // SeedDesk's own folders below the home directory, plus `.cache/seeddesk`.
        for relative in SEEDDESK_OWN_FOLDERS_RELATIVE {
            store_paths.push(home.join(relative));
        }
        store_paths.push(home.join(SEEDDESK_CACHE_RELATIVE));

        // Runtime directories carrying session or SeedDesk sockets.
        for folder in runtime_folders {
            store_paths.push(folder.clone());
        }

        for path in store_paths {
            stores.push(Place::walk(path));
        }

        (
            Self {
                stores,
                checkout: checkout_place,
                common_git,
            },
            errors,
        )
    }

    /// The walked real paths of every store and of the checkout.
    #[must_use]
    pub fn real_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let mut seen = BTreeSet::new();
        for place in self.stores.iter().chain(self.checkout.iter()) {
            if let Some(real) = &place.real {
                if seen.insert(real.clone()) {
                    paths.push(real.clone());
                }
            }
        }
        paths
    }

    /// Judges `walk` against these protected places by device and inode only.
    /// Returns any error encountered when reading recorded storage locations
    /// for the caller to log.
    #[must_use]
    pub fn standing(&self, walk: &LinkWalk) -> (Standing, Option<anyhow::Error>) {
        self.judge(walk, true)
    }

    /// Judges a file saved directly in `folder`, under whatever name: it lies
    /// in a store or in the checkout exactly when `folder` is one or lies in
    /// one. A folder that merely holds one of them is [`Standing::Free`] here,
    /// since the file is written beside it, so this never answers
    /// [`Standing::HoldsStore`]. The checkout's top folder holds a store (its
    /// Git folder) and is the checkout all the same.
    #[must_use]
    pub fn standing_of_file_in(&self, folder: &LinkWalk) -> (Standing, Option<anyhow::Error>) {
        self.judge(folder, false)
    }

    fn judge(&self, walk: &LinkWalk, holding_counts: bool) -> (Standing, Option<anyhow::Error>) {
        let id = (walk.device, walk.inode);

        // 1. Store: the object is a store, or a store is in `walk.above`.
        if let Some(standing) = check_store_hit(&self.stores, id, &walk.above) {
            return (standing, None);
        }

        // 2. HoldsStore: the object is in `passed` of a store or of the checkout.
        if holding_counts {
            if let Some(standing) = check_holds_hit(&self.stores, self.checkout.as_ref(), id) {
                return (standing, None);
            }
        }

        // 3. Checkout: the object is the checkout, or the checkout is in `walk.above`.
        if let Some(checkout) = &self.checkout {
            if checkout.id == Some(id) || checkout.id.is_some_and(|cid| walk.above.contains(&cid)) {
                return (Standing::Checkout, None);
            }
        }

        // 4. Before answering Free, consult recorded storage folders only when
        //    the object is a folder or lies inside a named worktree storage.
        let needs_recorded = self.common_git.is_some()
            && (walk.is_dir()
                || walk.walked.components().any(|component| {
                    component == Component::Normal(OsStr::new(MUTATOR_WORKTREE_STORAGE_ROOT_NAME))
                }));
        if needs_recorded {
            if let Some(common) = &self.common_git {
                let (folders, error) = recorded_storage_folders(common);
                if !folders.is_empty() {
                    let recorded: Vec<Place> = folders.into_iter().map(Place::walk).collect();
                    if let Some(standing) = check_store_hit(&recorded, id, &walk.above) {
                        return (standing, error);
                    }
                    if holding_counts {
                        if let Some(standing) = check_holds_hit(&recorded, None, id) {
                            return (standing, error);
                        }
                    }
                }
                return (Standing::Free, error);
            }
        }

        (Standing::Free, None)
    }
}

fn check_store_hit(stores: &[Place], id: (u64, u64), above: &[(u64, u64)]) -> Option<Standing> {
    for store in stores {
        if store.id == Some(id) || store.id.is_some_and(|sid| above.contains(&sid)) {
            return Some(Standing::Store(store.label.clone()));
        }
    }
    None
}

fn check_holds_hit(stores: &[Place], checkout: Option<&Place>, id: (u64, u64)) -> Option<Standing> {
    for place in stores.iter().chain(checkout) {
        if place.passed.contains(&id) {
            return Some(Standing::HoldsStore(place.label.clone()));
        }
    }
    None
}

/// Reads chat location records and the Merge Manager's storage record below
/// `<common>/seeddesk/` and returns the existing storage folders they name.
///
/// Unreadable or malformed records are aggregated into one error carrying their
/// count while every readable record stays in force.
#[must_use]
pub fn recorded_storage_folders(common: &Path) -> (BTreeSet<PathBuf>, Option<anyhow::Error>) {
    let mut candidates = BTreeSet::new();
    let mut bad_records: usize = 0;
    let mut first_error: Option<anyhow::Error> = None;
    let mut dir_error: Option<anyhow::Error> = None;

    let mut note_bad = |error: anyhow::Error| {
        bad_records += 1;
        if first_error.is_none() {
            first_error = Some(error);
        }
    };

    let shared = common.join("seeddesk");
    let locations_dir = shared.join(LOCATION_DIRECTORY);
    match fs::read_dir(&locations_dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        note_bad(
                            anyhow!(error).context(format!("list {}", locations_dir.display())),
                        );
                        continue;
                    }
                };
                let name = entry.file_name();
                let bytes = name.as_encoded_bytes();
                if bytes.starts_with(b".") || !bytes.ends_with(b".json") {
                    continue;
                }
                let path = entry.path();
                match crate::vm_slots::read_owned_regular_file(
                    &path,
                    "chat storage record",
                    MAX_LOCATION_RECORD_BYTES,
                ) {
                    Ok(Some(content)) => {
                        match serde_json::from_slice::<ChatLocationRecord>(&content) {
                            Ok(record) => match storage_root_from_recorded(&record.worktree) {
                                Some(folder) => {
                                    candidates.insert(folder);
                                }
                                None => note_bad(anyhow!(
                                    "chat storage record {} names an invalid worktree path",
                                    path.display()
                                )),
                            },
                            Err(error) => {
                                note_bad(anyhow!(error).context(format!(
                                    "parse chat storage record {}",
                                    path.display()
                                )))
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(error) => note_bad(error),
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            dir_error = Some(
                anyhow!(error).context(format!("read chat locations {}", locations_dir.display())),
            );
        }
    }

    let integration_record = shared
        .join("merge-manager")
        .join("integration-storage.json");
    match crate::vm_slots::read_owned_regular_file(
        &integration_record,
        "Merge Manager storage record",
        MAX_LOCATION_RECORD_BYTES,
    ) {
        Ok(Some(content)) => match serde_json::from_slice::<IntegrationLocationRecord>(&content) {
            Ok(record) => match storage_root_from_recorded(&record.destination) {
                Some(folder) => {
                    candidates.insert(folder);
                }
                None => note_bad(anyhow!(
                    "Merge Manager storage record {} names an invalid destination path",
                    integration_record.display()
                )),
            },
            Err(error) => note_bad(anyhow!(error).context(format!(
                "parse Merge Manager storage record {}",
                integration_record.display()
            ))),
        },
        Ok(None) => {}
        Err(error) => note_bad(error),
    }

    // Drop folders that no longer exist: SeedDesk never recreates them without
    // its marker, and checking once per unique candidate keeps the stat cost
    // bounded by the number of distinct storage folders.
    let existing = candidates
        .into_iter()
        .filter(|folder| fs::metadata(folder).is_ok())
        .collect();

    let error = if bad_records > 0 {
        let first = first_error.expect("recorded at least one bad record");
        Some(anyhow!(
            "could not read {bad_records} storage location record(s): {first:#}"
        ))
    } else {
        dir_error
    };
    (existing, error)
}

fn storage_root_from_recorded(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    if let Some(root) = path.ancestors().find(|ancestor| {
        ancestor.file_name() == Some(OsStr::new(MUTATOR_WORKTREE_STORAGE_ROOT_NAME))
    }) {
        return Some(root.to_path_buf());
    }
    path.parent().map(Path::to_path_buf)
}

fn read_bounded_regular_file(path: &Path, label: &str, max_bytes: u64) -> Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("open {label} {}", path.display()))
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    if !metadata.is_file() {
        bail!("{label} {} must be a regular file", path.display());
    }
    if metadata.len() > max_bytes {
        bail!(
            "{label} {} is larger than {max_bytes} bytes",
            path.display()
        );
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {label} {}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        bail!(
            "{label} {} grew beyond {max_bytes} bytes while being read",
            path.display()
        );
    }
    Ok(Some(bytes))
}

fn parse_gitdir_file(dot_git: &Path, real_checkout: &Path) -> Result<PathBuf> {
    let bytes = read_bounded_regular_file(dot_git, "Git pointer file", MAX_GIT_POINTER_BYTES)?
        .with_context(|| format!("missing Git pointer file {}", dot_git.display()))?;
    let first_line = bytes
        .split(|&b| b == b'\n')
        .next()
        .unwrap_or(&bytes)
        .strip_suffix(b"\r")
        .unwrap_or_else(|| bytes.split(|&b| b == b'\n').next().unwrap_or(&bytes));
    let raw = first_line
        .strip_prefix(b"gitdir:")
        .with_context(|| format!("{} does not begin with gitdir:", dot_git.display()))?;
    let raw = trim_ascii_start(raw);
    if raw.is_empty() {
        bail!("{} names an empty gitdir", dot_git.display());
    }
    let target = PathBuf::from(OsString::from_vec(raw.to_vec()));
    Ok(resolve_against_real(real_checkout, &target))
}

fn read_commondir_file(commondir_file: &Path, real_gitdir: &Path) -> Result<Option<PathBuf>> {
    let Some(bytes) =
        read_bounded_regular_file(commondir_file, "Git commondir file", MAX_GIT_POINTER_BYTES)?
    else {
        return Ok(None);
    };
    let line = bytes
        .split(|&b| b == b'\n')
        .next()
        .unwrap_or(&bytes)
        .strip_suffix(b"\r")
        .unwrap_or_else(|| bytes.split(|&b| b == b'\n').next().unwrap_or(&bytes));
    let line = trim_ascii_whitespace(line);
    if line.is_empty() {
        bail!("{} is empty", commondir_file.display());
    }
    let target = PathBuf::from(OsString::from_vec(line.to_vec()));
    Ok(Some(resolve_against_real(real_gitdir, &target)))
}

fn trim_ascii_start(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let mut bytes = trim_ascii_start(bytes);
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Resolves `target` relative to `base` (which is already a walked real path),
/// applying leading and internal `..` components without passing `..` into
/// `link_free::walk_links_recording`.
fn resolve_against_real(base: &Path, target: &Path) -> PathBuf {
    let mut resolved = if target.is_absolute() {
        PathBuf::from("/")
    } else {
        base.to_path_buf()
    };
    for component in target.components() {
        match component {
            Component::RootDir => resolved = PathBuf::from("/"),
            Component::CurDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => resolved.push(part),
        }
    }
    resolved
}

#[cfg(test)]
#[path = "protected_places_tests.rs"]
mod tests;

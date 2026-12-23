//! Installed theme data and scoped previews. Reading is explicit; drawing
//! resolves only from an already adopted, immutable catalogue.
use super::{readability, Theme};
use crate::appearance::Accent;
use serde::{Deserialize, Serialize};
use std::os::fd::AsFd as _;
use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs::File,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const CATALOGUE_SCHEMA: u32 = 1;
pub const MAX_REFERENCE_BYTES: usize = 192;
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_THEME_BYTES: usize = 512 * 1024;
pub const MAX_CATALOGUE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_THEMES: usize = 128;

pub fn catalogue_path(home: &Path) -> PathBuf {
    home.join(".local/share/seeddesk/asset-themes/catalog.json")
}
pub fn preview_path(home: &Path) -> PathBuf {
    home.join(".local/share/seeddesk/asset-themes/preview.json")
}
pub const BUNDLE_MANIFEST_FILE: &str = "theme.json";
pub fn bundles_root(home: &Path) -> PathBuf {
    home.join(".local/share/seeddesk/asset-themes/bundles")
}
pub fn preview_bundles_root(home: &Path) -> PathBuf {
    home.join(".local/share/seeddesk/asset-themes/preview-bundles")
}
pub fn bundle_dir(home: &Path, repository: &str, id: &str, commit: &str) -> PathBuf {
    bundles_root(home).join(repository).join(id).join(commit)
}
pub fn preview_bundle_dir(home: &Path, repository: &str, id: &str, commit: &str) -> PathBuf {
    preview_bundles_root(home)
        .join(repository)
        .join(id)
        .join(commit)
}
/// Path to the user's asset-repository list; themes from unlisted repos or external repos without
/// an approved commit are withheld even if still in the catalogue.
pub fn repository_list_path(home: &Path) -> PathBuf {
    home.join(".config/seeddesk/app-repositories.json")
}

/// The largest list of asset repositories read, as its owner bounds it.
const MAX_REPOSITORY_LIST_BYTES: u64 = 256 * 1024;

/// Returns None on read/parse error (withholds nothing); kept standalone to avoid depending on
/// seeddesk-asset-repositories.
fn read_listed_repositories(path: &Path) -> Option<BTreeSet<String>> {
    #[derive(Deserialize)]
    struct Schema {
        schema: u32,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Document<E> {
        #[allow(dead_code)]
        schema: u32,
        repositories: Vec<E>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyEntry {
        name: String,
        #[allow(dead_code)]
        url: serde::de::IgnoredAny,
        #[allow(dead_code)]
        #[serde(default)]
        branch: Option<serde::de::IgnoredAny>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Trust {
        External,
        CoDev,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        name: String,
        #[allow(dead_code)]
        url: serde::de::IgnoredAny,
        #[allow(dead_code)]
        #[serde(default)]
        branch: Option<serde::de::IgnoredAny>,
        trust: Trust,
        /// Parsed as Value so a malformed commit disapproves only that entry instead of failing the
        /// whole list open.
        #[serde(default)]
        approved_commit: Option<serde_json::Value>,
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(BTreeSet::new()),
        Err(_) => return None,
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_REPOSITORY_LIST_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_REPOSITORY_LIST_BYTES {
        return None;
    }
    let names: Vec<String> = match serde_json::from_slice::<Schema>(&bytes).ok()?.schema {
        1 => serde_json::from_slice::<Document<LegacyEntry>>(&bytes)
            .ok()?
            .repositories
            .into_iter()
            .map(|entry| entry.name)
            .collect(),
        2 => serde_json::from_slice::<Document<Entry>>(&bytes)
            .ok()?
            .repositories
            .into_iter()
            .filter(|entry| match entry.trust {
                Trust::CoDev => true,
                Trust::External => entry
                    .approved_commit
                    .as_ref()
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(names_a_commit),
            })
            .map(|entry| entry.name)
            .collect(),
        _ => return None,
    };
    Some(names.into_iter().collect())
}

/// Returns whether `repository` is explicitly configured as a co-developed
/// repository in `~/.config/seeddesk/app-repositories.json`. Fails closed to
/// `false` (external/untrusted) whenever the file is missing, unreadable,
/// malformed, or does not list `repository` as `co_dev`.
pub(super) fn is_co_dev_repository(home: &Path, repository: &str) -> bool {
    #[derive(Deserialize)]
    struct Schema {
        schema: u32,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Document<E> {
        #[allow(dead_code)]
        schema: u32,
        repositories: Vec<E>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyEntry {
        name: String,
        #[allow(dead_code)]
        url: serde::de::IgnoredAny,
        #[allow(dead_code)]
        #[serde(default)]
        branch: Option<serde::de::IgnoredAny>,
    }
    #[derive(Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    enum Trust {
        External,
        CoDev,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        name: String,
        #[allow(dead_code)]
        url: serde::de::IgnoredAny,
        #[allow(dead_code)]
        #[serde(default)]
        branch: Option<serde::de::IgnoredAny>,
        trust: Trust,
        #[allow(dead_code)]
        #[serde(default)]
        approved_commit: Option<serde::de::IgnoredAny>,
    }
    let path = repository_list_path(home);
    let Ok(file) = File::open(path) else {
        return false;
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    let mut bytes = Vec::new();
    if file
        .take(MAX_REPOSITORY_LIST_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_REPOSITORY_LIST_BYTES
    {
        return false;
    }
    let Ok(schema) = serde_json::from_slice::<Schema>(&bytes) else {
        return false;
    };
    match schema.schema {
        1 => serde_json::from_slice::<Document<LegacyEntry>>(&bytes).is_ok_and(|doc| {
            doc.repositories
                .iter()
                .any(|entry| entry.name == repository)
        }),
        2 => serde_json::from_slice::<Document<Entry>>(&bytes).is_ok_and(|doc| {
            doc.repositories
                .iter()
                .any(|entry| entry.name == repository && entry.trust == Trust::CoDev)
        }),
        _ => false,
    }
}

/// Whether `commit` is a commit's full name, 40 or 64 lowercase hexadecimal
/// digits, as the list's owner writes an approved commit.
pub(super) fn names_a_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn repository_name(name: &str) -> bool {
    name.len() <= 64
        && name != "seeddesk"
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
        })
}
pub fn reference(repository: &str, id: &str) -> Result<String, String> {
    if !repository_name(repository) || !super::is_file_name(id) {
        return Err("The repository theme needs a valid repository and local theme name.".into());
    }
    Ok(format!("repository:{repository}:{id}"))
}
pub fn split_reference(reference: &str) -> Option<(&str, &str)> {
    if reference.len() > MAX_REFERENCE_BYTES {
        return None;
    }
    let (repository, id) = reference.strip_prefix("repository:")?.split_once(':')?;
    (repository_name(repository) && super::is_file_name(id)).then_some((repository, id))
}

/// Refuses a repository theme whose bundle claims a WebAssembly module built
/// into SeedDesk: only SeedDesk's own themes may say that.
fn refuse_built_in_wasm(theme: &Theme) -> Result<(), String> {
    theme.bundle.as_ref().map_or(Ok(()), |bundle| {
        bundle
            .validate_for_repository()
            .map_err(|reason| format!("The theme {:?} cannot be drawn: {reason}", theme.name))
    })
}

/// The one source validator used by installation and authoring tools.
pub fn validate_theme(id: &str, written: &str) -> Result<Theme, String> {
    if written.len() > MAX_THEME_BYTES {
        return Err("The theme file is too large.".into());
    }
    if !super::is_file_name(id) {
        return Err("The theme package name is invalid.".into());
    }
    let theme = Theme::parse(written)?;
    if theme.name != id {
        return Err("The theme file name must match its package name.".into());
    }
    refuse_built_in_wasm(&theme)?;
    let resolved = theme.clone().resolved(Accent::ORIGINAL);
    let mut problems = readability::unmeasurable(&resolved);
    problems.extend(readability::high_contrast_problems(&resolved));
    if !problems.is_empty() {
        return Err(format!(
            "The theme cannot be read clearly:\n{}",
            problems.into_iter().take(16).collect::<Vec<_>>().join("\n")
        ));
    }
    Ok(theme)
}

/// What the package asked for, tied to the exact source bytes from which
/// the installer read the theme. A catalogue never supplies a decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestedAccess {
    pub source_sha256: String,
    pub run_module: bool,
    pub draw_overlay: bool,
    pub read_screen: bool,
    pub read_pointer: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub react_to_windows: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deform_windows: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub link_controls: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryTheme {
    pub repository: String,
    pub id: String,
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestedAccess>,
    pub theme: Theme,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryThemes {
    pub schema: u32,
    #[serde(deserialize_with = "bounded_list")]
    pub themes: Vec<RepositoryTheme>,
}
impl Default for RepositoryThemes {
    fn default() -> Self {
        Self {
            schema: CATALOGUE_SCHEMA,
            themes: Vec::new(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemePreview {
    pub schema: u32,
    pub owner: String,
    #[serde(deserialize_with = "bounded_list")]
    pub themes: Vec<RepositoryTheme>,
    #[serde(deserialize_with = "bounded_list")]
    pub removed: Vec<String>,
}

fn bounded_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct List<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for List<T> {
        type Value = Vec<T>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "at most {MAX_THEMES} theme entries")
        }
        fn visit_seq<S: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: S,
        ) -> Result<Self::Value, S::Error> {
            let mut entries = Vec::new();
            for _ in 0..MAX_THEMES {
                match sequence.next_element()? {
                    Some(entry) => entries.push(entry),
                    None => return Ok(entries),
                }
            }
            if sequence.next_element::<serde::de::IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::custom(
                    "The theme catalogue holds too many entries.",
                ));
            }
            Ok(entries)
        }
    }
    deserializer.deserialize_seq(List(std::marker::PhantomData))
}

fn hex_id(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn validate_entries(schema: u32, themes: &[RepositoryTheme]) -> Result<BTreeSet<String>, String> {
    let seen = validate_entry_structure(schema, themes)?;
    for entry in themes {
        entry.theme.validate_drawable()?;
    }
    Ok(seen)
}
fn validate_entry_structure(
    schema: u32,
    themes: &[RepositoryTheme],
) -> Result<BTreeSet<String>, String> {
    if schema != CATALOGUE_SCHEMA {
        return Err("The theme catalogue was written for another SeedDesk version.".into());
    }
    if themes.len() > MAX_THEMES {
        return Err("The theme catalogue holds too many themes.".into());
    }
    let mut seen = BTreeSet::new();
    for entry in themes {
        let name = reference(&entry.repository, &entry.id)?;
        if !seen.insert(name) {
            return Err("The theme catalogue repeats a theme.".into());
        }
        if !hex_id(&entry.commit, 40) {
            return Err("The theme catalogue has an invalid source commit.".into());
        }
        if let Some(request) = &entry.request {
            if !hex_id(&request.source_sha256, 64)
                || !(request.run_module
                    || request.draw_overlay
                    || request.read_screen
                    || request.read_pointer
                    || request.react_to_windows
                    || request.deform_windows
                    || request.link_controls)
            {
                return Err("The theme catalogue has an invalid permission request.".into());
            }
        }
        if entry.theme.name != entry.id || !super::is_file_name(&entry.theme.name) {
            return Err("An installed theme needs its package's local name.".into());
        }
        entry.theme.validate_structure()?;
        refuse_built_in_wasm(&entry.theme)?;
        if entry.theme.label.len() > 256 {
            return Err("The theme label is too long.".into());
        }
    }
    Ok(seen)
}
fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, String> {
    if bytes.len() > MAX_CATALOGUE_BYTES {
        return Err("The theme catalogue is too large.".into());
    }
    serde_json::from_slice(bytes)
        .map_err(|error| format!("The theme catalogue could not be read: {error}"))
}
fn encode(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut writer = BoundedWriter(Vec::new());
    serde_json::to_writer(&mut writer, value)
        .map_err(|error| format!("The theme catalogue could not be written: {error}"))?;
    Ok(writer.0)
}
struct BoundedWriter(Vec<u8>);
impl std::io::Write for BoundedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_CATALOGUE_BYTES.saturating_sub(self.0.len()) {
            return Err(std::io::Error::other("The theme catalogue is too large."));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl RepositoryThemes {
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let catalogue: Self = decode(bytes)?;
        validate_entries(catalogue.schema, &catalogue.themes)?;
        Ok(catalogue)
    }
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        validate_entries(self.schema, &self.themes)?;
        encode(self)
    }
}

impl ThemePreview {
    fn validate(&self) -> Result<(), String> {
        let mut seen = validate_entries(self.schema, &self.themes)?;
        if !hex_id(&self.owner, 32) {
            return Err("The theme preview has no valid owner.".into());
        }
        if self.removed.len() > MAX_THEMES {
            return Err("The theme preview removes too many themes.".into());
        }
        for name in &self.removed {
            if split_reference(name).is_none() || !seen.insert(name.clone()) {
                return Err(
                    "The theme preview repeats or removes an invalid theme reference.".into(),
                );
            }
        }
        Ok(())
    }
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let preview: Self = decode(bytes)?;
        preview.validate()?;
        Ok(preview)
    }
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        self.validate()?;
        encode(self)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AvailableTheme {
    pub reference: String,
    pub repository: Option<String>,
    /// Exact 40-lowercase-hex commit for an asset-repository theme (`None` for built-ins).
    pub commit: Option<String>,
    /// Owner of the active preview, even if it happens to use the same
    /// repository commit and source bytes as another preview.
    pub preview_owner: Option<String>,
    pub request: Option<RequestedAccess>,
    pub theme: Arc<Theme>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct AvailableThemes {
    pub themes: Vec<AvailableTheme>,
}
impl Default for AvailableThemes {
    fn default() -> Self {
        Self::of(&RepositoryThemes::default(), None)
    }
}
impl AvailableThemes {
    /// Compose validated installed entries with a scoped overlay. Built-ins
    /// always stand first, including the immutable Original fallback.
    pub fn of(installed: &RepositoryThemes, preview: Option<&ThemePreview>) -> Self {
        let mut themes: Vec<AvailableTheme> = super::carried()
            .iter()
            .filter_map(|carried| {
                Some(AvailableTheme {
                    reference: carried.name.into(),
                    repository: None,
                    commit: None,
                    preview_owner: None,
                    request: None,
                    theme: Arc::new(super::named(carried.name)?),
                })
            })
            .collect();
        let mut external = std::collections::BTreeMap::new();
        for (entry, owner) in
            installed
                .themes
                .iter()
                .map(|entry| (entry, None))
                .chain(preview.into_iter().flat_map(|preview| {
                    preview
                        .themes
                        .iter()
                        .map(move |entry| (entry, Some(&preview.owner)))
                }))
        {
            if let Ok(reference) = reference(&entry.repository, &entry.id) {
                let mut theme = entry.theme.clone();
                theme.name.clone_from(&reference);
                external.insert(
                    reference.clone(),
                    AvailableTheme {
                        reference,
                        repository: Some(entry.repository.clone()),
                        commit: Some(entry.commit.clone()),
                        preview_owner: owner.cloned(),
                        request: entry.request.clone(),
                        theme: Arc::new(theme),
                    },
                );
            }
        }
        if let Some(preview) = preview {
            for name in &preview.removed {
                external.remove(name);
            }
        }
        themes.extend(external.into_values());
        Self { themes }
    }
    pub fn find(&self, reference: &str) -> Option<&AvailableTheme> {
        self.themes
            .iter()
            .find(|entry| entry.reference == reference)
    }
    pub fn resolve(&self, reference: &str) -> Option<Theme> {
        self.find(reference).map(|entry| (*entry.theme).clone())
    }
    pub fn contains(&self, reference: &str) -> bool {
        self.themes.iter().any(|entry| entry.reference == reference)
    }
}
thread_local! {
    static AVAILABLE: RefCell<Arc<AvailableThemes>> = RefCell::new(Arc::new(AvailableThemes::default()));
    static BUNDLE_HOME: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Process-wide session home adopted by desktop generations (which the broker
/// launches with `env_clear` and no `HOME` environment variable), so every
/// thread in the desktop process resolves materialized Asset Repository theme
/// bundles without relying on `$HOME`.
static SESSION_BUNDLE_HOME: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

pub fn available() -> Arc<AvailableThemes> {
    AVAILABLE.with(|held| Arc::clone(&held.borrow()))
}
pub fn adopt_available(snapshot: Arc<AvailableThemes>) {
    AVAILABLE.with(|held| *held.borrow_mut() = snapshot);
    super::recheck();
}

/// Adopts the session's home directory process-wide for materialized Asset
/// Repository theme bundle lookups across every thread (used by processes
/// launched with an empty environment, such as desktop generations).
pub fn adopt_session_home(home: &Path) {
    let mut slot = SESSION_BUNDLE_HOME
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = Some(home.to_path_buf());
    drop(slot);
    super::recheck();
}

fn adopted_bundle_home() -> Option<PathBuf> {
    BUNDLE_HOME.with(|held| held.borrow().clone()).or_else(|| {
        SESSION_BUNDLE_HOME
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    })
}

/// Home directory used by this thread when resolving materialized Asset
/// Repository theme bundles: thread-local override ([`adopt_bundle_home`]),
/// then process-wide session home ([`adopt_session_home`]), falling back to
/// the `HOME` environment variable for standalone apps and CLI tools.
#[must_use]
pub fn bundle_home() -> Option<PathBuf> {
    adopted_bundle_home().or_else(|| std::env::var_os("HOME").map(PathBuf::from))
}

#[cfg(test)]
pub(crate) fn bundle_home_without_env() -> Option<PathBuf> {
    adopted_bundle_home()
}

#[cfg(test)]
pub(crate) fn swap_session_home_for_test(home: Option<PathBuf>) -> Option<PathBuf> {
    let mut slot = SESSION_BUNDLE_HOME
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = std::mem::replace(&mut *slot, home);
    drop(slot);
    super::recheck();
    previous
}

/// Overrides the bundle lookup home directory for this thread (or clears the
/// override when `None`), invalidating cached theme/bundle resolutions.
pub fn adopt_bundle_home(home: Option<PathBuf>) {
    BUNDLE_HOME.with(|held| *held.borrow_mut() = home);
    super::recheck();
}

/// Resolves an installed or previewed repository theme entry from this
/// thread's adopted [`available`] catalogue first, falling back to a
/// stamp-checked [`CatalogueCache`] under `home` for processes (such as
/// standalone apps, portal service, or Stopwatch workers) that do not drive
/// their own catalogue loop.
pub(crate) fn resolve_entry_with_home(
    reference: &str,
    home: Option<&Path>,
) -> Option<AvailableTheme> {
    if let Some(entry) = available().find(reference) {
        return Some(entry.clone());
    }
    let home = home?;
    static FALLBACK_CACHE: std::sync::Mutex<Option<CatalogueCache>> = std::sync::Mutex::new(None);
    let mut held = FALLBACK_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cache = match &mut *held {
        Some(cache) if cache.home == home => cache,
        slot => slot.insert(CatalogueCache::new(home.to_path_buf())),
    };
    let _ = cache.refresh();
    cache.snapshot().find(reference).cloned()
}

type Stamp = Option<(u64, u64, u64, i64, i64, i64, i64)>;
fn stamp(path: &Path) -> Result<Stamp, String> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() => Ok(Some((
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        ))),
        Ok(_) => Err("The theme catalogue is not a regular file.".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("The theme catalogue could not be inspected: {e}")),
    }
}
fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    let file =
        File::open(path).map_err(|e| format!("The theme catalogue could not be opened: {e}"))?;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= MAX_CATALOGUE_BYTES as u64)
    {
        return Err("The theme catalogue is too large or is not a regular file.".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_CATALOGUE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("The theme catalogue could not be read: {e}"))?;
    if bytes.len() > MAX_CATALOGUE_BYTES {
        return Err("The theme catalogue is too large.".into());
    }
    Ok(bytes)
}

/// Refresh outside drawing and hit testing. Malformed replacements retain the
/// last valid document; disappearance clears only that document.
pub struct CatalogueCache {
    home: PathBuf,
    installed_stamp: Option<Stamp>,
    preview_stamp: Option<Stamp>,
    listing_stamp: Option<Result<Stamp, String>>,
    /// The repositories the person lists, or `None` while that is unknown.
    listing: Option<BTreeSet<String>>,
    installed_error: Option<String>,
    preview_error: Option<String>,
    carried: usize,
    #[cfg(test)]
    work: (u64, u64),
    installed: RepositoryThemes,
    preview: Option<ThemePreview>,
    snapshot: Arc<AvailableThemes>,
    error: Option<String>,
}
impl CatalogueCache {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            installed_stamp: None,
            preview_stamp: None,
            listing_stamp: None,
            listing: None,
            installed_error: None,
            preview_error: None,
            carried: super::carried().as_ptr() as usize,
            #[cfg(test)]
            work: (0, 0),
            installed: RepositoryThemes::default(),
            preview: None,
            snapshot: Arc::new(AvailableThemes::default()),
            error: None,
        }
    }
    pub fn refresh(&mut self) -> bool {
        let mut parses = 0_u64;
        let installed = refresh_document(
            &catalogue_path(&self.home),
            &mut self.installed_stamp,
            &mut self.installed,
            &mut self.installed_error,
            |bytes| {
                parses += 1;
                RepositoryThemes::read(bytes)
            },
        );
        let preview = refresh_document(
            &preview_path(&self.home),
            &mut self.preview_stamp,
            &mut self.preview,
            &mut self.preview_error,
            |bytes| {
                parses += 1;
                ThemePreview::read(bytes).map(Some)
            },
        );
        let listing = self.refresh_listing();
        let carried = super::carried().as_ptr() as usize;
        let changed = installed.as_ref().is_ok_and(|changed| *changed)
            || preview.as_ref().is_ok_and(|changed| *changed)
            || self.error.is_some() != (installed.is_err() || preview.is_err())
            || listing
            || self.carried != carried;
        self.error = installed.err().or_else(|| preview.err());
        #[cfg(test)]
        {
            self.work.0 += parses;
        }
        if !changed {
            return false;
        }
        self.carried = carried;
        #[cfg(test)]
        {
            self.work.1 += 1;
        }
        let mut next = AvailableThemes::of(&self.offered(), self.preview.as_ref());
        // Strip permission requests whenever any source fails to read, even if cached theme colours
        // survive.
        if self.error.is_some() || self.listing.is_none() {
            for entry in &mut next.themes {
                entry.request = None;
            }
        }
        if *self.snapshot == next {
            return false;
        }
        self.snapshot = Arc::new(next);
        true
    }
    pub fn snapshot(&self) -> Arc<AvailableThemes> {
        Arc::clone(&self.snapshot)
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    /// Every installed theme as the catalogue holds it, those of a
    /// repository no longer listed included, which [`Self::snapshot`] leaves
    /// out.
    pub fn installed(&self) -> &RepositoryThemes {
        &self.installed
    }
    fn offered(&self) -> std::borrow::Cow<'_, RepositoryThemes> {
        let Some(listed) = &self.listing else {
            return std::borrow::Cow::Borrowed(&self.installed);
        };
        if self
            .installed
            .themes
            .iter()
            .all(|entry| listed.contains(&entry.repository))
        {
            return std::borrow::Cow::Borrowed(&self.installed);
        }
        let mut offered = self.installed.clone();
        offered
            .themes
            .retain(|entry| listed.contains(&entry.repository));
        std::borrow::Cow::Owned(offered)
    }
    /// Reads the list of asset repositories again when it changed, and
    /// answers whether what it names did.
    fn refresh_listing(&mut self) -> bool {
        let path = repository_list_path(&self.home);
        let next = stamp(&path);
        if self.listing_stamp.as_ref() == Some(&next) {
            return false;
        }
        let listing = match &next {
            Ok(_) => read_listed_repositories(&path),
            Err(_) => None,
        };
        self.listing_stamp = Some(next);
        if self.listing == listing {
            return false;
        }
        self.listing = listing;
        true
    }
}

fn refresh_document<T: Default + PartialEq>(
    path: &Path,
    previous_stamp: &mut Option<Stamp>,
    held: &mut T,
    error: &mut Option<String>,
    parse: impl FnOnce(&[u8]) -> Result<T, String>,
) -> Result<bool, String> {
    let next = stamp(path)?;
    let mut changed = false;
    if previous_stamp.as_ref() != Some(&next) {
        let result = if next.is_some() {
            parse(&read_file(path)?)
        } else {
            Ok(T::default())
        };
        *previous_stamp = Some(next);
        match result {
            Ok(value) => {
                changed = *held != value;
                *held = value;
                *error = None;
            }
            Err(reason) => *error = Some(reason),
        }
    }
    error.clone().map_or(Ok(changed), Err)
}

/// A background watcher delivering whole snapshots at event boundaries.
/// Its bounded mailbox keeps the newest pending update when a window is busy.
pub struct CatalogueClient {
    updates: std::sync::mpsc::Receiver<(Arc<AvailableThemes>, Option<String>)>,
    control: Arc<(std::sync::Mutex<Control>, std::sync::Condvar)>,
    /// Ends the reader's wait for the catalogue's files when the owner asks
    /// something of it ([`Control`]).
    asked: Arc<seeddesk_wait::Wake>,
    worker: Option<std::thread::JoinHandle<()>>,
    snapshot: Arc<AvailableThemes>,
    error: Option<String>,
}

/// What the owner asks of the reader thread. Both requests share the one
/// condition variable, so neither notification can be lost while it waits.
#[derive(Default)]
struct Control {
    stop: bool,
    active: bool,
}
impl Control {
    fn activate(&mut self) -> bool {
        !std::mem::replace(&mut self.active, true)
    }
    fn keep_waiting(&self, seen_active: bool) -> bool {
        !self.stop && self.active == seen_active
    }
}

#[derive(Default)]
struct Publication {
    last: Option<Arc<AvailableThemes>>,
}
impl Publication {
    fn update(
        &mut self,
        snapshot: &Arc<AvailableThemes>,
        update: &mut impl FnMut(Arc<AvailableThemes>) -> Result<(), String>,
    ) -> Result<(), String> {
        if self
            .last
            .as_ref()
            .is_some_and(|previous| Arc::ptr_eq(previous, snapshot))
        {
            return Ok(());
        }
        update(Arc::clone(snapshot))?;
        self.last = Some(Arc::clone(snapshot));
        Ok(())
    }
    /// Skip memoizing while inactive so the first active pass always publishes.
    fn observe(
        &mut self,
        active: bool,
        snapshot: &Arc<AvailableThemes>,
        update: &mut impl FnMut(Arc<AvailableThemes>) -> Result<(), String>,
    ) -> Option<String> {
        if !active {
            return None;
        }
        self.update(snapshot, update).err()
    }
}
struct BoundRef<'a>(&'a dyn seeddesk_wait::Bound);
impl seeddesk_wait::Bound for BoundRef<'_> {
    fn remaining(&self) -> Option<std::time::Duration> {
        self.0.remaining()
    }
}

impl CatalogueClient {
    pub fn new(home: PathBuf) -> Result<Self, String> {
        Self::new_with_update(home, |_| Ok(()))
    }
    /// Watch the theme catalogue under `home` and call `notify` whenever a
    /// newer snapshot or error is queued for [`Self::poll`].
    pub fn notifying(home: PathBuf, notify: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
        Self::start(home, true, |_| Ok(()), notify)
    }
    /// Run publication on the reader thread after adopting new data. A
    /// failed callback is retried on later observations even when files
    /// stay unchanged, so a contended writer cannot lose an update.
    pub fn new_with_update(
        home: PathBuf,
        update: impl FnMut(Arc<AvailableThemes>) -> Result<(), String> + Send + 'static,
    ) -> Result<Self, String> {
        Self::start(home, true, update, Arc::new(|| {}))
    }
    /// Like [`Self::new_with_update`], but the reader only observes and
    /// delivers snapshots until [`Self::activate_updates`]; it calls
    /// `update` for the first time on the pass that notices activation.
    pub fn new_with_inactive_update(
        home: PathBuf,
        update: impl FnMut(Arc<AvailableThemes>) -> Result<(), String> + Send + 'static,
    ) -> Result<Self, String> {
        Self::start(home, false, update, Arc::new(|| {}))
    }
    /// Let the reader publish, waking it at once. Calls after the first,
    /// and calls on an active client, change nothing.
    pub fn activate_updates(&self) {
        let (lock, wake) = &*self.control;
        if lock.lock().is_ok_and(|mut control| control.activate()) {
            wake.notify_all();
            let _ = self.asked.wake();
        }
    }
    fn start(
        home: PathBuf,
        active: bool,
        mut update: impl FnMut(Arc<AvailableThemes>) -> Result<(), String> + Send + 'static,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        let mut cache = CatalogueCache::new(home);
        cache.refresh();
        let snapshot = cache.snapshot();
        let error = cache.error().map(str::to_owned);
        let (sender, updates) = std::sync::mpsc::sync_channel(1);
        let control = Arc::new((
            std::sync::Mutex::new(Control {
                stop: false,
                active,
            }),
            std::sync::Condvar::new(),
        ));
        let controlled = Arc::clone(&control);
        let asked =
            Arc::new(seeddesk_wait::Wake::new().map_err(|error| {
                format!("Theme catalogue updates could not be started: {error}")
            })?);
        let heard = Arc::clone(&asked);
        // Watches the catalogue, preview, and repository-list files across replacements; falls back
        // to polling only when file watching is unavailable.
        let mut changes = seeddesk_wait::Paths::new([
            catalogue_path(&cache.home),
            preview_path(&cache.home),
            repository_list_path(&cache.home),
        ])
        .ok();
        let initial_error = error.clone();
        let worker = std::thread::Builder::new()
            .name("theme-catalogue-reader".into())
            .spawn(move || {
                let mut delivered = (cache.snapshot(), initial_error);
                let mut published = Publication::default();
                let mut active = active;
                loop {
                    cache.refresh();
                    let snapshot = cache.snapshot();
                    let publication_error = published.observe(active, &snapshot, &mut update);
                    let next = (
                        snapshot,
                        publication_error.or_else(|| cache.error().map(str::to_owned)),
                    );
                    let failing = next.1.is_some();
                    if !Arc::ptr_eq(&next.0, &delivered.0) || next.1 != delivered.1 {
                        match sender.try_send(next.clone()) {
                            Ok(()) => {
                                delivered = next;
                                notify();
                            }
                            Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break,
                        }
                    }
                    let (lock, _) = &*controlled;
                    let Ok(guard) = lock.lock() else {
                        break;
                    };
                    let asked_meanwhile = !guard.keep_waiting(active);
                    drop(guard);
                    if !asked_meanwhile {
                        // Retries failed reads/publications and unfollowed paths on the REFRESH
                        // beat; otherwise waits for file changes or an owner wake.
                        let retry = failing || changes.is_none();
                        let beat = seeddesk_wait::Once::after(super::super::store::REFRESH);
                        let bound: &dyn seeddesk_wait::Bound = if retry {
                            &beat
                        } else {
                            &seeddesk_wait::Forever
                        };
                        let mut inputs = vec![(heard.as_fd(), seeddesk_wait::Interest::Readable)];
                        if let Some(changes) = &changes {
                            inputs.push((changes.as_fd(), seeddesk_wait::Interest::Readable));
                        }
                        if seeddesk_wait::first_ready(&inputs, &BoundRef(bound)).is_err() {
                            break;
                        }
                    }
                    let _ = heard.clear();
                    if changes
                        .as_mut()
                        .is_some_and(|changes| changes.take().is_err())
                    {
                        changes = None;
                    }
                    let Ok(guard) = lock.lock() else {
                        break;
                    };
                    if guard.stop {
                        break;
                    }
                    active = guard.active;
                    drop(guard);
                }
            })
            .map_err(|error| format!("Theme catalogue updates could not be started: {error}"))?;
        Ok(Self {
            updates,
            control,
            asked,
            worker: Some(worker),
            snapshot,
            error,
        })
    }
    pub fn for_session() -> Result<Self, String> {
        Self::new(
            std::env::var_os("HOME")
                .ok_or("SeedDesk did not provide a home directory.")?
                .into(),
        )
    }
    pub fn for_session_notifying(notify: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
        Self::notifying(
            std::env::var_os("HOME")
                .ok_or("SeedDesk did not provide a home directory.")?
                .into(),
            notify,
        )
    }
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((snapshot, error)) = self.updates.try_recv() {
            self.snapshot = snapshot;
            self.error = error;
            changed = true;
        }
        changed
    }
    pub fn snapshot(&self) -> Arc<AvailableThemes> {
        Arc::clone(&self.snapshot)
    }
    pub fn snapshot_ref(&self) -> &AvailableThemes {
        &self.snapshot
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}
impl Drop for CatalogueClient {
    fn drop(&mut self) {
        let (lock, wake) = &*self.control;
        if let Ok(mut control) = lock.lock() {
            control.stop = true;
            wake.notify_all();
        }
        let _ = self.asked.wake();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
#[path = "repository/tests.rs"]
mod tests;

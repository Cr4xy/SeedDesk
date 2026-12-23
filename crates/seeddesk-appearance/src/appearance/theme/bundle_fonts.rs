//! Verified theme bundle font resolution and bounded parsed-face caching.
//! Both built-in packaged themes (`shipped_bundle_file`) and Asset Repository
//! themes (materialized `bundle_dir`/`preview_bundle_dir`) load through the
//! same size, trust-budget, SHA-256, and SFNT parsing checks. Protected
//! surfaces (`TrustedSurface`) never load custom theme fonts.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use seeddesk_text::text_layout::{fonts, FaceId, OwnedFace};

use super::super::{InterfaceFont, MonospaceFont, Snapshot, TrustedSurface, CURRENT};
use super::{
    bundle_assets, read_verified_bundle_file, repository, shipped_bundle_file, with,
    BundleAssetKind, BundleFileSource, Face, FaceRole, Theme, ORIGINAL_NAME,
};

/// Maximum parsed bundled font faces retained in the process-wide LRU cache.
pub const MAX_CACHED_BUNDLE_FONTS: usize = 16;

/// Maximum raw font bytes retained across all cached bundled font faces.
pub const MAX_CACHED_BUNDLE_FONT_BYTES: usize = 32 * 1024 * 1024;

/// Domain-separated cryptographic [`FaceId`] for verified theme-bundled fonts.
/// Derived from `SHA-256("seeddesk-bundle-face-v1:" || bytes || index_le)` with
/// the top byte pinned to [`fonts::BUNDLE_FACE_ID_TAG`] (`0xfe`), which is
/// mathematically disjoint from every built-in face, `LEGACY_BASE`, and
/// `fonts::identity(...)`.
#[must_use]
pub fn bundle_face_id(bytes: &[u8], index: u32) -> FaceId {
    let digest =
        bundle_assets::sha256_chunks(&[b"seeddesk-bundle-face-v1:", bytes, &index.to_le_bytes()]);
    let raw = u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]);
    FaceId(fonts::BUNDLE_FACE_ID_TAG | (raw & !fonts::BUNDLE_FACE_ID_MASK))
}

/// Resolved bundled-font identity across all four roles for one theme
/// (including each asset's SHA-256 and shipped/repository commit source), so
/// font-only theme switches and same-theme font updates are reliably detected.
pub type ThemeBundleFontsKey = [Option<ThemeBundleFont>; 4];

/// Resolves the active bundled-font identity tuple across all four [`FaceRole`]
/// slots for `theme` using `home` for Asset Repository catalogue lookup.
#[must_use]
pub fn theme_bundle_fonts_key(theme: &Theme, home: Option<&Path>) -> ThemeBundleFontsKey {
    [
        ThemeBundleFont::for_theme_with_home(theme, FaceRole::Interface, home),
        ThemeBundleFont::for_theme_with_home(theme, FaceRole::Heading, home),
        ThemeBundleFont::for_theme_with_home(theme, FaceRole::Display, home),
        ThemeBundleFont::for_theme_with_home(theme, FaceRole::Monospace, home),
    ]
}

/// Cache identity combining the closed built-in [`Face`] selection and any
/// active verified bundled font's [`FaceId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FaceKey {
    pub face: Face,
    pub bundle: Option<FaceId>,
}

/// Resolved declarative bundled font for one role of a theme (shipped or Asset
/// Repository). Carries everything callers and background workers need to read,
/// verify, and cache the font without reading thread-local theme state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeBundleFont {
    pub theme_name: String,
    pub role: FaceRole,
    pub asset_id: String,
    pub path: String,
    pub sha256: String,
    pub max_bytes: u64,
    pub source: BundleFileSource,
}

impl ThemeBundleFont {
    /// Resolves the declarative bundle font for `role` on `theme` using this
    /// thread's adopted repository catalogue (`repository::available()`).
    #[must_use]
    pub fn for_theme(theme: &Theme, role: FaceRole) -> Option<Self> {
        Self::for_theme_with_home(theme, role, None)
    }

    /// Resolves the declarative bundle font for `role` on `theme`, falling back
    /// to a stamp-checked catalogue lookup under `home` when this process has
    /// not adopted the repository catalogue directly.
    #[must_use]
    pub fn for_theme_with_home(theme: &Theme, role: FaceRole, home: Option<&Path>) -> Option<Self> {
        if theme.name == ORIGINAL_NAME {
            return None;
        }
        if let Some((repo, id)) = repository::split_reference(&theme.name) {
            let entry = repository::resolve_entry_with_home(&theme.name, home)?;
            let commit = entry.commit.as_deref()?;
            // Published repository themes omit `bundle` for older-build
            // compatibility; fall back to the authoritative catalogue entry's bundle.
            let bundle = theme.bundle.as_ref().or(entry.theme.bundle.as_ref())?;
            let asset = bundle.font_asset(role, theme.typography.faces)?;
            return Some(Self {
                theme_name: theme.name.clone(),
                role,
                asset_id: asset.id.clone(),
                path: asset.path.clone(),
                sha256: asset.sha256.clone(),
                max_bytes: asset.max_bytes,
                source: BundleFileSource::Repository {
                    repository: repo.to_owned(),
                    id: id.to_owned(),
                    commit: commit.to_owned(),
                    preview: entry.preview_owner.is_some(),
                },
            });
        }
        let bundle = theme.bundle.as_ref()?;
        let asset = bundle.font_asset(role, theme.typography.faces)?;
        shipped_bundle_file(&theme.name, &asset.path)?;
        Some(Self {
            theme_name: theme.name.clone(),
            role,
            asset_id: asset.id.clone(),
            path: asset.path.clone(),
            sha256: asset.sha256.clone(),
            max_bytes: asset.max_bytes,
            source: BundleFileSource::Shipped,
        })
    }

    /// Resolves the active bundled font for `role` under `snapshot`, returning
    /// `None` when the person chose an explicit interface/monospace font
    /// override or when the theme declares no bundled font for `role`.
    #[must_use]
    pub fn for_snapshot(snapshot: &Snapshot, role: FaceRole) -> Option<Self> {
        Self::for_snapshot_with_home(snapshot, role, repository::bundle_home().as_deref())
    }

    /// Like [`Self::for_snapshot`], resolving repository themes under `home`.
    #[must_use]
    pub fn for_snapshot_with_home(
        snapshot: &Snapshot,
        role: FaceRole,
        home: Option<&Path>,
    ) -> Option<Self> {
        if overridden_by_user(
            role,
            snapshot.preferences.interface_font,
            snapshot.preferences.monospace_font,
        ) {
            return None;
        }
        let theme = if snapshot.theme.is_none()
            && repository::split_reference(snapshot.preferences.theme.as_str()).is_some()
        {
            repository::resolve_entry_with_home(snapshot.preferences.theme.as_str(), home)
                .map(|entry| (*entry.theme).clone())
                .unwrap_or_else(|| Theme::chosen(&snapshot.preferences, None))
        } else {
            Theme::chosen(&snapshot.preferences, snapshot.theme.as_deref())
        };
        Self::for_theme_with_home(&theme, role, home)
    }

    /// Resolves the active thread's bundled font for `role`, returning `None`
    /// on protected surfaces (`TrustedSurface`), Original, user font overrides,
    /// or themes without a bundled font for `role`.
    #[must_use]
    pub fn current(role: FaceRole) -> Option<Self> {
        if TrustedSurface::active() {
            return None;
        }
        let (interface, monospace) = CURRENT.with(|held| {
            let held = held.borrow();
            (
                held.preferences.interface_font,
                held.preferences.monospace_font,
            )
        });
        if overridden_by_user(role, interface, monospace) {
            return None;
        }
        let home = repository::bundle_home();
        with(|theme| Self::for_theme_with_home(theme, role, home.as_deref()))
    }

    /// Reads and verifies the font bytes from either compiled-in shipped bundle
    /// files or the materialized Asset Repository bundle under `home`,
    /// enforcing relative paths, declared & trust-budget size caps, SHA-256
    /// integrity, and parseable TrueType/OpenType framing.
    pub fn read_bytes(&self, home: Option<&Path>) -> Result<Cow<'static, [u8]>, String> {
        let (bytes, budgets) = read_verified_bundle_file(
            &self.theme_name,
            &self.source,
            &self.path,
            &self.sha256,
            self.max_bytes,
            BundleAssetKind::Font,
            home,
        )?;
        bundle_assets::validate_bundle_font(&bytes, &budgets)
            .map_err(|error| format!("The theme font was refused: {error}"))?;
        Ok(bytes)
    }

    /// Reads and verifies the font bytes using the thread's/session's bundle
    /// home directory.
    pub fn read_bytes_for_session(&self) -> Result<Cow<'static, [u8]>, String> {
        let home = repository::bundle_home();
        self.read_bytes(home.as_deref())
    }

    /// Loads and parses this bundled font face through the process-wide bounded
    /// LRU cache, returning a `Send + Sync + 'static` [`OwnedFace`].
    pub fn load_face(&self, home: Option<&Path>) -> Result<OwnedFace, String> {
        let key = FontCacheKey {
            home: match &self.source {
                BundleFileSource::Shipped => None,
                BundleFileSource::Repository { .. } => home.map(Path::to_path_buf),
            },
            theme_name: self.theme_name.clone(),
            source: self.source.clone(),
            path: self.path.clone(),
            sha256: self.sha256.clone(),
        };
        if let Some(cached) = cache_get(&key) {
            return Ok(cached);
        }
        let bytes = self.read_bytes(home)?;
        let byte_len = bytes.len();
        let id = bundle_face_id(&bytes, 0);
        let face = match bytes {
            Cow::Borrowed(static_bytes) => OwnedFace::from_static_bytes(id, static_bytes, 0)
                .ok_or_else(|| format!("The theme font {:?} could not be parsed.", self.path))?,
            Cow::Owned(owned_bytes) => OwnedFace::new_with_id(id, Arc::from(owned_bytes), 0)
                .ok_or_else(|| format!("The theme font {:?} could not be parsed.", self.path))?,
        };
        cache_insert(key, face.clone(), byte_len);
        Ok(face)
    }
}

const fn overridden_by_user(
    role: FaceRole,
    interface: InterfaceFont,
    monospace: MonospaceFont,
) -> bool {
    match role {
        FaceRole::Monospace => !matches!(monospace, MonospaceFont::Regular),
        FaceRole::Interface | FaceRole::Heading | FaceRole::Display => {
            !matches!(interface, InterfaceFont::Original)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FontCacheKey {
    home: Option<PathBuf>,
    theme_name: String,
    source: BundleFileSource,
    path: String,
    sha256: String,
}

struct CachedFontEntry {
    key: FontCacheKey,
    face: OwnedFace,
    bytes: usize,
}

#[derive(Default)]
struct BundleFontCache {
    entries: VecDeque<CachedFontEntry>,
    total_bytes: usize,
}

impl BundleFontCache {
    fn get(&mut self, key: &FontCacheKey) -> Option<OwnedFace> {
        let position = self.entries.iter().position(|entry| &entry.key == key)?;
        let entry = self.entries.remove(position)?;
        let face = entry.face.clone();
        self.entries.push_back(entry);
        Some(face)
    }

    fn get_by_id(&mut self, id: FaceId) -> Option<OwnedFace> {
        let position = self
            .entries
            .iter()
            .position(|entry| entry.face.id() == id)?;
        let entry = self.entries.remove(position)?;
        let face = entry.face.clone();
        self.entries.push_back(entry);
        Some(face)
    }

    fn insert(&mut self, key: FontCacheKey, face: OwnedFace, bytes: usize) {
        if bytes > MAX_CACHED_BUNDLE_FONT_BYTES {
            return;
        }
        let existing = self.entries.iter().position(|entry| entry.key == key);
        if let Some(old) = existing.and_then(|position| self.entries.remove(position)) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        while self.entries.len() >= MAX_CACHED_BUNDLE_FONTS
            || self.total_bytes.saturating_add(bytes) > MAX_CACHED_BUNDLE_FONT_BYTES
        {
            let Some(evicted) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.push_back(CachedFontEntry { key, face, bytes });
    }
}

static FONT_CACHE: Mutex<BundleFontCache> = Mutex::new(BundleFontCache {
    entries: VecDeque::new(),
    total_bytes: 0,
});

fn cache_get(key: &FontCacheKey) -> Option<OwnedFace> {
    FONT_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(key)
}

fn cache_insert(key: FontCacheKey, face: OwnedFace, bytes: usize) {
    FONT_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, face, bytes);
}

/// Looks up an already-parsed bundled font face in the process-wide bounded
/// cache by its [`FaceId`], so immutable shaped lines continue to rasterize
/// cleanly across theme transitions without unbounded retention. Never returns
/// a bundled face while [`TrustedSurface`] is active.
#[must_use]
pub fn cached_bundle_face_by_id(id: FaceId) -> Option<OwnedFace> {
    if TrustedSurface::active() || !fonts::is_bundle_face_id(id) {
        return None;
    }
    FONT_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_by_id(id)
}

const fn role_index(role: FaceRole) -> usize {
    match role {
        FaceRole::Interface => 0,
        FaceRole::Heading => 1,
        FaceRole::Display => 2,
        FaceRole::Monospace => 3,
    }
}

thread_local! {
    /// Per-thread resolved bundled face per [`FaceRole`], cleared whenever
    /// adopted appearance, repository catalogue, or bundle home changes.
    /// Caching `Some(None)` avoids re-reading missing/damaged files on every draw.
    static ROLE_FACES: RefCell<[Option<Option<OwnedFace>>; 4]> =
        const { RefCell::new([None, None, None, None]) };
}

pub(super) fn recheck() {
    ROLE_FACES.with(|slots| *slots.borrow_mut() = [None, None, None, None]);
}

/// Returns the active theme's verified bundled [`OwnedFace`] for `role`, or
/// `None` on protected surfaces (`TrustedSurface`), Original, explicit user
/// font overrides, missing declarations, or failed verification (so callers
/// fall back cleanly to built-in [`super::Faces`]).
#[must_use]
pub fn current_bundle_face(role: FaceRole) -> Option<OwnedFace> {
    if TrustedSurface::active() {
        return None;
    }
    let idx = role_index(role);
    if let Some(cached) = ROLE_FACES.with(|slots| slots.borrow()[idx].clone()) {
        return cached;
    }
    let home = repository::bundle_home();
    let loaded =
        ThemeBundleFont::current(role).and_then(|font| font.load_face(home.as_deref()).ok());
    ROLE_FACES.with(|slots| {
        if let Ok(mut slots) = slots.try_borrow_mut() {
            slots[idx] = Some(loaded.clone());
        }
    });
    loaded
}

/// Returns the active theme's verified bundled font [`FaceId`] for `role`, if any.
#[must_use]
pub fn current_bundle_face_id(role: FaceRole) -> Option<FaceId> {
    current_bundle_face(role).map(|face| face.id())
}

#[cfg(test)]
pub(crate) fn cached_bundle_font_count() -> usize {
    FONT_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entries
        .len()
}

#[cfg(test)]
pub(crate) fn clear_bundle_font_cache() {
    let mut cache = FONT_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.entries.clear();
    cache.total_bytes = 0;
    recheck();
}

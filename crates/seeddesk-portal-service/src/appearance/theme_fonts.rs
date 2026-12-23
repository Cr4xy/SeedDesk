//! The faces a theme names, installed where programs that find faces through
//! fontconfig look for them, so a GTK program told the theme's font by name
//! sets its words in it.
//!
//! SeedDesk draws its own text from faces compiled into every program, which
//! no other program can see. A theme naming a face the system does not
//! provide — Orbitron, Space Grotesk, Cabin, JetBrains Mono — has those files,
//! with the license each is offered under, written to
//! `~/.local/share/fonts/SeedDesk-<digest>/` the way the generated GTK theme
//! is written (`super::generated`): content-addressed, whole, marked, and
//! every earlier directory SeedDesk wrote there retired. A theme naming none,
//! Original among them, writes nothing and retires what an earlier theme
//! left. Fontconfig scans that directory itself: a program started after it
//! is in place finds the faces with no cache rebuilt, because the new
//! directory leaves the cache of the one holding it out of date.
//!
//! The portal's `font-name` and `monospace-font-name` and XSETTINGS'
//! `Gtk/FontName` name a theme's face only once its directory is in place,
//! because a toolkit told a family it cannot find falls back to another and
//! does not look again. `org.gnome.fontconfig`'s `serial` and
//! `Fontconfig/Timestamp` change with every installation, which is what
//! tells a GTK program already running to read fontconfig again.
//!
//! Installation runs off the desktop thread, and only an activated generation
//! starts it; portal processes only read.

use super::generated::{self, Kind};
use seeddesk_ui::appearance::theme::{
    self, repository, theme_bundle_fonts_key, Face, FaceRole, Faces, Theme, ThemeBundleFont,
    ThemeBundleFontsKey,
};
use seeddesk_ui::appearance::{Snapshot, TrustedSurface};
use seeddesk_ui::text_layout::font_family_name;
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeSet, HashMap, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
};

const MARKER: &str = "X-SeedDesk-Generated=true";
const MARKER_FILE: &str = "SeedDesk.txt";
const MARKER_TEXT: &str = "SeedDesk installed these faces for the programs it launches, because the theme it draws names them. It removes them once no theme it draws names them.\nX-SeedDesk-Generated=true\n";

const KIND: Kind = Kind {
    prefix: "SeedDesk-",
    scratch: ".seeddesk-fonts-",
    marker_file: MARKER_FILE,
    marker: MARKER,
};

struct OwnedFile {
    name: String,
    bytes: Cow<'static, [u8]>,
}

struct Generated {
    name: String,
    files: Vec<OwnedFile>,
}

impl Generated {
    fn refs(&self) -> Vec<generated::File<'_>> {
        self.files
            .iter()
            .map(|file| (file.name.as_str(), file.bytes.as_ref()))
            .collect()
    }
}

fn font_extension(bytes: &[u8]) -> &'static str {
    match bytes.get(0..4) {
        Some(b"OTTO") => "otf",
        Some(b"ttcf") => "ttc",
        _ => "ttf",
    }
}

/// Safe, flat, content-addressed filename inside the managed fontconfig staging
/// directory derived solely from the validated asset ID, SHA-256 prefix, and
/// SFNT magic header (never trusting the bundle's relative path).
fn sanitized_bundle_font_filename(asset_id: &str, sha256: &str, bytes: &[u8]) -> String {
    let mut stem: String = asset_id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .take(40)
        .collect();
    if stem.is_empty() {
        stem.push_str("font");
    }
    let prefix: String = sha256
        .chars()
        .filter(|ch| ch.is_ascii_hexdigit())
        .take(12)
        .collect();
    let ext = font_extension(bytes);
    format!("bundle-{stem}-{prefix}.{ext}")
}

fn collect_bundle_fonts(theme: &Theme, home: Option<&Path>) -> Vec<OwnedFile> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for role in FaceRole::ALL {
        let Some(font) = ThemeBundleFont::for_theme_with_home(theme, role, home) else {
            continue;
        };
        if !seen.insert((font.asset_id.clone(), font.sha256.clone())) {
            continue;
        }
        let Ok(bytes) = font.read_bytes(home) else {
            continue;
        };
        if font_family_name(&bytes, 0).is_none() {
            continue;
        }
        let name = sanitized_bundle_font_filename(&font.asset_id, &font.sha256, &bytes);
        out.push(OwnedFile { name, bytes });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn generated(theme: &Theme, home: Option<&Path>) -> Option<Generated> {
    let faces = theme.typography.faces.installed();
    let bundled = collect_bundle_fonts(theme, home);
    if faces.is_empty() && bundled.is_empty() {
        return None;
    }
    let mut files = vec![OwnedFile {
        name: MARKER_FILE.to_owned(),
        bytes: Cow::Borrowed(MARKER_TEXT.as_bytes()),
    }];
    for file in faces
        .iter()
        .copied()
        .filter_map(Face::installed_files)
        .flatten()
    {
        files.push(OwnedFile {
            name: file.name.to_owned(),
            bytes: Cow::Borrowed(file.bytes),
        });
    }
    let has_bundled = !bundled.is_empty();
    files.extend(bundled);
    let name = if !has_bundled {
        // The files are the faces' own compiled-in bytes, so the faces decide
        // the name; a portal asking several times a second hashes them once.
        let file_refs: Vec<generated::File<'_>> = files
            .iter()
            .map(|file| (file.name.as_str(), file.bytes.as_ref()))
            .collect();
        NAMES.with(|names| {
            names
                .borrow_mut()
                .entry(faces)
                .or_insert_with(|| KIND.name(&file_refs))
                .clone()
        })
    } else {
        let file_refs: Vec<generated::File<'_>> = files
            .iter()
            .map(|file| (file.name.as_str(), file.bytes.as_ref()))
            .collect();
        KIND.name(&file_refs)
    };
    Some(Generated { name, files })
}

/// Staging identity combining built-in faces and every resolved bundled font's
/// asset ID, path, SHA-256, and repository commit/source. Comparing this key
/// catches font-only theme switches and same-theme font updates even when
/// published `theme.json` (which omits `bundle`) stayed byte-identical.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StagingKey {
    theme_name: String,
    faces: Faces,
    bundled: ThemeBundleFontsKey,
}

fn staging_key(theme: &Theme, home: Option<&Path>) -> StagingKey {
    StagingKey {
        theme_name: theme.name.clone(),
        faces: theme.typography.faces,
        bundled: theme_bundle_fonts_key(theme, home),
    }
}

/// Cached portal metadata for one `(StagingKey, home)` pair so repeated D-Bus
/// reads of `font-name`, `monospace-font-name`, and `fontconfig/serial` do not
/// re-read or re-hash bundled font files on disk.
#[derive(Clone)]
struct PortalFontMeta {
    dir_name: String,
    file_sizes: Vec<(String, u64)>,
    interface_family: Option<String>,
    monospace_family: Option<String>,
}

const MAX_PORTAL_FONT_META: usize = 16;

#[derive(Default)]
struct PortalFontMetaCache {
    entries: VecDeque<((StagingKey, PathBuf), PortalFontMeta)>,
}

impl PortalFontMetaCache {
    fn get(&mut self, key: &(StagingKey, PathBuf)) -> Option<PortalFontMeta> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let (k, meta) = self.entries.remove(pos)?;
        let cloned = meta.clone();
        self.entries.push_back((k, meta));
        Some(cloned)
    }

    fn insert(&mut self, key: (StagingKey, PathBuf), meta: PortalFontMeta) {
        let existing = self.entries.iter().position(|(k, _)| k == &key);
        if let Some(pos) = existing {
            self.entries.remove(pos);
        }
        while self.entries.len() >= MAX_PORTAL_FONT_META {
            self.entries.pop_front();
        }
        self.entries.push_back((key, meta));
    }
}

thread_local! {
    static NAMES: RefCell<HashMap<Vec<Face>, String>> = RefCell::new(HashMap::new());
    static PORTAL_META: RefCell<PortalFontMetaCache> = RefCell::new(PortalFontMetaCache::default());
}

fn cached_portal_meta(theme: &Theme, home: &Path) -> Option<PortalFontMeta> {
    let key = (staging_key(theme, Some(home)), home.to_path_buf());
    if let Some(meta) = PORTAL_META.with(|cache| cache.borrow_mut().get(&key)) {
        return Some(meta);
    }
    let wanted = generated(theme, Some(home))?;
    let file_sizes: Vec<(String, u64)> = wanted
        .files
        .iter()
        .map(|file| (file.name.clone(), file.bytes.len() as u64))
        .collect();
    let extract_family = |role: FaceRole| -> Option<String> {
        let font = ThemeBundleFont::for_theme_with_home(theme, role, Some(home))?;
        let bytes = font.read_bytes(Some(home)).ok()?;
        font_family_name(&bytes, 0)
    };
    let meta = PortalFontMeta {
        dir_name: wanted.name,
        file_sizes,
        interface_family: extract_family(FaceRole::Interface),
        monospace_family: extract_family(FaceRole::Monospace),
    };
    PORTAL_META.with(|cache| cache.borrow_mut().insert(key, meta.clone()));
    Some(meta)
}

/// Where fontconfig looks for a person's own faces.
fn directory(home: &Path) -> PathBuf {
    home.join(".local/share/fonts")
}

fn install(home: &Path, theme: &Theme) -> io::Result<Option<String>> {
    let root = directory(home);
    let wanted = generated(theme, Some(home));
    if let Some(wanted) = &wanted {
        let refs = wanted.refs();
        KIND.install(&root, &wanted.name, &refs)?;
    }
    // A failed cleanup must not hide complete, readable new faces.
    if let Err(error) = KIND.retire(&root, wanted.as_ref().map(|wanted| wanted.name.as_str())) {
        eprintln!("theme_fonts_cleanup_failed kind={:?}", error.kind());
    }
    Ok(wanted.map(|wanted| wanted.name))
}

/// The directory `theme`'s faces are installed in under `home`, when it is in
/// place: the portal's read-only check, which can neither install nor retire.
pub fn installed_for(theme: &Theme, home: Option<&Path>) -> Option<String> {
    let home = home?;
    let meta = cached_portal_meta(theme, home)?;
    generated::present_sizes(&directory(home).join(&meta.dir_name), &meta.file_sizes)
        .then_some(meta.dir_name)
}

/// Derives a fontconfig serial from the installed directory digest so every installation changes
/// it, returning fontconfig's default 0 when none is installed.
pub fn serial(installed: Option<&str>) -> i32 {
    installed
        .and_then(|name| name.strip_prefix(KIND.prefix))
        .and_then(|digest| u64::from_str_radix(digest, 16).ok())
        .map_or(0, |digest| {
            i32::try_from(digest & 0x7fff_ffff)
                .unwrap_or(i32::MAX)
                .max(1)
        })
}

fn installed_bundle_family(
    snapshot: &Snapshot,
    role: FaceRole,
    installed: bool,
    home: Option<&Path>,
) -> Option<String> {
    if !installed || TrustedSurface::active() {
        return None;
    }
    // Respect explicit user interface/monospace font overrides before checking
    // cached theme family metadata.
    let font = ThemeBundleFont::for_snapshot_with_home(snapshot, role, home)?;
    if let Some(home) = home {
        let theme = Theme::chosen(&snapshot.preferences, snapshot.theme.as_deref());
        if let Some(meta) = cached_portal_meta(&theme, home) {
            let cached = match role {
                FaceRole::Interface => meta.interface_family,
                FaceRole::Monospace => meta.monospace_family,
                FaceRole::Heading | FaceRole::Display => None,
            };
            if cached.is_some() {
                return cached;
            }
        }
    }
    let face = font.load_face(home).ok()?;
    face.family_name()
}

fn installed_face(snapshot: &Snapshot, role: FaceRole, installed: bool) -> Option<&'static str> {
    let face = snapshot.face(role);
    installed
        .then(|| face.installed_files().and(face.font_name()))
        .flatten()
}

pub fn interface_font_name(snapshot: &Snapshot, installed: bool) -> Cow<'static, str> {
    let home = repository::bundle_home();
    interface_font_name_with_home(snapshot, installed, home.as_deref())
}

pub fn interface_font_name_with_home(
    snapshot: &Snapshot,
    installed: bool,
    home: Option<&Path>,
) -> Cow<'static, str> {
    if let Some(family) = installed_bundle_family(snapshot, FaceRole::Interface, installed, home) {
        return Cow::Owned(family);
    }
    Cow::Borrowed(
        installed_face(snapshot, FaceRole::Interface, installed).unwrap_or_else(|| match snapshot
            .interface_font()
        {
            seeddesk_ui::appearance::InterfaceFont::Original => "Sans",
            font => font.label(),
        }),
    )
}

pub fn monospace_font_name(snapshot: &Snapshot, installed: bool) -> Cow<'static, str> {
    let home = repository::bundle_home();
    monospace_font_name_with_home(snapshot, installed, home.as_deref())
}

pub fn monospace_font_name_with_home(
    snapshot: &Snapshot,
    installed: bool,
    home: Option<&Path>,
) -> Cow<'static, str> {
    if let Some(family) = installed_bundle_family(snapshot, FaceRole::Monospace, installed, home) {
        return Cow::Owned(family);
    }
    Cow::Borrowed(
        installed_face(snapshot, FaceRole::Monospace, installed)
            .unwrap_or_else(|| snapshot.monospace_font().label()),
    )
}

struct Job {
    key: StagingKey,
    result: mpsc::Receiver<io::Result<Option<String>>>,
}

#[derive(Default)]
struct Publication {
    key: Option<StagingKey>,
    installed: Option<String>,
    job: Option<Job>,
}

impl Publication {
    /// The directory in place for `key`: nothing until the installation for
    /// that exact theme + bundled font set has finished.
    fn installed(&self, key: &StagingKey) -> Option<&str> {
        self.installed
            .as_deref()
            .filter(|_| self.key.as_ref() == Some(key))
    }

    fn complete(&mut self) {
        let Some(job) = &self.job else {
            return;
        };
        match job.result.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Ok(Ok(installed)) => self.installed = installed,
            Ok(Err(error)) => {
                self.installed = None;
                eprintln!("theme_fonts_unavailable kind={:?}", error.kind());
            }
            Err(mpsc::TryRecvError::Disconnected) => self.installed = None,
        }
        self.key = Some(job.key.clone());
        self.job = None;
    }
}

thread_local! {
    static PUBLICATION: RefCell<Publication> = RefCell::new(Publication::default());
}

pub fn active() -> Option<String> {
    let theme = theme::current();
    let home = repository::bundle_home();
    let key = staging_key(&theme, home.as_deref());
    PUBLICATION.with(|held| held.borrow().installed(&key).map(str::to_owned))
}

/// Call only on active Key/Event requests, never candidate restoration; returns whether installed
/// path changed for XSETTINGS.
pub fn refresh(home: Option<&Path>) -> bool {
    let Some(home) = home else {
        return false;
    };
    let theme = theme::current();
    let key = staging_key(&theme, Some(home));
    PUBLICATION.with(|held| {
        let mut publication = held.borrow_mut();
        let before = publication.installed(&key).map(str::to_owned);
        publication.complete();
        if publication.job.is_none() && publication.key.as_ref() != Some(&key) {
            let (send, result) = mpsc::channel();
            let home = home.to_owned();
            let written = Arc::clone(&theme);
            let available = repository::available();
            match std::thread::Builder::new()
                .name("theme-fonts".into())
                .spawn(move || {
                    repository::adopt_available(available);
                    repository::adopt_bundle_home(Some(home.clone()));
                    let _ = send.send(install(&home, &written));
                }) {
                Ok(_) => {
                    publication.job = Some(Job {
                        key: key.clone(),
                        result,
                    });
                }
                Err(error) => {
                    publication.key = Some(key.clone());
                    publication.installed = None;
                    eprintln!("theme_fonts_unavailable kind=spawn error={error}");
                }
            }
        }
        before.as_deref() != publication.installed(&key)
    })
}

#[cfg(test)]
#[path = "theme_fonts_tests.rs"]
mod tests;

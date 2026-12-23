//! Deterministic shared fallback faces. Each face indexes its source tables
//! once; outlines are parsed only for the requested glyph. No host discovery,
//! document persistence, or eager expansion of these faces occurs.
use super::{FaceId, FontFace};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const EMOJI_BYTES: &[u8] = include_bytes!("../../fonts/NotoColorEmoji-COLRv1.ttf");
pub const MATH_BYTES: &[u8] = include_bytes!("../../fonts/NotoSansMath-Regular.ttf");
pub const DEVANAGARI_BYTES: &[u8] = include_bytes!("../../fonts/NotoSansDevanagari.ttf");
const MATH_LENGTH: usize = MATH_BYTES.len();
const EMOJI_LENGTH: usize = EMOJI_BYTES.len();
// Ordinary fallback users link the compressed face, then share one decoded
// owner. Explicit users of the original public bytes keep the same API.
static MATH_DATA: OnceLock<Box<[u8]>> = OnceLock::new();
static EMOJI_DATA: OnceLock<Box<[u8]>> = OnceLock::new();
pub const EMOJI: FaceId = FaceId(0xb8e25ea68db82f9e);
pub const MATH: FaceId = FaceId(0x7283c396e9b22699);
pub const CJK: FaceId = FaceId(0x2c76254f6fc379fd);
pub const DEVANAGARI: FaceId = FaceId(0x14ec4af41f274822);

static PARSED: [OnceLock<Option<FontFace<'static>>>; 4] = [const { OnceLock::new() }; 4];
const CATALOG: [FaceId; 4] = [EMOJI, MATH, CJK, DEVANAGARI];

fn decoded_font(
    cache: &'static OnceLock<Box<[u8]>>,
    compressed: &[u8],
    length: usize,
) -> &'static [u8] {
    cache.get_or_init(|| {
        let bytes = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(compressed, length)
            .expect("the bundled font is damaged");
        assert_eq!(bytes.len(), length, "the bundled font is incomplete");
        bytes.into_boxed_slice()
    })
}

fn math_bytes() -> &'static [u8] {
    decoded_font(
        &MATH_DATA,
        include_bytes!(concat!(env!("OUT_DIR"), "/math-font.zlib")),
        MATH_LENGTH,
    )
}

fn emoji_bytes() -> &'static [u8] {
    decoded_font(
        &EMOJI_DATA,
        include_bytes!(concat!(env!("OUT_DIR"), "/emoji-font.zlib")),
        EMOJI_LENGTH,
    )
}

fn devanagari_bytes() -> &'static [u8] {
    static DATA: OnceLock<Box<[u8]>> = OnceLock::new();
    decoded_font(
        &DATA,
        include_bytes!(concat!(env!("OUT_DIR"), "/devanagari-font.zlib")),
        DEVANAGARI_BYTES.len(),
    )
}

pub fn sans_bytes() -> &'static [u8] {
    static DATA: OnceLock<Box<[u8]>> = OnceLock::new();
    decoded_font(
        &DATA,
        include_bytes!(concat!(env!("OUT_DIR"), "/sans-font.zlib")),
        include_bytes!("../../fonts/DejaVuSans.ttf").len(),
    )
}

pub fn serif_bytes() -> &'static [u8] {
    static DATA: OnceLock<Box<[u8]>> = OnceLock::new();
    decoded_font(
        &DATA,
        include_bytes!(concat!(env!("OUT_DIR"), "/serif-font.zlib")),
        include_bytes!("../../fonts/DejaVuSerif.ttf").len(),
    )
}

pub fn mono_bytes() -> &'static [u8] {
    static DATA: OnceLock<Box<[u8]>> = OnceLock::new();
    decoded_font(
        &DATA,
        include_bytes!(concat!(env!("OUT_DIR"), "/mono-font.zlib")),
        include_bytes!("../../fonts/DejaVuSansMono.ttf").len(),
    )
}

pub fn mono_bold_bytes() -> &'static [u8] {
    static DATA: OnceLock<Box<[u8]>> = OnceLock::new();
    decoded_font(
        &DATA,
        include_bytes!(concat!(env!("OUT_DIR"), "/mono-bold-font.zlib")),
        include_bytes!("../../fonts/DejaVuSansMono-Bold.ttf").len(),
    )
}

/// The installed asset names the broker hands applications and desktop
/// generations, which the core names too.
pub use seeddesk_ui_contract::fonts::{CJK_ASSET, FONT_DIRECTORY_ENV, LOCALE_CATALOGS_ASSET};
pub const FONT_DIRECTORY: &str = "fonts";
pub const CJK_INSTALLED: &str = "cjk.otf";
pub const LOCALE_CATALOGS_INSTALLED: &str = "catalogs.json";
/// Test-only env var (read only in checked builds, set by test_support::outside_seeddesk_test) to
/// skip development CJK copies
/// and simulate a standalone release binary without SeedDesk.
pub const WITHOUT_SEEDDESK_TEST_ENV: &str = "SEEDDESK_TEST_WITHOUT_SEEDDESK";
const CJK_LENGTH: usize = 16_437_364;
const CJK_FINGERPRINT: FaceId = FaceId(0xecf383e7ff87a76e);
/// The CJK face's bytes, or `None` in a program running without SeedDesk.
static CJK_DATA: OnceLock<Result<Option<Box<[u8]>>, String>> = OnceLock::new();

fn read_cjk(path: &Path) -> Result<Box<[u8]>, String> {
    let read = || -> Result<Box<[u8]>, String> {
        let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
        if !metadata.is_file() || metadata.len() != CJK_LENGTH as u64 {
            return Err("the font must be a regular file of its declared length".into());
        }
        let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(CJK_LENGTH)
            .map_err(|error| error.to_string())?;
        file.take(CJK_LENGTH as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        validate_cjk(&bytes)?;
        Ok(bytes.into_boxed_slice())
    };
    read().map_err(|error| format!("CJK font {}: {error}", path.display()))
}

fn validate_cjk(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() != CJK_LENGTH || identity(bytes, 0) != CJK_FINGERPRINT {
        return Err("the font differs from the bundled Noto CJK face".into());
    }
    Ok(())
}

fn cjk_candidates(directory: Option<PathBuf>, executable: Option<PathBuf>) -> Vec<PathBuf> {
    // An explicit installed location must succeed itself. Falling back to a
    // checkout would conceal a broken installation or cross runtime versions.
    if let Some(directory) = directory {
        return vec![directory.join(CJK_INSTALLED)];
    }
    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut paths = runtime_cjk_candidates(executable.as_deref());
    // Checked tests retain debug assertions, including when this crate is a
    // dependency. Production binaries contain neither these bytes nor this
    // development-only source path.
    #[cfg(debug_assertions)]
    if std::env::var_os(WITHOUT_SEEDDESK_TEST_ENV).is_none() {
        paths.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("fonts/NotoSansCJKsc-Regular.otf"));
    }
    paths
}

fn runtime_cjk_candidates(executable: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(parent) = executable.and_then(Path::parent) {
        paths.push(parent.join(CJK_ASSET));
        paths.push(parent.join(FONT_DIRECTORY).join(CJK_INSTALLED));
        if let Some(runtime) = parent.parent() {
            paths.push(runtime.join(FONT_DIRECTORY).join(CJK_INSTALLED));
        }
    }
    paths
}

/// Load CJK from the first candidate: explicit (SeedDesk-launched) builds require it, while
/// standalone apps run without CJK on absence.
/// A copy that exists but is damaged is always refused as a broken installation.
fn load_cjk(explicit: bool, paths: Vec<PathBuf>) -> Result<Option<Box<[u8]>>, String> {
    let mut errors = Vec::new();
    for path in paths {
        let absent = std::fs::symlink_metadata(&path).is_err_and(|error| {
            matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            )
        });
        if absent && !explicit {
            continue;
        }
        match read_cjk(&path) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(error) => errors.push(error),
        }
    }
    if errors.is_empty() {
        return Ok(None);
    }
    Err(format!("The shared CJK font is missing or damaged. Reinstall the complete SeedDesk runtime and use Restart SeedDesk. {}", errors.join("; ")))
}

fn cjk_bytes() -> Option<&'static [u8]> {
    CJK_DATA
        .get_or_init(|| {
            let directory = std::env::var_os(FONT_DIRECTORY_ENV).map(PathBuf::from);
            let explicit = directory.is_some();
            load_cjk(
                explicit,
                cjk_candidates(directory, std::env::current_exe().ok()),
            )
        })
        .as_ref()
        .unwrap_or_else(|error| panic!("{error}"))
        .as_deref()
}

fn bytes(id: FaceId) -> Option<&'static [u8]> {
    match id {
        EMOJI => Some(emoji_bytes()),
        MATH => Some(math_bytes()),
        CJK => cjk_bytes(),
        DEVANAGARI => Some(devanagari_bytes()),
        _ => unreachable!("catalogued fallback face"),
    }
}

fn parsed(i: usize, id: FaceId) -> Option<&'static FontFace<'static>> {
    PARSED[i]
        .get_or_init(|| FontFace::from_bytes(id, bytes(id)?, 0))
        .as_ref()
}

/// Shared fallback faces after the selected face and script fallback; CJK defaults to SC and uses
/// Language for OpenType locl forms (JP/KR/TW/HK) independently of interface language.
pub fn fallbacks() -> Vec<FontFace<'static>> {
    CATALOG
        .iter()
        .enumerate()
        .filter_map(|(i, id)| parsed(i, *id).cloned())
        .collect()
}
pub fn face(id: FaceId) -> Option<&'static FontFace<'static>> {
    let (i, _) = CATALOG
        .iter()
        .enumerate()
        .find(|(_, entry)| **entry == id)?;
    parsed(i, id)
}
/// Top-byte namespace mask and tag reserved exclusively for theme-bundled
/// faces derived from verified SHA-256 digests. Built-in fallback constants
/// (`0xb8`, `0x72`, `0x2c`, `0x14`), `LEGACY_BASE` (`0xff`), and [`identity`]
/// (which clears `0xfe` / `0xffff_ffff`) are mathematically disjoint from this
/// tag so a bundled theme font can never forge a built-in face identity.
pub const BUNDLE_FACE_ID_MASK: u64 = 0xff00_0000_0000_0000;
pub const BUNDLE_FACE_ID_TAG: u64 = 0xfe00_0000_0000_0000;

/// Whether `id` lies in the reserved theme-bundled face namespace.
#[must_use]
pub const fn is_bundle_face_id(id: FaceId) -> bool {
    (id.0 & BUNDLE_FACE_ID_MASK) == BUNDLE_FACE_ID_TAG
}

/// Deterministic identity for an application-owned immutable default face.
/// Compute once when adopting its bytes, not on every frame. Bundled fallback
/// ids above are the first 64 bits of their documented SHA-256 hashes.
pub fn identity(bytes: &[u8], index: u32) -> FaceId {
    let mut hash = bytes
        .iter()
        .chain(index.to_le_bytes().iter())
        .fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
        });
    if (hash & BUNDLE_FACE_ID_MASK) == BUNDLE_FACE_ID_TAG
        || (hash & 0xffff_ffff_0000_0000) == 0xffff_ffff_0000_0000
    {
        // Clear bit 62 (0xfe -> 0xbe, 0xff -> 0xbf) so built-in and app faces
        // are always disjoint from BUNDLE_FACE_ID_TAG and LEGACY_BASE.
        hash &= !(1_u64 << 62);
    }
    FaceId(hash)
}

// The closed theme face registry selects these shared immutable assets.
pub fn orbitron_bytes() -> &'static [u8] {
    include_bytes!("../../fonts/Orbitron.ttf")
}
pub const ORBITRON_LICENSE: &[u8] = include_bytes!("../../fonts/LICENSE-Orbitron.txt");
pub fn space_grotesk_bytes() -> &'static [u8] {
    include_bytes!("../../fonts/SpaceGrotesk-Regular.ttf")
}
pub const SPACE_GROTESK_LICENSE: &[u8] = include_bytes!("../../fonts/LICENSE-SpaceGrotesk.txt");
pub fn cabin_bytes() -> &'static [u8] {
    include_bytes!("../../fonts/Cabin.ttf")
}
pub const CABIN_LICENSE: &[u8] = include_bytes!("../../fonts/LICENSE-Cabin.txt");
pub fn jetbrains_mono_bytes() -> &'static [u8] {
    include_bytes!("../../fonts/JetBrainsMono.ttf")
}
pub const JETBRAINS_MONO_LICENSE: &[u8] = include_bytes!("../../fonts/LICENSE-JetBrainsMono.txt");

#[cfg(test)]
#[path = "fonts_tests.rs"]
mod tests;

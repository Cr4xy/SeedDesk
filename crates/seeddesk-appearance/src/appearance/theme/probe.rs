//! Generated-only probe theme (`make style-gallery THEME=probe`) giving every colour role a unique
//! non-Original colour to detect hardcoded Original surfaces.
//! Gallery fixtures also load uncompiled draft themes via `make style-gallery THEME_FILE=<path>`.

use super::readability::colours;
use super::{Color, Published, Theme, ThemeName};
use crate::appearance::{Accent, Snapshot, TextSize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

pub const NAME: &str = "probe";

/// The file the style gallery writes into every picture directory it hands a
/// test, naming the theme the pictures are drawn under.
pub const STYLE_GALLERY_SELECTION: &str = "style-gallery-theme";

/// The file the style gallery writes beside the selection when the theme it
/// names is a draft: that theme's file, byte for byte.
pub const STYLE_GALLERY_DRAFT: &str = "style-gallery-theme.json";

/// The file the style gallery writes beside the selection when it wants
/// only some of the checked profiles drawn — the review pictures show
/// `text-100` alone — one profile a line.
pub const STYLE_GALLERY_PROFILES: &str = "style-gallery-profiles";

/// Gallery filter file (one PNG filename per line) listing which pictures to keep when building
/// every state is cheaper than keeping all outputs (`style_gallery_keeps`).
pub const STYLE_GALLERY_PICTURES: &str = "style-gallery-pictures";

/// File extension for the pixel-exact `TrustedSurface` mask written beside a
/// style-gallery PNG whenever any pixel of that picture was painted under a
/// [`crate::appearance::TrustedSurface`].
pub const TRUSTED_MASK_EXTENSION: &str = "trusted-mask";

/// Version-1 RLE trusted-mask header: `b"SDTM\x01\x00\x00\x00"`, LE `width: u32`, `height: u32`,
/// then alternating LE `u32` run lengths starting with untrusted (`0`) pixels summing to `width *
/// height`.
pub const TRUSTED_MASK_MAGIC: [u8; 8] = *b"SDTM\x01\x00\x00\x00";

/// Convex RGB box reserved for probe colours, disjoint from Original's palette and black-shadow
/// darkening rays into it so blending or antialiasing cannot produce a false Original hit.
pub(super) const PROBE_RED_RANGE: std::ops::RangeInclusive<u8> = 200..=254;
pub(super) const PROBE_GREEN_RANGE: std::ops::RangeInclusive<u8> = 0..=50;
pub(super) const PROBE_BLUE_RANGE: std::ops::RangeInclusive<u8> = 180..=254;

#[must_use]
pub fn trusted_mask_path(png_path: &Path) -> std::path::PathBuf {
    png_path.with_extension(TRUSTED_MASK_EXTENSION)
}

/// Encode a per-pixel trusted-surface mask (`0` = untrusted, nonzero = trusted).
/// Returns `None` when no pixel is trusted, so untrusted pictures need no
/// sidecar file.
#[must_use]
pub fn encode_trusted_mask(width: u32, height: u32, trusted: &[u8]) -> Option<Vec<u8>> {
    let total = u32::try_from(u64::from(width) * u64::from(height)).ok()?;
    assert_eq!(
        trusted.len(),
        total as usize,
        "trusted mask length {} does not match {width}x{height}",
        trusted.len()
    );
    if !trusted.iter().any(|&pixel| pixel != 0) {
        return None;
    }
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(&TRUSTED_MASK_MAGIC);
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    let mut current = false;
    let mut run: u32 = 0;
    for &pixel in trusted {
        let is_trusted = pixel != 0;
        if is_trusted == current {
            run += 1;
        } else {
            bytes.extend_from_slice(&run.to_le_bytes());
            current = is_trusted;
            run = 1;
        }
    }
    bytes.extend_from_slice(&run.to_le_bytes());
    Some(bytes)
}

/// Cached probe theme assigning each colour role a path-derived colour in `PROBE_*_RANGE` distinct
/// from Original and all other probe roles at its opacity; everything else is Original's.
#[must_use]
pub fn theme() -> Theme {
    static PROBE: OnceLock<Theme> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            let original = Theme::original();
            let mut taken: HashSet<[u8; 3]> = colours(&original)
                .values()
                .map(|colour| colour.rgb_channels())
                .collect();
            let mut written = serde_json::to_value(&original).expect("Original is written as JSON");
            recolour(&mut written["palette"], "", &mut taken);
            written["name"] = Value::from(NAME);
            written["label"] = Value::from("Probe");
            serde_json::from_value(written).expect("the probe is Original recoloured")
        })
        .clone()
}

#[must_use]
pub fn published() -> Published {
    Published {
        accent: Accent::ORIGINAL,
        theme: theme(),
    }
}

fn recolour(value: &mut Value, path: &str, taken: &mut HashSet<[u8; 3]>) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields.iter_mut() {
                recolour(value, &format!("{path}.{key}"), taken);
            }
        }
        Value::String(written) => {
            if let Ok(colour) = Color::parse(written) {
                let mut seed = fnv(path.as_bytes());
                let red_span = *PROBE_RED_RANGE.end() - *PROBE_RED_RANGE.start() + 1;
                let green_span = *PROBE_GREEN_RANGE.end() - *PROBE_GREEN_RANGE.start() + 1;
                let blue_span = *PROBE_BLUE_RANGE.end() - *PROBE_BLUE_RANGE.start() + 1;
                let rgb = loop {
                    let [_, red, green, blue, ..] = seed.to_be_bytes();
                    let candidate = [
                        *PROBE_RED_RANGE.start() + red % red_span,
                        *PROBE_GREEN_RANGE.start() + green % green_span,
                        *PROBE_BLUE_RANGE.start() + blue % blue_span,
                    ];
                    if taken.insert(candidate) {
                        break candidate;
                    }
                    seed = fnv(&seed.to_be_bytes());
                };
                *written = Color::from_rgb_array(rgb).with_alpha(colour.alpha()).hex();
            }
        }
        _ => {}
    }
}

/// FNV-1a, a small fixed hash: the probe's colours never change between
/// runs or builds.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Applies the theme in `SEEDDESK_APP_FRAME_DIR` (probe, effect gallery theme, shipped theme, or
/// draft injected via `shipped::carry_draft` so every surface sees it as shipped); called only by
/// gallery fixtures.
#[must_use]
pub fn style_gallery(mut snapshot: Snapshot) -> Snapshot {
    let Some(directory) = std::env::var_os("SEEDDESK_APP_FRAME_DIR") else {
        return snapshot;
    };
    let directory = Path::new(&directory);
    let Ok(chosen) = std::fs::read_to_string(directory.join(STYLE_GALLERY_SELECTION)) else {
        return snapshot;
    };
    let chosen = chosen.trim();
    if let Ok(draft) = std::fs::read_to_string(directory.join(STYLE_GALLERY_DRAFT)) {
        let drafted = super::shipped::carry_draft(draft)
            .unwrap_or_else(|refusal| panic!("{DRAFT_REFUSED} {refusal}"));
        assert_eq!(
            drafted, chosen,
            "the style gallery chose {chosen:?} beside a draft of {drafted:?}"
        );
    }
    if chosen == NAME {
        snapshot.preferences.theme =
            ThemeName::new(NAME).expect("the probe's name is one a preference holds");
        snapshot.theme = Some(Arc::new(published()));
        // High contrast moves every colour a surface paints, so under it an
        // Original-only colour could not be told from a probe one: the probe
        // draws its high-contrast pictures without it.
        snapshot.preferences.high_contrast = false;
    } else if let Some(theme) = crate::appearance::effect::gallery_theme(chosen) {
        snapshot.preferences.theme =
            ThemeName::new(chosen).expect("a gallery theme's name is one a preference holds");
        snapshot.theme = Some(Arc::new(Published {
            accent: snapshot.preferences.accent,
            theme: theme.resolved(snapshot.preferences.accent),
        }));
    } else if let Ok(name) = ThemeName::new(chosen) {
        assert!(
            name.is_shipped(),
            "the style gallery chose {chosen:?}, which this build does not ship"
        );
        snapshot.preferences.theme = name;
    }
    snapshot
}

/// Filters `checked` `(TextSize, high_contrast)` profiles to those listed in
/// `STYLE_GALLERY_PROFILES` (`text-75`, `text-100`, `text-130`, `text-100-contrast`), or all if
/// absent; called only by gallery fixtures.
#[must_use]
pub fn style_gallery_profiles(
    checked: impl IntoIterator<Item = (TextSize, bool)>,
) -> Vec<(TextSize, bool)> {
    let listed = std::env::var_os("SEEDDESK_APP_FRAME_DIR").and_then(|directory| {
        std::fs::read_to_string(Path::new(&directory).join(STYLE_GALLERY_PROFILES)).ok()
    });
    profiles_listed(checked, listed.as_deref())
}

/// Returns whether `<label>.png` should be kept per `STYLE_GALLERY_PICTURES` (true if absent);
/// fixtures still build all states so kept pictures match an unfiltered run.
#[must_use]
pub fn style_gallery_keeps(label: &str) -> bool {
    let listed = std::env::var_os("SEEDDESK_APP_FRAME_DIR").and_then(|directory| {
        std::fs::read_to_string(Path::new(&directory).join(STYLE_GALLERY_PICTURES)).ok()
    });
    picture_listed(label, listed.as_deref())
}

pub(super) fn picture_listed(label: &str, listed: Option<&str>) -> bool {
    listed.is_none_or(|listed| {
        listed
            .lines()
            .any(|line| line.trim().strip_suffix(".png") == Some(label))
    })
}

pub(super) fn profiles_listed(
    checked: impl IntoIterator<Item = (TextSize, bool)>,
    listed: Option<&str>,
) -> Vec<(TextSize, bool)> {
    checked
        .into_iter()
        .filter(|&(size, contrast)| {
            let name = format!(
                "text-{}{}",
                size.percent(),
                if contrast { "-contrast" } else { "" }
            );
            listed.is_none_or(|listed| listed.lines().any(|line| line.trim() == name))
        })
        .collect()
}

/// How a fixture's failure starts when the style gallery's draft could not
/// be drawn, which the gallery reads to stop rather than fail every area
/// alike.
pub const DRAFT_REFUSED: &str = "The style gallery's draft theme cannot be drawn:";

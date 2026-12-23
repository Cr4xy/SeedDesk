//! Header-only untrusted Theme Bundle 2.0 checks shared by renderer decode and install/preview
//! publish, using checked arithmetic with zero header-proportional allocation (e.g. 65535x65535 PNG
//! rejected in 33 bytes before 16 GiB).
//! Depends only on std and serde because asset-repo apps link this crate under their own lockfiles;
//! SVG path counting is passed via SvgPathCommands.

use serde::{Deserialize, Serialize};

use super::bundle::{AssetDecodeBudgets, BundleAssetKind};

/// Sentence-fragment refusal reason (e.g. "the image is 4096x4096, beyond the 2048 pixel dimension
/// limit") paired with AssetCheckKind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetCheckError {
    message: String,
    kind: AssetCheckKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetCheckKind {
    Damaged,
    OverLimit,
    /// The file holds content themes may not use. The phrase completes "The
    /// … file … in the theme bundle", saying what kind of content it is.
    Refused(&'static str),
}

pub const SVG_ACTIVE_CONTENT: &str =
    "contains scripting or a reference to other content, which themes may not use.";

pub const UNREAD_JPEG_KIND: &str =
    "is a kind of JPEG that SeedDesk does not read; save it as an ordinary JPEG or as PNG.";

pub const UNBOUNDED_SOUND: &str = "does not record how long it plays, which SeedDesk must \
    know before it plays a sound; save it with its length recorded.";

pub const UNSUPPORTED_BACKGROUND_IMAGE: &str =
    "is not a non-interlaced PNG image; save theme background images as non-interlaced PNG.";

pub const UNSUPPORTED_BUNDLE_FONT: &str =
    "is a compressed web font that SeedDesk does not draw directly; save theme fonts as TrueType or OpenType (.ttf, .otf, or .ttc).";

pub const UNSUPPORTED_SAMPLE_AUDIO: &str =
    "is not a 16-bit PCM or 32-bit float WAV sound; save theme sound samples as 16-bit PCM or 32-bit float WAV.";

impl AssetCheckError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: AssetCheckKind::Damaged,
        }
    }

    pub fn over_limit(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: AssetCheckKind::OverLimit,
        }
    }

    pub fn refused(message: impl Into<String>, plain: &'static str) -> Self {
        Self {
            message: message.into(),
            kind: AssetCheckKind::Refused(plain),
        }
    }

    #[must_use]
    pub fn kind(&self) -> AssetCheckKind {
        self.kind
    }

    #[must_use]
    pub fn is_over_limit(&self) -> bool {
        self.kind == AssetCheckKind::OverLimit
    }
}

/// Formats bytes for display, rounding up between tenths so a file just past a limit never reads as
/// the limit itself.
#[must_use]
pub fn size_text(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    let in_unit = |unit: u64, name: &str| {
        if bytes.is_multiple_of(unit) {
            format!("{} {name}", count_text(bytes / unit))
        } else {
            let tenths = (bytes * 10).div_ceil(unit);
            format!("{}.{} {name}", count_text(tenths / 10), tenths % 10)
        }
    };
    if bytes >= MIB {
        in_unit(MIB, "MiB")
    } else if bytes >= KIB {
        in_unit(KIB, "KiB")
    } else if bytes == 1 {
        "1 byte".into()
    } else {
        format!("{} bytes", count_text(bytes))
    }
}

#[must_use]
pub fn count_text(count: u64) -> String {
    let digits = count.to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

pub(crate) fn seconds_text(ms: u64) -> String {
    let whole = ms / 1000;
    let fraction = ms % 1000;
    if fraction == 0 {
        return if whole == 1 {
            "1 second".into()
        } else {
            format!("{} seconds", count_text(whole))
        };
    }
    let digits = format!("{fraction:03}");
    format!(
        "{}.{} seconds",
        count_text(whole),
        digits.trim_end_matches('0')
    )
}

impl std::fmt::Display for AssetCheckError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AssetCheckError {}

pub type Result<T, E = AssetCheckError> = std::result::Result<T, E>;

/// Contract for seeddesk-scene's count_svg_path_commands (passed by renderer and install): stops
/// after limit+1 commands and rejects invalid path data or coordinates beyond f32.
pub type SvgPathCommands = fn(&str, usize) -> std::result::Result<usize, String>;

macro_rules! bail {
    ($($message:tt)*) => {
        return Err(AssetCheckError::new(format!($($message)*)))
    };
}

macro_rules! ensure {
    ($condition:expr, $($message:tt)*) => {
        if !$condition {
            bail!($($message)*);
        }
    };
}

macro_rules! ensure_allowed {
    ($condition:expr, $plain:expr, $($message:tt)*) => {
        if !$condition {
            return Err(AssetCheckError::refused(format!($($message)*), $plain));
        }
    };
}

macro_rules! ensure_within {
    ($condition:expr, $($message:tt)*) => {
        if !$condition {
            return Err(AssetCheckError::over_limit(format!($($message)*)));
        }
    };
}

fn count_path(
    d: &str,
    budgets: &AssetDecodeBudgets,
    left: usize,
    path_commands: SvgPathCommands,
) -> Result<usize> {
    ensure_within!(
        d.len() as u64 <= budgets.max_svg_bytes,
        "the path data is {}, more than the {} allowed",
        size_text(d.len() as u64),
        size_text(budgets.max_svg_bytes)
    );
    let max_commands = left.min(budgets.max_svg_commands);
    let commands = path_commands(d, max_commands).map_err(AssetCheckError::new)?;
    ensure_within!(
        commands <= max_commands,
        "the path has more than {max_commands} commands, all that is left of the limit of {} \
         a document's paths share",
        budgets.max_svg_commands
    );
    Ok(commands)
}

trait Context<T> {
    fn context(self, message: &str) -> Result<T>;
    fn with_context(self, message: impl FnOnce() -> String) -> Result<T>;
}

impl<T> Context<T> for Option<T> {
    fn context(self, message: &str) -> Result<T> {
        self.ok_or_else(|| AssetCheckError::new(message))
    }
    fn with_context(self, message: impl FnOnce() -> String) -> Result<T> {
        self.ok_or_else(|| AssetCheckError::new(message()))
    }
}

impl<T, E> Context<T> for std::result::Result<T, E> {
    fn context(self, message: &str) -> Result<T> {
        self.map_err(|_| AssetCheckError::new(message))
    }
    fn with_context(self, message: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|_| AssetCheckError::new(message()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageFormat {
    Png,
    Jpeg,
    WebP,
    Qoi,
    Bmp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageHeaderInfo {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    /// `width × height × 4`: the RGBA8 texture the image becomes.
    pub decoded_rgba_bytes: u64,
}

pub fn validate_image_header(
    bytes: &[u8],
    budgets: &AssetDecodeBudgets,
) -> Result<ImageHeaderInfo> {
    check_file_bytes(bytes, budgets.max_image_file_bytes, "image")?;
    let (format, width, height) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png_dimensions(bytes)?
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        jpeg_dimensions(bytes)?
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        webp_dimensions(bytes)?
    } else if bytes.starts_with(b"qoif") {
        ensure!(bytes.len() >= 14, "the QOI header is truncated");
        (ImageFormat::Qoi, be_u32(bytes, 4)?, be_u32(bytes, 8)?)
    } else if bytes.starts_with(b"BM") {
        bmp_dimensions(bytes)?
    } else {
        bail!("the image is not PNG, JPEG, WebP, QOI or BMP");
    };
    ensure!(
        width > 0 && height > 0,
        "the image header declares an empty {width}x{height} image"
    );
    ensure_within!(
        width <= budgets.max_image_dimension && height <= budgets.max_image_dimension,
        "the image is {width}x{height}, beyond the {} pixel dimension limit",
        budgets.max_image_dimension
    );
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .context("the image pixel count overflows")?;
    ensure_within!(
        pixels <= budgets.max_image_pixels,
        "the image has {} pixels, more than the {} allowed",
        count_text(pixels),
        count_text(budgets.max_image_pixels)
    );
    let decoded_rgba_bytes = pixels
        .checked_mul(4)
        .context("the decoded image size overflows")?;
    Ok(ImageHeaderInfo {
        format,
        width,
        height,
        decoded_rgba_bytes,
    })
}

fn png_dimensions(bytes: &[u8]) -> Result<(ImageFormat, u32, u32)> {
    // Signature (8), IHDR length (4), "IHDR" (4), width (4), height (4).
    ensure!(bytes.len() >= 24, "the PNG header is truncated");
    ensure!(
        be_u32(bytes, 8)? == 13 && &bytes[12..16] == b"IHDR",
        "the PNG does not start with its IHDR chunk"
    );
    let (width, height) = (be_u32(bytes, 16)?, be_u32(bytes, 20)?);
    ensure!(
        width <= i32::MAX as u32 && height <= i32::MAX as u32,
        "the PNG dimensions exceed the format's own limit"
    );
    Ok((ImageFormat::Png, width, height))
}

/// Validates that `bytes` is a non-interlaced PNG image within `budgets`.
/// Theme background images are decoded by SeedDesk's non-interlaced PNG decoder,
/// so other image formats and Adam7-interlaced PNGs are refused up front.
pub fn validate_background_image_png(
    bytes: &[u8],
    budgets: &AssetDecodeBudgets,
) -> Result<ImageHeaderInfo> {
    let info = validate_image_header(bytes, budgets)?;
    ensure_allowed!(
        info.format == ImageFormat::Png,
        UNSUPPORTED_BACKGROUND_IMAGE,
        "the theme background image is {:?}, not PNG",
        info.format
    );
    // Signature (8), IHDR length (4), "IHDR" (4), width (4), height (4),
    // bit_depth (1), color_type (1), compression (1), filter (1), interlace (1), CRC (4).
    ensure!(bytes.len() >= 33, "the PNG header is truncated");
    let bit_depth = bytes[24];
    let color_type = bytes[25];
    let compression = bytes[26];
    let filter = bytes[27];
    let interlace = bytes[28];
    ensure!(
        compression == 0 && filter == 0,
        "the PNG header uses an unsupported compression or filter method"
    );
    let valid_depth = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    };
    ensure!(
        valid_depth,
        "the PNG header declares an unsupported colour type {color_type} and bit depth {bit_depth}"
    );
    if interlace == 1 {
        return Err(AssetCheckError::refused(
            "the PNG theme background image is interlaced, which is not supported",
            UNSUPPORTED_BACKGROUND_IMAGE,
        ));
    }
    ensure!(
        interlace == 0,
        "the PNG header declares an unknown interlace method {interlace}"
    );
    Ok(info)
}

fn jpeg_dimensions(bytes: &[u8]) -> Result<(ImageFormat, u32, u32)> {
    let mut at = 2;
    loop {
        // Skip fill bytes before the marker code.
        while bytes.get(at) == Some(&0xFF) && bytes.get(at + 1) == Some(&0xFF) {
            at += 1;
        }
        ensure!(
            bytes.get(at) == Some(&0xFF),
            "the JPEG ends or is corrupt before its frame header"
        );
        let marker = *bytes
            .get(at + 1)
            .context("the JPEG ends before its frame header")?;
        at += 2;
        match marker {
            // Standalone markers carry no length.
            0x01 | 0xD0..=0xD7 => continue,
            0xD9 | 0xDA => bail!("the JPEG has no frame header before its image data"),
            _ => {}
        }
        let length = usize::from(be_u16(bytes, at)?);
        ensure!(length >= 2, "the JPEG has a malformed segment length");
        match marker {
            0xC0..=0xC2 => {
                // Precision (1), height (2), width (2).
                let height = u32::from(be_u16(bytes, at + 3)?);
                let width = u32::from(be_u16(bytes, at + 5)?);
                ensure_allowed!(
                    height > 0,
                    UNREAD_JPEG_KIND,
                    "the JPEG defers its height to a later DNL segment, which is not supported"
                );
                return Ok((ImageFormat::Jpeg, width, height));
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Err(AssetCheckError::refused(
                    "the JPEG uses a lossless, hierarchical or arithmetic-coded frame, which is \
                     not supported",
                    UNREAD_JPEG_KIND,
                ));
            }
            _ => at += length,
        }
    }
}

fn webp_dimensions(bytes: &[u8]) -> Result<(ImageFormat, u32, u32)> {
    ensure!(bytes.len() >= 30, "the WebP header is truncated");
    let (width, height) = match &bytes[12..16] {
        b"VP8 " => {
            // Frame tag (3) then the start code 9D 01 2A.
            ensure!(
                bytes[23..26] == [0x9D, 0x01, 0x2A],
                "the lossy WebP frame has no start code"
            );
            (
                u32::from(le_u16(bytes, 26)? & 0x3FFF),
                u32::from(le_u16(bytes, 28)? & 0x3FFF),
            )
        }
        b"VP8L" => {
            ensure!(bytes[20] == 0x2F, "the lossless WebP has no signature");
            let bits = le_u32(bytes, 21)?;
            ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
        }
        b"VP8X" => (le_u24(bytes, 24)? + 1, le_u24(bytes, 27)? + 1),
        _ => bail!("the WebP has an unknown first chunk"),
    };
    Ok((ImageFormat::WebP, width, height))
}

fn bmp_dimensions(bytes: &[u8]) -> Result<(ImageFormat, u32, u32)> {
    let header_size = le_u32(bytes, 14)?;
    let (width, height) = if header_size == 12 {
        (u32::from(le_u16(bytes, 18)?), u32::from(le_u16(bytes, 20)?))
    } else {
        ensure!(header_size >= 40, "the BMP info header is too short");
        let width = le_u32(bytes, 18)? as i32;
        let height = le_u32(bytes, 22)? as i32;
        ensure!(width > 0, "the BMP width must be positive");
        // A negative height marks a top-down bitmap.
        (width.unsigned_abs(), height.unsigned_abs())
    };
    Ok((ImageFormat::Bmp, width, height))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvgValidationSummary {
    pub element_count: usize,
    pub max_depth: u32,
    pub path_count: usize,
    pub path_commands: usize,
}

/// Validates an SVG without building a DOM tree (size, UTF-8, nesting depth, and no
/// entities/scripts/handlers/external or local-file refs), bounding total path commands across all
/// d attributes via remaining budget.
pub fn validate_svg_document_with(
    bytes: &[u8],
    budgets: &AssetDecodeBudgets,
    path_commands: SvgPathCommands,
) -> Result<SvgValidationSummary> {
    check_file_bytes(bytes, budgets.max_svg_bytes, "SVG document")?;
    let text = std::str::from_utf8(bytes).context("the SVG document is not UTF-8")?;
    for forbidden in ["<!entity", "<!doctype", "<script", "javascript:", "file://"] {
        ensure_allowed!(
            !contains_ignore_case(bytes, forbidden.as_bytes()),
            SVG_ACTIVE_CONTENT,
            "the SVG document contains `{forbidden}`, which untrusted SVG may not use"
        );
    }

    let mut summary = SvgValidationSummary::default();
    let mut open: Vec<&str> = Vec::new();
    let mut rest = text;
    while let Some(tag) = next_svg_tag(&mut rest)? {
        match tag {
            SvgTag::End { name } => {
                let expected = open
                    .pop()
                    .context("the SVG document closes an element it never opened")?;
                ensure!(
                    name == expected,
                    "the SVG document closes `{name}` where `{expected}` is open"
                );
            }
            SvgTag::Start {
                name,
                attributes,
                self_closing,
            } => {
                let depth = open.len() as u32 + 1;
                ensure_within!(
                    depth <= budgets.max_svg_depth,
                    "the SVG document nests elements {depth} deep, beyond the limit of {}",
                    budgets.max_svg_depth
                );
                summary.element_count += 1;
                summary.max_depth = summary.max_depth.max(depth);
                check_svg_attributes(attributes, budgets, &mut summary, path_commands)?;
                if !self_closing {
                    open.push(name);
                }
            }
        }
    }
    ensure!(
        open.is_empty(),
        "the SVG document ends with {} element(s) still open",
        open.len()
    );
    ensure!(
        summary.element_count > 0,
        "the SVG document has no elements"
    );
    Ok(summary)
}

pub enum SvgTag<'a> {
    Start {
        name: &'a str,
        attributes: &'a str,
        self_closing: bool,
    },
    End {
        name: &'a str,
    },
}

/// Advances rest to the next element tag (skipping text, comments, CDATA, and PIs) and refuses
/// markup declarations or unterminated constructs.
pub fn next_svg_tag<'a>(rest: &mut &'a str) -> Result<Option<SvgTag<'a>>> {
    loop {
        let Some(start) = rest.find('<') else {
            *rest = "";
            return Ok(None);
        };
        let text = &rest[start..];
        if let Some(after) = text.strip_prefix("<!--") {
            *rest = skip_past(after, "-->", "comment")?;
        } else if let Some(after) = text.strip_prefix("<![CDATA[") {
            *rest = skip_past(after, "]]>", "CDATA section")?;
        } else if let Some(after) = text.strip_prefix("<?") {
            *rest = skip_past(after, "?>", "processing instruction")?;
        } else if text.starts_with("<!") {
            bail!("the SVG document contains a markup declaration it does not read");
        } else if let Some(after) = text.strip_prefix("</") {
            let end = after
                .find('>')
                .context("the SVG document has an unclosed end tag")?;
            *rest = &after[end + 1..];
            return Ok(Some(SvgTag::End {
                name: after[..end].trim(),
            }));
        } else {
            let (tag, after, self_closing) = split_start_tag(&text[1..])?;
            let name_end = tag
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(tag.len());
            let name = &tag[..name_end];
            ensure!(
                !name.is_empty(),
                "the SVG document has an element without a name"
            );
            *rest = after;
            return Ok(Some(SvgTag::Start {
                name,
                attributes: &tag[name_end..],
                self_closing,
            }));
        }
    }
}

/// Splits start-tag text (sliced after '<') into (contents, rest, self_closing), ignoring '>'
/// inside quoted values.
fn split_start_tag(text: &str) -> Result<(&str, &str, bool)> {
    let mut quote: Option<u8> = None;
    for (index, byte) in text.bytes().enumerate() {
        match (quote, byte) {
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'>') => {
                let tag = &text[..index];
                let (tag, self_closing) = match tag.strip_suffix('/') {
                    Some(tag) => (tag, true),
                    None => (tag, false),
                };
                return Ok((tag, &text[index + 1..], self_closing));
            }
            (None, _) => {}
        }
    }
    bail!("the SVG document has an unclosed start tag")
}

pub fn next_svg_attribute<'a>(attributes: &mut &'a str) -> Result<Option<(&'a str, &'a str)>> {
    let text = attributes.trim_start();
    if text.is_empty() {
        *attributes = text;
        return Ok(None);
    }
    let eq = text
        .find('=')
        .context("the SVG document has an attribute without a value")?;
    let name = text[..eq].trim();
    let after = text[eq + 1..].trim_start();
    let quote = after
        .chars()
        .next()
        .filter(|c| *c == '"' || *c == '\'')
        .context("the SVG document has an unquoted attribute value")?;
    let close = after[1..]
        .find(quote)
        .context("the SVG document has an unterminated attribute value")?;
    let value = &after[1..1 + close];
    *attributes = &after[close + 2..];
    Ok(Some((name, value)))
}

fn check_svg_attributes(
    mut attributes: &str,
    budgets: &AssetDecodeBudgets,
    summary: &mut SvgValidationSummary,
    path_commands: SvgPathCommands,
) -> Result<()> {
    while let Some((name, value)) = next_svg_attribute(&mut attributes)? {
        let lower_name = name.to_ascii_lowercase();
        ensure_allowed!(
            !lower_name.starts_with("on"),
            SVG_ACTIVE_CONTENT,
            "the SVG document has an event handler attribute `{name}`"
        );
        if lower_name == "href" || lower_name.ends_with(":href") {
            let target = value.trim().to_ascii_lowercase();
            ensure_allowed!(
                !(target.starts_with("http:")
                    || target.starts_with("https:")
                    || target.starts_with("//")),
                SVG_ACTIVE_CONTENT,
                "the SVG document references an external resource"
            );
        }
        if lower_name == "d" {
            let left = budgets
                .max_svg_commands
                .saturating_sub(summary.path_commands);
            let commands = count_path(value, budgets, left, path_commands)?;
            summary.path_count += 1;
            summary.path_commands += commands;
        }
    }
    Ok(())
}

fn skip_past<'a>(text: &'a str, terminator: &str, what: &str) -> Result<&'a str> {
    let end = text
        .find(terminator)
        .with_context(|| format!("the SVG document has an unterminated {what}"))?;
    Ok(&text[end + terminator.len()..])
}

fn contains_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Validates mesh vertex/index budgets, whole triangles, and index bounds; the renderer separately
/// checks that coordinates are finite.
pub fn validate_mesh_indices(
    vertex_count: usize,
    indices: &[u32],
    budgets: &AssetDecodeBudgets,
) -> Result<()> {
    ensure_within!(
        vertex_count <= budgets.max_mesh_vertices,
        "the mesh has {} vertices, beyond the limit of {}",
        vertex_count,
        budgets.max_mesh_vertices
    );
    ensure_within!(
        indices.len() <= budgets.max_mesh_indices,
        "the mesh has {} indices, beyond the limit of {}",
        indices.len(),
        budgets.max_mesh_indices
    );
    ensure!(
        indices.len().is_multiple_of(3),
        "the mesh has {} indices, which is not a whole number of triangles",
        indices.len()
    );
    if let Some(index) = indices.iter().find(|&&i| i as usize >= vertex_count) {
        bail!("the mesh index {index} names a vertex beyond its {vertex_count} vertices");
    }
    Ok(())
}

/// Checks font size and magic header for TrueType, OpenType, font collection, WOFF, or WOFF2.
pub fn validate_font_header(bytes: &[u8], budgets: &AssetDecodeBudgets) -> Result<()> {
    check_file_bytes(bytes, budgets.max_font_bytes, "font")?;
    ensure!(bytes.len() >= 12, "the font is too short to hold a header");
    let magic: [u8; 4] = [bytes[0], bytes[1], bytes[2], bytes[3]];
    ensure!(
        matches!(
            &magic,
            [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"ttcf" | b"wOFF" | b"wOF2"
        ),
        "the font is not TrueType, OpenType, WOFF or WOFF2"
    );
    Ok(())
}

/// Validates that `bytes` is a parseable TrueType/OpenType/TTC font face within
/// `budgets` (refusing compressed WOFF/WOFF2 web fonts, corrupt font tables,
/// empty character maps, and extreme/non-finite vertical line metrics).
pub fn validate_bundle_font(bytes: &[u8], budgets: &AssetDecodeBudgets) -> Result<()> {
    validate_font_header(bytes, budgets)?;
    ensure_allowed!(
        !matches!(&bytes[0..4], b"wOFF" | b"wOF2"),
        UNSUPPORTED_BUNDLE_FONT,
        "the font is compressed WOFF/WOFF2, which cannot be shaped directly"
    );
    let id = seeddesk_text::text_layout::fonts::identity(bytes, 0);
    let Some(face) = seeddesk_text::text_layout::FontFace::from_bytes(id, bytes, 0) else {
        bail!("the font could not be parsed as a valid TrueType or OpenType face");
    };
    let upem = face.units_per_em();
    ensure!(
        (16..=16_384).contains(&upem),
        "the font declares unitsPerEm={upem}, outside the supported 16..=16384 range"
    );
    ensure!(face.has_charmap(), "the font declares no character map");
    const PROBE_SIZE: f32 = 16.0;
    let Some(metrics) = face.line_metrics(PROBE_SIZE) else {
        bail!("the font has invalid or non-finite vertical line metrics");
    };
    let ink_height = metrics.ascent - metrics.descent;
    let line_height = ink_height + metrics.line_gap;
    ensure!(
        (PROBE_SIZE * 0.2..=PROBE_SIZE * 4.0).contains(&metrics.ascent)
            && (-PROBE_SIZE * 4.0..=PROBE_SIZE * 0.5).contains(&metrics.descent)
            && (-PROBE_SIZE..=PROBE_SIZE * 4.0).contains(&metrics.line_gap)
            && (PROBE_SIZE * 0.25..=PROBE_SIZE * 4.0).contains(&ink_height)
            && (PROBE_SIZE * 0.25..=PROBE_SIZE * 4.0).contains(&line_height),
        "the font's vertical line metrics are out of bounds for UI text layout"
    );
    Ok(())
}

/// Validates that `bytes` is a decodable 16-bit PCM or 32-bit IEEE float WAV
/// file (mono or stereo) with finite samples and duration within
/// `max_duration_ms` and `budgets`.
pub fn validate_wav_audio(
    bytes: &[u8],
    budgets: &AssetDecodeBudgets,
    max_duration_ms: u64,
) -> Result<AudioHeaderInfo> {
    let info = validate_audio_header(bytes, budgets)?;
    ensure_allowed!(
        info.format == AudioFormat::Wav,
        UNSUPPORTED_SAMPLE_AUDIO,
        "the audio clip is {:?}, not WAV",
        info.format
    );
    let max_ms = max_duration_ms.min(budgets.max_audio_duration_ms);
    super::sound_wav::validate_wav_pcm(bytes, budgets.max_audio_bytes, max_ms)?;
    Ok(info)
}

/// Validates that `bytes` is a decodable WAV sound sample suitable for
/// `sounds::Sound::Sample` (16-bit PCM or 32-bit float, mono or stereo, finite
/// samples, and duration within `sounds::MAX_MILLISECONDS` and `budgets`).
pub fn validate_sample_audio_wav(
    bytes: &[u8],
    budgets: &AssetDecodeBudgets,
) -> Result<AudioHeaderInfo> {
    validate_wav_audio(bytes, budgets, u64::from(super::sounds::MAX_MILLISECONDS))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioFormat {
    Wav,
    OggVorbis,
    OggOpus,
    Flac,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioHeaderInfo {
    pub format: AudioFormat,
    pub channels: u16,
    pub sample_rate: u32,
    pub duration_ms: u64,
}

pub fn validate_audio_header(
    bytes: &[u8],
    budgets: &AssetDecodeBudgets,
) -> Result<AudioHeaderInfo> {
    check_file_bytes(bytes, budgets.max_audio_bytes, "audio clip")?;
    let info = if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        wav_info(bytes)?
    } else if bytes.starts_with(b"OggS") {
        ogg_info(bytes)?
    } else if bytes.starts_with(b"fLaC") {
        flac_info(bytes)?
    } else {
        bail!("the audio clip is not WAV, Ogg or FLAC");
    };
    ensure_within!(
        info.duration_ms <= budgets.max_audio_duration_ms,
        "the sound lasts {}, longer than the {} allowed",
        seconds_text(info.duration_ms),
        seconds_text(budgets.max_audio_duration_ms)
    );
    Ok(info)
}

fn wav_info(bytes: &[u8]) -> Result<AudioHeaderInfo> {
    let mut format: Option<(u16, u32, u16)> = None;
    let mut at = 12usize;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = le_u32(bytes, at + 4)?;
        let body = at + 8;
        match id {
            b"fmt " => {
                ensure!(size >= 16, "the WAV format chunk is too short");
                let channels = le_u16(bytes, body + 2)?;
                let sample_rate = le_u32(bytes, body + 4)?;
                let block_align = le_u16(bytes, body + 12)?;
                ensure!(
                    channels > 0 && sample_rate > 0 && block_align > 0,
                    "the WAV format chunk declares no channels, rate or frame size"
                );
                format = Some((channels, sample_rate, block_align));
            }
            b"data" => {
                let (channels, sample_rate, block_align) =
                    format.context("the WAV data chunk comes before its format chunk")?;
                // Compute duration from frames and sample rate, never declared byte rate (headers
                // may misstate it).
                let frames = u64::from(size) / u64::from(block_align);
                let duration_ms = frames
                    .checked_mul(1000)
                    .context("the WAV duration overflows")?
                    / u64::from(sample_rate);
                return Ok(AudioHeaderInfo {
                    format: AudioFormat::Wav,
                    channels,
                    sample_rate,
                    duration_ms,
                });
            }
            _ => {}
        }
        // Chunks are padded to an even length.
        at = body
            .checked_add(size as usize)
            .and_then(|end| end.checked_add(size as usize & 1))
            .context("the WAV chunk size overflows")?;
    }
    bail!("the WAV has no data chunk")
}

fn ogg_info(bytes: &[u8]) -> Result<AudioHeaderInfo> {
    // The first page carries one packet: the codec identification header.
    let segments = usize::from(*bytes.get(26).context("the Ogg page header is truncated")?);
    let packet = 27 + segments;
    let header = bytes.get(packet..).context("the Ogg page is truncated")?;
    let (format, channels, sample_rate, granule_rate, pre_skip) =
        if header.starts_with(b"\x01vorbis") {
            let channels = u16::from(*header.get(11).context("the Vorbis header is truncated")?);
            let rate = le_u32(header, 12)?;
            (AudioFormat::OggVorbis, channels, rate, rate, 0)
        } else if header.starts_with(b"OpusHead") {
            let channels = u16::from(*header.get(9).context("the Opus header is truncated")?);
            let pre_skip = u64::from(le_u16(header, 10)?);
            let rate = le_u32(header, 12)?;
            // Opus granule positions always count 48 kHz samples.
            (AudioFormat::OggOpus, channels, rate, 48_000, pre_skip)
        } else {
            bail!("the Ogg stream is neither Vorbis nor Opus");
        };
    ensure!(
        channels > 0 && granule_rate > 0,
        "the Ogg codec header declares no channels or rate"
    );
    // Ogg pages are at most 65,307 bytes plus 27-byte header, bounding the last page's distance
    // from EOF.
    let tail_start = bytes.len().saturating_sub(65_307 + 27);
    let last_page = bytes[tail_start..]
        .windows(4)
        .rposition(|window| window == b"OggS")
        .map(|offset| tail_start + offset)
        .context("the Ogg stream has no final page")?;
    let granule = le_u64(bytes, last_page + 6)?;
    ensure!(
        granule != u64::MAX,
        "the Ogg stream's final page has no position"
    );
    let samples = granule.saturating_sub(pre_skip);
    let duration_ms = samples
        .checked_mul(1000)
        .context("the Ogg duration overflows")?
        / u64::from(granule_rate);
    Ok(AudioHeaderInfo {
        format,
        channels,
        sample_rate,
        duration_ms,
    })
}

fn flac_info(bytes: &[u8]) -> Result<AudioHeaderInfo> {
    // "fLaC", then the STREAMINFO block header (4) and its 34 bytes.
    ensure!(bytes.len() >= 42, "the FLAC stream info is truncated");
    ensure!(
        bytes[4] & 0x7F == 0 && be_u24(bytes, 5)? == 34,
        "the FLAC stream does not start with its stream info"
    );
    let info = &bytes[8..42];
    let sample_rate =
        (u32::from(info[10]) << 12) | (u32::from(info[11]) << 4) | (u32::from(info[12]) >> 4);
    let channels = u16::from((info[12] >> 1) & 0x07) + 1;
    let total_samples = (u64::from(info[13] & 0x0F) << 32) | u64::from(be_u32(info, 14)?);
    ensure!(sample_rate > 0, "the FLAC stream declares no sample rate");
    ensure_allowed!(
        total_samples > 0,
        UNBOUNDED_SOUND,
        "the FLAC stream does not declare its length, so its duration cannot be bounded"
    );
    Ok(AudioHeaderInfo {
        format: AudioFormat::Flac,
        channels,
        sample_rate,
        duration_ms: total_samples * 1000 / u64::from(sample_rate),
    })
}

pub fn validate_wasm_header(bytes: &[u8], budgets: &AssetDecodeBudgets) -> Result<()> {
    check_file_bytes(bytes, budgets.max_wasm_bytes, "WebAssembly module")?;
    ensure!(
        bytes.starts_with(b"\0asm\x01\0\0\0"),
        "the WebAssembly module does not start with the version 1 binary header"
    );
    Ok(())
}

/// Validates a plain UTF-8 text bundle asset: enforces the text byte budget, valid UTF-8, and
/// rejects embedded NUL bytes (`\0`).
pub fn validate_text_asset<'a>(bytes: &'a [u8], budgets: &AssetDecodeBudgets) -> Result<&'a str> {
    check_file_bytes(bytes, budgets.max_text_bytes, "text document")?;
    let text = std::str::from_utf8(bytes).context("the text document is not UTF-8")?;
    ensure!(!bytes.contains(&0), "the text document contains a NUL byte");
    Ok(text)
}

/// Computes FIPS 180-4 SHA-256 over a sequence of slices without allocating a
/// concatenated buffer or depending on external crates.
#[must_use]
pub(crate) fn sha256_chunks(chunks: &[&[u8]]) -> [u8; 32] {
    const INITIAL: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    const ROUND_CONSTANTS: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0_u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let offset = i * 4;
            *word = u32::from_be_bytes([
                block[offset],
                block[offset + 1],
                block[offset + 2],
                block[offset + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(ROUND_CONSTANTS[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let delta = [a, b, c, d, e, f, g, h];
        for (slot, add) in state.iter_mut().zip(delta) {
            *slot = slot.wrapping_add(add);
        }
    }

    let mut state = INITIAL;
    let mut block = [0_u8; 64];
    let mut filled = 0_usize;
    let mut total_bytes = 0_u64;
    for chunk in chunks {
        total_bytes = total_bytes.wrapping_add(chunk.len() as u64);
        let mut rest = *chunk;
        if filled > 0 {
            let take = (64 - filled).min(rest.len());
            block[filled..filled + take].copy_from_slice(&rest[..take]);
            filled += take;
            rest = &rest[take..];
            if filled == 64 {
                compress(&mut state, &block);
                filled = 0;
            }
        }
        let (full_blocks, remainder) = rest.as_chunks::<64>();
        for full in full_blocks {
            compress(&mut state, full);
        }
        if !remainder.is_empty() {
            block[..remainder.len()].copy_from_slice(remainder);
            filled = remainder.len();
        }
    }
    let mut tail = [0_u8; 64];
    tail[..filled].copy_from_slice(&block[..filled]);
    tail[filled] = 0x80;
    if filled >= 56 {
        compress(&mut state, &tail);
        tail = [0_u8; 64];
    }
    let bit_len = total_bytes.wrapping_mul(8);
    tail[56..64].copy_from_slice(&bit_len.to_be_bytes());
    compress(&mut state, &tail);

    let mut digest = [0_u8; 32];
    for (i, word) in state.into_iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

/// Computes lowercase hexadecimal FIPS 180-4 SHA-256 over `bytes` without
/// external crate dependencies so asset-repository apps keep unchanged lockfiles.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let digest = sha256_chunks(&[bytes]);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Tracks cumulative Theme Bundle 2.0 budgets; a refused asset leaves totals unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BundleBudgetTracker {
    budgets: AssetDecodeBudgets,
    asset_count: usize,
    total_bytes: u64,
    texture_ram_bytes: u64,
    text_bytes: u64,
}

impl BundleBudgetTracker {
    pub fn new(budgets: AssetDecodeBudgets) -> Self {
        Self {
            budgets,
            asset_count: 0,
            total_bytes: 0,
            texture_ram_bytes: 0,
            text_bytes: 0,
        }
    }

    pub fn budgets(&self) -> &AssetDecodeBudgets {
        &self.budgets
    }

    pub fn asset_count(&self) -> usize {
        self.asset_count
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn texture_ram_bytes(&self) -> u64 {
        self.texture_ram_bytes
    }

    pub fn text_bytes(&self) -> u64 {
        self.text_bytes
    }

    pub fn add_asset(&mut self, file_bytes: u64, decoded_texture_bytes: u64) -> Result<()> {
        let asset_count = self.asset_count + 1;
        ensure_within!(
            asset_count <= self.budgets.max_bundle_asset_count,
            "the bundle holds more than {} assets",
            self.budgets.max_bundle_asset_count
        );
        let total_bytes = self
            .total_bytes
            .checked_add(file_bytes)
            .filter(|total| *total <= self.budgets.max_bundle_total_bytes)
            .ok_or_else(|| {
                AssetCheckError::over_limit(format!(
                    "the bundle's files together hold more than {}",
                    size_text(self.budgets.max_bundle_total_bytes)
                ))
            })?;
        let texture_ram_bytes = self
            .texture_ram_bytes
            .checked_add(decoded_texture_bytes)
            .filter(|total| *total <= self.budgets.max_bundle_texture_ram_bytes)
            .ok_or_else(|| {
                AssetCheckError::over_limit(format!(
                    "the bundle's pictures together need more than {} of texture memory",
                    size_text(self.budgets.max_bundle_texture_ram_bytes)
                ))
            })?;
        self.asset_count = asset_count;
        self.total_bytes = total_bytes;
        self.texture_ram_bytes = texture_ram_bytes;
        Ok(())
    }

    pub fn add_image(&mut self, bytes: &[u8]) -> Result<ImageHeaderInfo> {
        let info = validate_image_header(bytes, &self.budgets)?;
        self.add_asset(bytes.len() as u64, info.decoded_rgba_bytes)?;
        Ok(info)
    }

    /// Runs the shared header/budget check for renderer decode and install/preview publish; SVGs
    /// are planned via path_commands and charged their raster texture size.
    pub fn add_bundle_asset<'a>(
        &mut self,
        kind: BundleAssetKind,
        bytes: &'a [u8],
        path_commands: SvgPathCommands,
    ) -> Result<CheckedBundleAsset<'a>> {
        let len = bytes.len() as u64;
        let budgets = self.budgets;
        match kind {
            BundleAssetKind::Texture
            | BundleAssetKind::NormalMap
            | BundleAssetKind::RoughnessMap => self.add_image(bytes).map(CheckedBundleAsset::Image),
            BundleAssetKind::Svg => {
                let plan = plan_svg_document(bytes, &budgets, path_commands)?;
                self.add_asset(len, plan.as_ref().map_or(0, SvgRasterPlan::rgba_bytes))?;
                Ok(CheckedBundleAsset::Svg(plan))
            }
            BundleAssetKind::Font => {
                validate_font_header(bytes, &budgets)?;
                self.add_asset(len, 0)?;
                Ok(CheckedBundleAsset::Font)
            }
            BundleAssetKind::Audio => {
                let info = validate_audio_header(bytes, &budgets)?;
                self.add_asset(len, 0)?;
                Ok(CheckedBundleAsset::Audio(info))
            }
            BundleAssetKind::Mesh3d => {
                check_file_bytes(bytes, budgets.max_mesh_file_bytes, "mesh")?;
                self.add_asset(len, 0)?;
                Ok(CheckedBundleAsset::Mesh)
            }
            BundleAssetKind::Text => {
                let text = validate_text_asset(bytes, &budgets)?;
                let next_text_bytes = self
                    .text_bytes
                    .checked_add(len)
                    .filter(|total| *total <= self.budgets.max_bundle_text_bytes)
                    .ok_or_else(|| {
                        AssetCheckError::over_limit(format!(
                            "the bundle's text documents together hold more than {}",
                            size_text(self.budgets.max_bundle_text_bytes)
                        ))
                    })?;
                self.add_asset(len, 0)?;
                self.text_bytes = next_text_bytes;
                Ok(CheckedBundleAsset::Text(text))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CheckedBundleAsset<'a> {
    Image(ImageHeaderInfo),
    /// The picture to rasterise, or `None` for a valid document with
    /// nothing to paint.
    Svg(Option<SvgRasterPlan<'a>>),
    Font,
    Audio(AudioHeaderInfo),
    Mesh,
    Text(&'a str),
}

fn check_file_bytes(bytes: &[u8], limit: u64, what: &str) -> Result<()> {
    ensure_within!(
        bytes.len() as u64 <= limit,
        "the {what} is {}, more than the {} allowed",
        size_text(bytes.len() as u64),
        size_text(limit)
    );
    Ok(())
}

fn field<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N]> {
    at.checked_add(N)
        .and_then(|end| bytes.get(at..end))
        .and_then(|slice| slice.try_into().ok())
        .context("the asset header is truncated")
}

fn be_u16(bytes: &[u8], at: usize) -> Result<u16> {
    field(bytes, at).map(u16::from_be_bytes)
}

fn be_u32(bytes: &[u8], at: usize) -> Result<u32> {
    field(bytes, at).map(u32::from_be_bytes)
}

fn le_u16(bytes: &[u8], at: usize) -> Result<u16> {
    field(bytes, at).map(u16::from_le_bytes)
}

fn le_u32(bytes: &[u8], at: usize) -> Result<u32> {
    field(bytes, at).map(u32::from_le_bytes)
}

fn le_u64(bytes: &[u8], at: usize) -> Result<u64> {
    field(bytes, at).map(u64::from_le_bytes)
}

fn le_u24(bytes: &[u8], at: usize) -> Result<u32> {
    field::<3>(bytes, at).map(|[a, b, c]| u32::from_le_bytes([a, b, c, 0]))
}

fn be_u24(bytes: &[u8], at: usize) -> Result<u32> {
    field::<3>(bytes, at).map(|[a, b, c]| u32::from_be_bytes([0, a, b, c]))
}

/// The widest and tallest an SVG document is rasterised, before the image
/// budgets, which may lower it further.
pub const MAX_SVG_RASTER_DIMENSION: u32 = 512;

/// How many raster pixels one SVG user unit becomes, so an emblem stays
/// crisp when shown at twice its intrinsic size.
pub const SVG_RASTER_SCALE: f64 = 2.0;

/// The intrinsic size of a document naming neither `width` and `height`
/// nor a `viewBox`, as browsers size such a picture.
const DEFAULT_SVG_SIZE: [f64; 2] = [100.0, 100.0];

#[derive(Clone, Copy, Debug)]
struct Paint {
    /// Straight sRGB colour, or `None` for `fill="none"`.
    fill: Option<[u8; 4]>,
    even_odd: bool,
    fill_opacity: f32,
    /// The product of every enclosing `opacity`.
    opacity: f32,
    transformed: bool,
    hidden: bool,
}

impl Default for Paint {
    fn default() -> Self {
        Self {
            // SVG's initial fill, part of the document, not of a theme.
            fill: Some([0, 0, 0, 255]), // theme-ratchet: content
            even_odd: false,
            fill_opacity: 1.0,
            opacity: 1.0,
            transformed: false,
            hidden: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvgPlannedPath<'a> {
    /// The path's `d` attribute, which held at least one command.
    pub d: &'a str,
    /// Straight sRGB fill with every opacity applied.
    pub rgba: [u8; 4],
    pub even_odd: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SvgRasterPlan<'a> {
    pub width: u32,
    pub height: u32,
    pub geometry: SvgRootGeometry,
    /// Every path that paints, in document order.
    pub paths: Vec<SvgPlannedPath<'a>>,
}

impl SvgRasterPlan<'_> {
    #[must_use]
    pub fn rgba_bytes(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * 4
    }
}

/// Validates and plans an SVG raster matching seeddesk-render's vector::svg_document subset,
/// scaling by SVG_RASTER_SCALE within MAX_SVG_RASTER_DIMENSION and pixel/dimension budgets while
/// keeping aspect ratio; Ok(None) if nothing paints.
pub fn plan_svg_document<'a>(
    bytes: &'a [u8],
    budgets: &AssetDecodeBudgets,
    path_commands: SvgPathCommands,
) -> Result<Option<SvgRasterPlan<'a>>> {
    validate_svg_document_with(bytes, budgets, path_commands)?;
    let text = std::str::from_utf8(bytes).context("the SVG document is not UTF-8")?;

    let mut paths = Vec::new();
    let mut root: Option<SvgRootGeometry> = None;
    let mut stack: Vec<Paint> = Vec::new();
    let mut rest = text;
    while let Some(tag) = next_svg_tag(&mut rest)? {
        let (name, attributes, self_closing) = match tag {
            SvgTag::End { .. } => {
                stack.pop();
                continue;
            }
            SvgTag::Start {
                name,
                attributes,
                self_closing,
            } => (name, attributes, self_closing),
        };
        let mut paint = stack.last().copied().unwrap_or_default();
        paint.hidden |= NEVER_DRAWN.contains(&name);
        let mut d = None;
        let mut style = None;
        let mut geometry = SvgRootGeometry::default();
        let mut attributes = attributes;
        while let Some((key, value)) = next_svg_attribute(&mut attributes)? {
            match key {
                "transform" => paint.transformed = true,
                "d" => d = Some(value),
                "style" => style = Some(value),
                "viewBox" => geometry.view_box = parse_view_box(value),
                "width" => geometry.width = parse_length(value),
                "height" => geometry.height = parse_length(value),
                _ => apply_property(&mut paint, key, value),
            }
        }
        // Declarations in `style` win over presentation attributes.
        for declaration in style.into_iter().flat_map(|s| s.split(';')) {
            if let Some((key, value)) = declaration.split_once(':') {
                apply_property(&mut paint, key.trim(), value);
            }
        }
        if root.is_none() && name == "svg" {
            root = Some(geometry);
        }
        if name == "path" && !paint.transformed && !paint.hidden {
            if let (Some(d), Some(fill)) = (d, paint.fill) {
                let alpha = f32::from(fill[3]) / 255.0 * paint.fill_opacity * paint.opacity;
                let alpha = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
                if alpha > 0 && count_path(d, budgets, budgets.max_svg_commands, path_commands)? > 0
                {
                    paths.push(SvgPlannedPath {
                        d,
                        rgba: [fill[0], fill[1], fill[2], alpha],
                        even_odd: paint.even_odd,
                    });
                }
            }
        }
        if !self_closing {
            stack.push(paint);
        }
    }
    if paths.is_empty() {
        return Ok(None);
    }
    let geometry = root.unwrap_or_default();
    let [width, height] = raster_size(geometry.intrinsic_size(), budgets)?;
    Ok(Some(SvgRasterPlan {
        width,
        height,
        geometry,
        paths,
    }))
}

/// Elements whose content is never drawn where it stands: definitions,
/// clipping and masking sources, paint servers and text metadata.
const NEVER_DRAWN: &[&str] = &[
    "defs",
    "symbol",
    "clipPath",
    "mask",
    "pattern",
    "marker",
    "linearGradient",
    "radialGradient",
    "filter",
    "title",
    "desc",
    "metadata",
    "style",
    "switch",
    "foreignObject",
];

/// Applies a paint property from an attribute or style; values outside the supported subset leave
/// the inherited paint unchanged.
fn apply_property(paint: &mut Paint, key: &str, value: &str) {
    match key {
        "fill" => {
            if let Some(fill) = parse_fill(value) {
                paint.fill = fill;
            }
        }
        "fill-rule" => match value.trim() {
            "evenodd" => paint.even_odd = true,
            "nonzero" => paint.even_odd = false,
            _ => {}
        },
        "fill-opacity" => {
            if let Some(v) = parse_unit_interval(value) {
                paint.fill_opacity = v;
            }
        }
        "opacity" => {
            if let Some(v) = parse_unit_interval(value) {
                paint.opacity *= v;
            }
        }
        "display" if value.trim() == "none" => paint.hidden = true,
        "visibility" if matches!(value.trim(), "hidden" | "collapse") => paint.hidden = true,
        "transform" => paint.transformed = true,
        _ => {}
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SvgRootGeometry {
    /// `min-x`, `min-y`, `width`, `height`.
    pub view_box: Option<[f64; 4]>,
    pub width: Option<f64>,
    pub height: Option<f64>,
}

impl SvgRootGeometry {
    #[must_use]
    pub fn intrinsic_size(&self) -> [f64; 2] {
        let aspect = self.view_box.map(|[_, _, w, h]| w / h);
        match (self.width, self.height, self.view_box) {
            (Some(w), Some(h), _) => [w, h],
            (Some(w), None, Some(_)) => [w, w / aspect.unwrap_or(1.0)],
            (None, Some(h), Some(_)) => [h * aspect.unwrap_or(1.0), h],
            (None, None, Some([_, _, w, h])) => [w, h],
            _ => DEFAULT_SVG_SIZE,
        }
    }
}

fn raster_size(intrinsic: [f64; 2], budgets: &AssetDecodeBudgets) -> Result<[u32; 2]> {
    let max_side = f64::from(
        MAX_SVG_RASTER_DIMENSION
            .min(budgets.max_image_dimension)
            .max(1),
    );
    let [iw, ih] = intrinsic;
    let mut scale = SVG_RASTER_SCALE;
    scale = scale.min(max_side / iw).min(max_side / ih);
    let pixels = iw * ih * scale * scale;
    let max_pixels = budgets.max_image_pixels.max(1) as f64;
    if pixels > max_pixels {
        scale *= (max_pixels / pixels).sqrt();
    }
    // Add 1e-6 before flooring so float rounding does not drop a pixel on exact products.
    let side = |v: f64| (((v * scale) + 1e-6).floor() as u32).clamp(1, max_side as u32);
    let size = [side(iw), side(ih)];
    ensure_within!(
        u64::from(size[0]) * u64::from(size[1]) <= budgets.max_image_pixels.max(1),
        "the SVG picture cannot be drawn within {} pixels",
        count_text(budgets.max_image_pixels)
    );
    Ok(size)
}

/// Returns Some(None) for fill="none", Some(Some(rgba)) for hex, or None (leave inherited fill)
/// otherwise.
fn parse_fill(value: &str) -> Option<Option<[u8; 4]>> {
    let value = value.trim();
    if value == "none" {
        return Some(None);
    }
    let hex = value.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok();
    let pair = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    let rgba = match hex.len() {
        3 | 4 => {
            let short = |i: usize| digit(i).map(|d| d * 17);
            [
                short(0)?,
                short(1)?,
                short(2)?,
                if hex.len() == 4 { short(3)? } else { 255 },
            ]
        }
        6 | 8 => [
            pair(0)?,
            pair(2)?,
            pair(4)?,
            if hex.len() == 8 { pair(6)? } else { 255 },
        ],
        _ => return None,
    };
    Some(Some(rgba))
}

fn parse_unit_interval(value: &str) -> Option<f32> {
    let value = value.trim();
    let number = match value.strip_suffix('%') {
        Some(percent) => percent.trim().parse::<f32>().ok()? / 100.0,
        None => value.parse::<f32>().ok()?,
    };
    number.is_finite().then(|| number.clamp(0.0, 1.0))
}

/// A positive finite length in user units (`px` or no unit); other units
/// and percentages give `None`.
fn parse_length(value: &str) -> Option<f64> {
    let value = value.trim();
    let number = value.strip_suffix("px").unwrap_or(value).trim();
    number
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
}

/// A `viewBox` of four finite numbers with a positive width and height.
fn parse_view_box(value: &str) -> Option<[f64; 4]> {
    let mut numbers = value
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f64>().ok().filter(|v| v.is_finite()));
    let view_box = [
        numbers.next()??,
        numbers.next()??,
        numbers.next()??,
        numbers.next()??,
    ];
    (numbers.next().is_none() && view_box[2] > 0.0 && view_box[3] > 0.0).then_some(view_box)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_refusals_are_written_in_readable_units() {
        assert_eq!(size_text(8 * 1024 * 1024), "8 MiB");
        assert_eq!(size_text(512 * 1024), "512 KiB");
        assert_eq!(size_text(1000), "1,000 bytes");
        assert_eq!(size_text(1), "1 byte");
        assert_eq!(size_text(9728 * 1024), "9.5 MiB");
        assert_eq!(size_text(8 * 1024 * 1024 + 1), "8.1 MiB");
        assert_eq!(size_text(1536), "1.5 KiB");
        assert_eq!(count_text(16_777_216), "16,777,216");
        assert_eq!(count_text(999), "999");
        assert_eq!(seconds_text(15_000), "15 seconds");
        assert_eq!(seconds_text(2_500), "2.5 seconds");
        assert_eq!(seconds_text(1_000), "1 second");
        assert_eq!(seconds_text(15_001), "15.001 seconds");
        let budgets = AssetDecodeBudgets::STRICT_UNTRUSTED;
        let refusal = check_file_bytes(
            &vec![0; 9 * 1024 * 1024],
            budgets.max_image_file_bytes,
            "image",
        )
        .unwrap_err();
        assert!(refusal.is_over_limit());
        assert_eq!(
            refusal.to_string(),
            "the image is 9 MiB, more than the 8 MiB allowed"
        );
    }

    #[test]
    fn content_themes_may_not_use_is_refused_as_such() {
        let budgets = AssetDecodeBudgets::DEFAULT;
        let count: SvgPathCommands = |_, _| Ok(0);
        for document in [
            "<svg><script>alert(1)</script></svg>",
            "<!DOCTYPE svg><svg/>",
            "<svg onload='x()'/>",
            "<svg><image href='//example.invalid/a.png'/></svg>",
        ] {
            let refusal =
                validate_svg_document_with(document.as_bytes(), &budgets, count).unwrap_err();
            assert_eq!(
                refusal.kind(),
                AssetCheckKind::Refused(SVG_ACTIVE_CONTENT),
                "{document}: {refusal}"
            );
        }
        for damaged in [&b"<svg>"[..], b"<svg><!x></svg>"] {
            let refusal = validate_svg_document_with(damaged, &budgets, count).unwrap_err();
            assert_eq!(refusal.kind(), AssetCheckKind::Damaged, "{refusal}");
        }
    }

    #[test]
    fn a_jpeg_seeddesk_does_not_read_and_a_sound_without_a_length_are_refused_as_such() {
        let budgets = AssetDecodeBudgets::DEFAULT;
        // A lossless (SOF3) frame, and a baseline frame deferring its height.
        let frame = |marker: u8, height: u16| {
            let mut jpeg = vec![0xFF, 0xD8, 0xFF, marker, 0, 11, 8];
            jpeg.extend(height.to_be_bytes());
            jpeg.extend(16_u16.to_be_bytes());
            jpeg.extend([1, 1, 0x11, 0]);
            jpeg
        };
        for jpeg in [frame(0xC3, 16), frame(0xC0, 0)] {
            let refusal = validate_image_header(&jpeg, &budgets).unwrap_err();
            assert_eq!(
                refusal.kind(),
                AssetCheckKind::Refused(UNREAD_JPEG_KIND),
                "{refusal}"
            );
        }
        assert!(validate_image_header(&frame(0xC0, 16), &budgets).is_ok());

        // A FLAC stream whose stream info records no total sample count:
        // 44,100 Hz, two channels.
        let mut flac = b"fLaC".to_vec();
        flac.extend([0x80, 0, 0, 34]);
        let mut info = [0_u8; 34];
        info[10] = 0x0A;
        info[11] = 0xC4;
        info[12] = 0x42;
        info[13] = 0xF0;
        flac.extend(info);
        let refusal = validate_audio_header(&flac, &budgets).unwrap_err();
        assert_eq!(
            refusal.kind(),
            AssetCheckKind::Refused(UNBOUNDED_SOUND),
            "{refusal}"
        );
        flac[8 + 17] = 1;
        assert!(validate_audio_header(&flac, &budgets).is_ok());
    }

    #[test]
    fn text_assets_enforce_utf8_no_nul_and_byte_budget() {
        let budgets = AssetDecodeBudgets::DEFAULT;
        let sample = "Once upon a midnight dreary,\nKōhaku — 鯉.\n";
        assert_eq!(validate_text_asset(sample.as_bytes(), &budgets), Ok(sample));

        let invalid_utf8 = [0x68, 0x69, 0xFF, 0xFE];
        let err = validate_text_asset(&invalid_utf8, &budgets).unwrap_err();
        assert_eq!(err.kind(), AssetCheckKind::Damaged);
        assert!(err.to_string().contains("UTF-8"), "{err}");

        let with_nul = b"hello\0world";
        let err = validate_text_asset(with_nul, &budgets).unwrap_err();
        assert_eq!(err.kind(), AssetCheckKind::Damaged);
        assert!(err.to_string().contains("NUL"), "{err}");

        let tight = AssetDecodeBudgets {
            max_text_bytes: 8,
            max_bundle_text_bytes: 10,
            ..budgets
        };
        assert_eq!(validate_text_asset(b"12345678", &tight), Ok("12345678"));
        let err = validate_text_asset(b"123456789", &tight).unwrap_err();
        assert_eq!(err.kind(), AssetCheckKind::OverLimit);

        let mut tracker = BundleBudgetTracker::new(tight);
        let count: SvgPathCommands = |_, _| Ok(0);
        assert_eq!(
            tracker.add_bundle_asset(BundleAssetKind::Text, b"hello", count),
            Ok(CheckedBundleAsset::Text("hello"))
        );
        assert_eq!(tracker.asset_count(), 1);
        assert_eq!(tracker.total_bytes(), 5);
        assert_eq!(tracker.text_bytes(), 5);
        assert_eq!(tracker.texture_ram_bytes(), 0);
        assert!(tracker
            .add_bundle_asset(BundleAssetKind::Text, b"bad\0text", count)
            .is_err());
        assert_eq!(tracker.asset_count(), 1);
        assert_eq!(tracker.total_bytes(), 5);
        assert_eq!(tracker.text_bytes(), 5);
        // Cumulative text budget cap rejects the next text asset without mutating totals.
        let over = tracker
            .add_bundle_asset(BundleAssetKind::Text, b"123456", count)
            .unwrap_err();
        assert_eq!(over.kind(), AssetCheckKind::OverLimit);
        assert_eq!(tracker.asset_count(), 1);
        assert_eq!(tracker.total_bytes(), 5);
        assert_eq!(tracker.text_bytes(), 5);
        assert_eq!(
            tracker.add_bundle_asset(BundleAssetKind::Text, b"world", count),
            Ok(CheckedBundleAsset::Text("world"))
        );
        assert_eq!(tracker.text_bytes(), 10);
    }

    #[test]
    fn sha256_hex_matches_fips_180_4_vectors_and_shipped_koi() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // 56-byte message exercises the two-block padding boundary.
        assert_eq!(
            sha256_hex(&[b'a'; 56]),
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
        );
        let koi = super::super::shipped_bundle_file("kohaku", "assets/koi.png")
            .expect("kohaku carries koi.png");
        assert_eq!(
            sha256_hex(koi),
            "e6904da55d4bb8559adabad6cd5648a51a8ea0debbfcfc2c666e0fa22fd56035"
        );
    }

    #[test]
    fn background_image_png_validator_requires_non_interlaced_png() {
        let budgets = AssetDecodeBudgets::DEFAULT;
        let png_with_ihdr =
            |width: u32, height: u32, bit_depth: u8, color_type: u8, interlace: u8| {
                let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
                png.extend_from_slice(&13_u32.to_be_bytes());
                png.extend_from_slice(b"IHDR");
                png.extend_from_slice(&width.to_be_bytes());
                png.extend_from_slice(&height.to_be_bytes());
                png.extend_from_slice(&[bit_depth, color_type, 0, 0, interlace, 0, 0, 0, 0]);
                png
            };

        let ok = png_with_ihdr(16, 8, 8, 6, 0);
        let info = validate_background_image_png(&ok, &budgets).unwrap();
        assert_eq!(info.format, ImageFormat::Png);
        assert_eq!((info.width, info.height), (16, 8));

        let interlaced = png_with_ihdr(16, 8, 8, 6, 1);
        let err = validate_background_image_png(&interlaced, &budgets).unwrap_err();
        assert_eq!(
            err.kind(),
            AssetCheckKind::Refused(UNSUPPORTED_BACKGROUND_IMAGE),
            "{err}"
        );

        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8];
        jpeg.extend(16_u16.to_be_bytes());
        jpeg.extend(16_u16.to_be_bytes());
        jpeg.extend([1, 1, 0x11, 0]);
        let err = validate_background_image_png(&jpeg, &budgets).unwrap_err();
        assert_eq!(
            err.kind(),
            AssetCheckKind::Refused(UNSUPPORTED_BACKGROUND_IMAGE),
            "{err}"
        );

        let strict_oversized = png_with_ihdr(2049, 1, 8, 6, 0);
        assert!(validate_background_image_png(&strict_oversized, &budgets).is_ok());
        let err =
            validate_background_image_png(&strict_oversized, &AssetDecodeBudgets::STRICT_UNTRUSTED)
                .unwrap_err();
        assert_eq!(err.kind(), AssetCheckKind::OverLimit);
    }
}

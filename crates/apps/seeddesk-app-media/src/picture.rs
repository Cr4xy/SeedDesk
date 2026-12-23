//! ARGB8888 pictures decoded by byte sniffing (not names/MIME/clipboard); per-format modules refuse
//! other formats and `extensions` lists endings. Readers check `Limits` and free `memory` before
//! allocating pixels, apply EXIF orientation once on import, keep transparency, and do not convert
//! embedded colour profiles.

pub mod bmp;
mod file;
pub mod gif;
pub use file::{
    read_for_editing, read_user_file_for_editing, read_user_file_for_editing_cancellable,
};
pub mod ico;
pub mod indexed;
pub mod jpeg;
pub mod memory;
pub use memory::Shortfall;
mod orientation;
pub use orientation::Orientation;
pub(crate) mod scratch;
pub mod webp;

/// The largest picture a reader takes in, along one edge and in total: the
/// same limits [`crate::png`] reads with, for every format.
pub use crate::png::Limits;

/// Straight-alpha ARGB8888 pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    width: i32,
    height: i32,
    pixels: Vec<u32>,
}

impl Picture {
    /// Wrap pixels already in window ARGB8888 order; returns `None` if count != `width * height`
    /// (e.g. a truncated conversion).
    pub fn new(width: i32, height: i32, pixels: Vec<u32>) -> Option<Self> {
        let wanted = usize::try_from(width.max(0)).ok()? * usize::try_from(height.max(0)).ok()?;
        (wanted > 0 && pixels.len() == wanted).then_some(Self {
            width,
            height,
            pixels,
        })
    }

    pub const fn width(&self) -> i32 {
        self.width
    }

    pub const fn height(&self) -> i32 {
        self.height
    }

    /// Every pixel, row by row from the top left.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Every pixel, row by row from the top left, for an app that keeps a
    /// picture type of its own and should not copy a whole film to fill it.
    pub fn into_pixels(self) -> Vec<u32> {
        self.pixels
    }

    /// Row `y` slice between `first` and `last`, or `&[]` if out of bounds. Used by reductions to
    /// read a validated run without per-pixel bounds checks.
    #[must_use]
    pub fn span(&self, y: i32, first: i32, last: i32) -> &[u32] {
        let (Ok(y), Ok(width)) = (usize::try_from(y), usize::try_from(self.width)) else {
            return &[];
        };
        let Some(start) = y.checked_mul(width) else {
            return &[];
        };
        let Some(row) = self.pixels.get(start..start.saturating_add(width)) else {
            return &[];
        };
        let (Ok(first), Ok(last)) = (usize::try_from(first), usize::try_from(last)) else {
            return &[];
        };
        row.get(first..last).unwrap_or(&[])
    }

    /// One pixel, or nothing where the picture does not reach.
    pub fn pixel(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return 0;
        }
        let index = usize::try_from(y).unwrap_or(0) * usize::try_from(self.width).unwrap_or(0)
            + usize::try_from(x).unwrap_or(0);
        self.pixels.get(index).copied().unwrap_or(0)
    }

    /// Pads with transparent pixels to a square of the longer side so square tile renderers do not
    /// squeeze non-square images, or returns `self` if square. Any odd remainder pixel goes
    /// after/below the image.
    #[must_use]
    pub fn squared(self) -> Self {
        if self.width == self.height {
            return self;
        }
        // A picture is never empty, so both sides are whole and positive.
        let side = self.width.max(self.height);
        let edge = side as usize;
        let left = ((side - self.width) / 2) as usize;
        let top = ((side - self.height) / 2) as usize;
        let mut pixels = vec![0; edge * edge];
        for (y, row) in self.pixels.chunks_exact(self.width as usize).enumerate() {
            let start = (top + y) * edge + left;
            pixels[start..start + row.len()].copy_from_slice(row);
        }
        Self {
            width: side,
            height: side,
            pixels,
        }
    }

    /// Downscales to fit `max_width` by `max_height` keeping aspect ratio (rounded, >= 1px), or
    /// returns `self` if it fits. Uses opacity-weighted averaging matching `Canvas::picture` so
    /// transparent borders do not wash out edges.
    #[must_use]
    pub fn fitted_within(self, max_width: i32, max_height: i32) -> Self {
        if max_width <= 0 || max_height <= 0 {
            return self;
        }
        if self.width <= max_width && self.height <= max_height {
            return self;
        }
        let (width, height) = fitted_size((self.width, self.height), (max_width, max_height));
        self.reduced_to(width, height)
    }

    /// Averages down to exactly `width` by `height`, each at least 1 and no
    /// larger than the picture's own.
    fn reduced_to(self, width: i32, height: i32) -> Self {
        if (width, height) == (self.width, self.height) {
            return self;
        }
        let span = |at: i32, small: i32, large: i32| {
            let from = i64::from(at) * i64::from(large) / i64::from(small);
            let to = (i64::from(at) + 1) * i64::from(large) / i64::from(small);
            (from as i32, (to as i32).max(from as i32 + 1).min(large))
        };
        let mut pixels = Vec::with_capacity((width as usize) * (height as usize));
        for y in 0..height {
            let (top, bottom) = span(y, height, self.height);
            for x in 0..width {
                let (left, right) = span(x, width, self.width);
                let (mut red, mut green, mut blue, mut opacity, mut counted) =
                    (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
                for row in top..bottom {
                    for pixel in self.span(row, left, right).iter().copied() {
                        let alpha = u64::from(pixel >> 24);
                        red += u64::from((pixel >> 16) & 0xff) * alpha;
                        green += u64::from((pixel >> 8) & 0xff) * alpha;
                        blue += u64::from(pixel & 0xff) * alpha;
                        opacity += alpha;
                        counted += 1;
                    }
                }
                pixels.push(if opacity == 0 || counted == 0 {
                    0
                } else {
                    let channel = |sum: u64| ((sum + opacity / 2) / opacity).min(255) as u32;
                    let alpha = ((opacity + counted / 2) / counted).min(255) as u32;
                    (alpha << 24) | (channel(red) << 16) | (channel(green) << 8) | channel(blue)
                });
            }
        }
        Self {
            width,
            height,
            pixels,
        }
    }
}

/// The size a picture of `size` is reduced to so that it fits within `most`,
/// keeping its shape: its own size when it fits already.
fn fitted_size((width, height): (i32, i32), most: (i32, i32)) -> (i32, i32) {
    if width <= most.0 && height <= most.1 {
        return (width, height);
    }
    let ratio = (f64::from(most.0) / f64::from(width)).min(f64::from(most.1) / f64::from(height));
    let side = |edge: i32| ((f64::from(edge) * ratio).round() as i32).max(1);
    (side(width), side(height))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Png,
    Jpeg,
    Gif,
    Bmp,
    Ico,
    WebP,
}

impl Format {
    /// How many bytes from the start of a file [`Format::of`] needs to tell
    /// every format read here apart, with room to spare: a bitmap's header
    /// size ends at byte 18 and an icon's first directory entry at byte 22.
    pub const PREFIX: usize = 64;

    pub const ALL: [Self; 6] = [
        Self::Png,
        Self::Jpeg,
        Self::Gif,
        Self::Bmp,
        Self::Ico,
        Self::WebP,
    ];

    /// Lower-cased extensions without dots, usual one first, for file-panel filters (`decode`
    /// itself sniffs bytes).
    pub const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Png => &["png"],
            Self::Jpeg => &["jpg", "jpeg", "jpe", "jfif"],
            Self::Gif => &["gif"],
            Self::Bmp => &["bmp", "dib"],
            Self::Ico => &["ico"],
            Self::WebP => &["webp"],
        }
    }

    /// How many of a file's first bytes [`Format::of`] asks: given at least
    /// these, or the whole file when it is shorter, its answer is the same as
    /// for the whole file. The longest question is ICO's directory entry.
    pub(crate) const SIGNATURE_BYTES: usize = {
        let longest = [
            PNG_SIGNATURE.len(),
            WEBP_SIGNATURE_BYTES,
            bmp::LOOKS_LIKE_BYTES,
            ico::LOOKS_LIKE_BYTES,
        ];
        let mut most = 0;
        let mut at = 0;
        while at < longest.len() {
            if longest[at] > most {
                most = longest[at];
            }
            at += 1;
        }
        most
    };

    /// Detects format from leading bytes, or `None` if unrecognized. Short signatures (BMP `BM`,
    /// ICO) also check header fields so text starting with "BM" is not misread as a broken bitmap.
    pub fn of(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(&PNG_SIGNATURE) {
            Some(Self::Png)
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            Some(Self::Jpeg)
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if bytes.len() >= WEBP_SIGNATURE_BYTES
            && bytes.starts_with(b"RIFF")
            && &bytes[8..WEBP_SIGNATURE_BYTES] == b"WEBP"
        {
            Some(Self::WebP)
        } else if bmp::looks_like(bytes) {
            Some(Self::Bmp)
        } else if ico::looks_like(bytes) {
            Some(Self::Ico)
        } else {
            None
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Bmp => "BMP",
            Self::Ico => "ICO",
            Self::WebP => "WebP",
        }
    }
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// A WebP file's `RIFF`, its length and `WEBP`.
const WEBP_SIGNATURE_BYTES: usize = 12;

// The prefix a file is first read for must hold every byte [`Format::of`]
// asks, or a bitmap or icon would be refused as no picture.
const _: () = assert!(Format::PREFIX >= Format::SIGNATURE_BYTES);

/// Every file ending a picture read here goes by, PNG's first: what an
/// **Open** panel offers when an app opens every picture [`decode`] reads.
pub fn extensions() -> impl Iterator<Item = &'static str> {
    Format::ALL
        .into_iter()
        .flat_map(|format| format.extensions().iter().copied())
}

/// Why bytes failed to decode; separated so apps distinguish size/memory refusals, truncated
/// transfers, and non-picture responses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unreadable {
    /// Not one of the formats read here — or, from one format's own reader,
    /// not that format.
    NotAPicture,
    /// The picture states a size past the reader's limits. Always refused
    /// from the header, before anything was allocated for it.
    TooLarge {
        width: u32,
        height: u32,
    },
    /// The encoded first picture needs more bytes than the caller permits.
    TooManyBytes {
        limit: u64,
    },
    Truncated,
    Unsupported(String),
    Damaged(String),
    /// The machine has no room for a picture the limits allowed.
    OutOfMemory,
    /// Decoding the picture needs more memory than is free. Refused before
    /// the memory is allocated, or when the allocation itself was refused.
    NeedsMemory(Shortfall),
    /// Private temporary picture storage is unavailable or an I/O operation failed.
    Storage(String),
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAPicture => write!(formatter, "that is not a picture this app reads"),
            Self::TooLarge { width, height } => write!(
                formatter,
                "the picture is {width} by {height} pixels, which is larger than this app holds"
            ),
            Self::TooManyBytes { .. } => {
                write!(formatter, "the picture needs more data than this app reads")
            }
            Self::Truncated => write!(formatter, "the picture ends before all of it arrived"),
            Self::Unsupported(what) => {
                write!(
                    formatter,
                    "the picture uses {what}, which this app does not read"
                )
            }
            Self::Damaged(how) => write!(formatter, "the picture is damaged: {how}"),
            Self::Storage(reason) => {
                write!(formatter, "temporary picture storage failed: {reason}")
            }
            Self::OutOfMemory => {
                write!(formatter, "there is not enough memory to hold the picture")
            }
            Self::NeedsMemory(shortfall) => shortfall.fmt(formatter),
        }
    }
}

impl std::error::Error for Unreadable {}

impl From<Shortfall> for Unreadable {
    fn from(shortfall: Shortfall) -> Self {
        Self::NeedsMemory(shortfall)
    }
}

/// Separates cooperative cancellation from `E` so callers can quietly discard stale work while
/// keeping real request errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CancellableError<E> {
    Cancelled,
    Failed(E),
}

impl<E: std::fmt::Display> std::fmt::Display for CancellableError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("the picture read was cancelled"),
            Self::Failed(error) => error.fmt(formatter),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for CancellableError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Cancelled => None,
            Self::Failed(error) => Some(error),
        }
    }
}

/// Borrow the owner's query and remember an observed cancellation, including
/// when a best-effort metadata reader absorbs the adapter's I/O error.
pub(super) struct ReadCheck<'a> {
    query: &'a dyn Fn() -> bool,
    observed: std::cell::Cell<bool>,
}

impl<'a> ReadCheck<'a> {
    pub(super) fn new(query: &'a dyn Fn() -> bool) -> Self {
        Self {
            query,
            observed: std::cell::Cell::new(false),
        }
    }

    pub(super) fn check<E>(&self) -> Result<(), CancellableError<E>> {
        if self.observed.get() || (self.query)() {
            self.observed.set(true);
            Err(CancellableError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Inspect cancellation after the operation even when it returned an error.
    pub(super) fn finish<T, E>(&self, result: Result<T, E>) -> Result<T, CancellableError<E>> {
        self.check()?;
        result.map_err(CancellableError::Failed)
    }
}

/// Decodes any supported format; animated GIF/WebP yield only the first frame (use `gif::animation`
/// for all GIF frames). Errors if unrecognized, past `limits`, or invalid.
pub fn decode(bytes: &[u8], limits: Limits) -> Result<Picture, Unreadable> {
    match decode_cancellable(bytes, limits, &|| false) {
        Ok(picture) => Ok(picture),
        Err(CancellableError::Failed(error)) => Err(error),
        Err(CancellableError::Cancelled) => unreachable!("this decoder is never cancelled"),
    }
}

/// Like `decode`, checking borrowed `cancelled` between codec and orientation stages (already
/// running steps finish before cancellation is observed).
pub fn decode_cancellable(
    bytes: &[u8],
    limits: Limits,
    cancelled: &impl Fn() -> bool,
) -> Result<Picture, CancellableError<Unreadable>> {
    decode_checked(bytes, limits, &ReadCheck::new(cancelled))
}

pub(super) fn decode_checked(
    bytes: &[u8],
    limits: Limits,
    check: &ReadCheck<'_>,
) -> Result<Picture, CancellableError<Unreadable>> {
    check.check()?;
    let format = check.finish(Format::of(bytes).ok_or(Unreadable::NotAPicture))?;
    let picture = check.finish(decode_format(format, bytes, limits))?;
    let orientation =
        orientation::read(&mut std::io::Cursor::new(bytes), format, bytes.len() as u64);
    check.check()?;
    check.finish(orientation.apply(picture))
}

/// The pixels as the file stores them, before any orientation.
fn decode_format(format: Format, bytes: &[u8], limits: Limits) -> Result<Picture, Unreadable> {
    match format {
        Format::Png => png(bytes, limits),
        Format::Jpeg => jpeg::decode(bytes, limits),
        Format::Gif => gif::decode(bytes, limits),
        Format::Bmp => bmp::decode(bytes, limits),
        Format::Ico => ico::decode(bytes, limits),
        Format::WebP => webp::decode(bytes, limits),
    }
}

/// A picture made no larger than it is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fitted {
    pub picture: Picture,
    /// How wide and how tall the picture in the file is, the way up it is
    /// meant to be seen.
    pub original: (i32, i32),
}

/// Decodes a picture to fit within `edge` both ways, keeping its shape and never enlarging it.
/// A JPEG is read at the smallest [`jpeg::Reduction`] that still covers that size, and every
/// picture is turned the way up its camera held it after it was made small, so neither step
/// touches the pixels of the full picture. `limits` apply to the size the file states, and
/// `cancelled` is asked between the steps as in [`decode_cancellable`].
pub fn decode_fitted(
    bytes: &[u8],
    limits: Limits,
    edge: i32,
    cancelled: &impl Fn() -> bool,
) -> Result<Fitted, CancellableError<Unreadable>> {
    let check = ReadCheck::new(cancelled);
    check.check()?;
    let edge = edge.max(1);
    let format = check.finish(Format::of(bytes).ok_or(Unreadable::NotAPicture))?;
    let (picture, stated) = if format == Format::Jpeg {
        let (width, height) = check.finish(jpeg::size(bytes))?;
        check.finish(self::check(width, height, limits))?;
        // `check` allowed both edges, so both are whole `i32`s.
        let stated = (width as i32, height as i32);
        let wanted = fitted_size(stated, (edge, edge));
        let reduction =
            jpeg::Reduction::covering(width, height, (wanted.0 as u32, wanted.1 as u32));
        let picture = check.finish(jpeg::decode_reduced(bytes, limits, reduction))?;
        (picture, stated)
    } else {
        let picture = check.finish(decode_format(format, bytes, limits))?;
        let stated = (picture.width, picture.height);
        (picture, stated)
    };
    let (width, height) = fitted_size(stated, (edge, edge));
    let picture = picture.reduced_to(width, height);
    let orientation =
        orientation::read(&mut std::io::Cursor::new(bytes), format, bytes.len() as u64);
    check.check()?;
    Ok(Fitted {
        picture: check.finish(orientation.apply(picture))?,
        original: orientation.dimensions(stated.0, stated.1),
    })
}

#[cfg(test)]
#[path = "picture/cancellation_tests.rs"]
mod cancellation_tests;

#[cfg(test)]
#[path = "picture/fitted_tests.rs"]
mod fitted_tests;

#[cfg(test)]
#[path = "picture/admission_tests.rs"]
mod admission_tests;

/// Format and dimensions read from the header alone without decoding pixels; errors if unrecognized
/// or truncated before the size.
pub fn size(bytes: &[u8]) -> Result<(Format, u32, u32), Unreadable> {
    let format = Format::of(bytes).ok_or(Unreadable::NotAPicture)?;
    let (width, height) = match format {
        Format::Png => png_size(bytes)?,
        Format::Jpeg => jpeg::size(bytes)?,
        Format::Gif => gif::size(bytes)?,
        Format::Bmp => bmp::size(bytes)?,
        Format::Ico => ico::size(bytes)?,
        Format::WebP => webp::size(bytes)?,
    };
    Ok((format, width, height))
}

/// A PNG as a picture, retaining per-pixel alpha from its colour key.
fn png(bytes: &[u8], limits: Limits) -> Result<Picture, Unreadable> {
    let (width, height) = png_size(bytes)?;
    check(width, height, limits)?;
    let (width, height, pixels) = png_shown(bytes, width, height, limits)?;
    finished(width, height, pixels)
}

/// A PNG of the size [`check`] allowed, decoded once the memory it needs is
/// free: alone, or as an icon's entry.
pub(crate) fn png_shown(
    bytes: &[u8],
    width: u32,
    height: u32,
    limits: Limits,
) -> Result<(u32, u32, Vec<u32>), Unreadable> {
    memory::admit(
        Some((width, height)),
        memory::png(bytes, bytes.len() as u64, width, height),
    )?;
    let decoded = crate::png::decode_shown(bytes, limits).map_err(Unreadable::Damaged)?;
    if (decoded.0, decoded.1) != (width, height) {
        return Err(Unreadable::Damaged(format!(
            "it decoded to a different size than {width} by {height}"
        )));
    }
    Ok(decoded)
}

/// The size in a PNG's header chunk, which the format requires to come first.
fn png_size(bytes: &[u8]) -> Result<(u32, u32), Unreadable> {
    if !bytes.starts_with(&PNG_SIGNATURE) {
        return Err(Unreadable::NotAPicture);
    }
    let header = bytes.get(8..24).ok_or(Unreadable::Truncated)?;
    if &header[4..8] != b"IHDR" {
        return Err(Unreadable::Damaged(
            "its first chunk is not its header".to_owned(),
        ));
    }
    let edge = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().expect("four"));
    Ok((edge(8), edge(12)))
}

/// Refuses zero-pixel sizes (`Damaged`) or sizes past `limits` or `Picture` (`i32`) addressing
/// bounds (`TooLarge`) before allocation.
pub fn check(width: u32, height: u32, limits: Limits) -> Result<(), Unreadable> {
    if width == 0 || height == 0 {
        return Err(Unreadable::Damaged(format!(
            "it says it is {width} by {height} pixels"
        )));
    }
    let pixels = u64::from(width) * u64::from(height);
    if width > limits.max_edge
        || height > limits.max_edge
        || pixels > limits.max_pixels
        || i32::try_from(width).is_err()
        || i32::try_from(height).is_err()
        || usize::try_from(pixels).is_err()
    {
        return Err(Unreadable::TooLarge { width, height });
    }
    Ok(())
}

/// Allocates `width * height` pixels filled with `fill` for a `check`-allowed size; returns
/// `NeedsMemory` if free memory is insufficient or `OutOfMemory` if unaddressable.
pub fn canvas(width: u32, height: u32, fill: u32) -> Result<Vec<u32>, Unreadable> {
    let count = usize::try_from(u64::from(width) * u64::from(height))
        .map_err(|_| Unreadable::OutOfMemory)?;
    let mut pixels = Vec::new();
    memory::reserve(&mut pixels, count, Some((width, height)))?;
    pixels.resize(count, fill);
    Ok(pixels)
}

/// Wraps decoded pixels of a `check`-allowed size; returns `Damaged` if length != `width * height`
/// (a reader bug rather than bad file).
pub fn finished(width: u32, height: u32, pixels: Vec<u32>) -> Result<Picture, Unreadable> {
    let (Ok(across), Ok(down)) = (i32::try_from(width), i32::try_from(height)) else {
        return Err(Unreadable::TooLarge { width, height });
    };
    Picture::new(across, down, pixels).ok_or_else(|| {
        Unreadable::Damaged(format!(
            "it decoded to a different size than {width} by {height}"
        ))
    })
}

/// Packs straight-alpha channels into one pixel of a [`Picture`].
pub const fn argb(red: u8, green: u8, blue: u8, alpha: u8) -> u32 {
    ((alpha as u32) << 24) | ((red as u32) << 16) | ((green as u32) << 8) | blue as u32
}

#[cfg(test)]
mod tests {
    use super::{argb, check, decode, size, Format, Limits, Picture, Shortfall, Unreadable};

    const ROOMY: Limits = Limits {
        max_edge: 4096,
        max_pixels: 4096 * 4096,
    };

    #[test]
    fn a_format_is_read_from_the_bytes_and_a_lookalike_is_not_one() {
        assert_eq!(Format::of(b"\x89PNG\r\n\x1a\n...."), Some(Format::Png));
        assert_eq!(Format::of(&[0xff, 0xd8, 0xff, 0xe0]), Some(Format::Jpeg));
        assert_eq!(Format::of(b"GIF89a\x01\x00"), Some(Format::Gif));
        assert_eq!(Format::of(b"GIF87a\x01\x00"), Some(Format::Gif));
        assert_eq!(
            Format::of(b"RIFF\x10\x00\x00\x00WEBPVP8L"),
            Some(Format::WebP)
        );
        // A WAVE file is a RIFF file too, and no picture.
        assert_eq!(Format::of(b"RIFF\x10\x00\x00\x00WAVEfmt "), None);
        // Two letters are not a bitmap, nor four bytes an icon.
        assert_eq!(Format::of(b"BM, said the text file, and stopped."), None);
        assert_eq!(Format::of(&[0, 0, 1, 0]), None);
        assert_eq!(Format::of(b""), None);
        assert_eq!(Format::Jpeg.name(), "JPEG");
    }

    #[test]
    fn bytes_that_are_no_picture_are_refused_as_such() {
        for bytes in [
            b"not a picture at all".as_slice(),
            &[0_u8; 64],
            b"<html><body>404</body></html>",
        ] {
            assert_eq!(decode(bytes, ROOMY), Err(Unreadable::NotAPicture));
            assert_eq!(size(bytes), Err(Unreadable::NotAPicture));
        }
        // A signature with nothing behind it is a picture that did not
        // arrive, which is a different answer.
        assert!(decode(b"\x89PNG\r\n\x1a\n", ROOMY).is_err());
        assert_eq!(size(b"\x89PNG\r\n\x1a\n"), Err(Unreadable::Truncated));
    }

    #[test]
    fn a_png_header_past_the_limits_is_refused_with_its_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png.extend_from_slice(&40_000_u32.to_be_bytes());
        png.extend_from_slice(&40_000_u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(size(&png), Ok((Format::Png, 40_000, 40_000)));
        assert_eq!(
            decode(&png, ROOMY),
            Err(Unreadable::TooLarge {
                width: 40_000,
                height: 40_000
            })
        );
    }

    #[test]
    fn a_png_reads_into_a_picture_of_its_own_colours() {
        let mut rgba = Vec::new();
        for index in 0..6_u8 {
            rgba.extend_from_slice(&[index * 40, 200, 30, 255 - index]);
        }
        let file = crate::png::encode(3, 2, &rgba).expect("it encodes");
        let picture = decode(&file, ROOMY).expect("it decodes");
        assert_eq!((picture.width(), picture.height()), (3, 2));
        assert_eq!(picture.pixel(2, 1), argb(200, 200, 30, 250));
        assert_eq!(picture.pixels().len(), 6);
    }

    #[test]
    fn limits_refuse_an_edge_and_a_total_and_never_an_allowed_size() {
        let limits = Limits {
            max_edge: 100,
            max_pixels: 1000,
        };
        assert_eq!(check(100, 10, limits), Ok(()));
        assert_eq!(
            check(101, 1, limits),
            Err(Unreadable::TooLarge {
                width: 101,
                height: 1
            })
        );
        assert_eq!(
            check(50, 50, limits),
            Err(Unreadable::TooLarge {
                width: 50,
                height: 50
            })
        );
        assert!(matches!(check(0, 5, limits), Err(Unreadable::Damaged(_))));
        // Past what a picture can address, whatever the caller allowed.
        let boundless = Limits {
            max_edge: u32::MAX,
            max_pixels: u64::MAX,
        };
        assert!(matches!(
            check(u32::MAX, 1, boundless),
            Err(Unreadable::TooLarge { .. })
        ));
    }

    #[test]
    fn every_refusal_reads_as_a_sentence() {
        for refusal in [
            Unreadable::NotAPicture,
            Unreadable::TooLarge {
                width: 9,
                height: 9,
            },
            Unreadable::TooManyBytes { limit: 64 },
            Unreadable::Truncated,
            Unreadable::Unsupported("arithmetic coding".to_owned()),
            Unreadable::Damaged("its rows run short".to_owned()),
            Unreadable::OutOfMemory,
            Unreadable::NeedsMemory(Shortfall {
                size: Some((9, 9)),
                needed: 1 << 34,
                free: Some(1 << 30),
            }),
        ] {
            let sentence = refusal.to_string();
            assert!(sentence.starts_with("th"), "{sentence}");
        }
        assert!(Unreadable::TooLarge {
            width: 12,
            height: 34
        }
        .to_string()
        .contains("12 by 34"));
    }

    fn plain(width: i32, height: i32, pixel: impl Fn(i32, i32) -> u32) -> Picture {
        let pixels = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| pixel(x, y))
            .collect();
        Picture::new(width, height, pixels).expect("a picture")
    }

    #[test]
    fn a_picture_that_fits_is_left_as_it_is() {
        let picture = plain(30, 20, |x, y| argb(x as u8, y as u8, 0, 255));
        assert_eq!(picture.clone().fitted_within(30, 20), picture);
        assert_eq!(picture.clone().fitted_within(1200, 900), picture);
    }

    #[test]
    fn a_large_picture_is_reduced_to_fit_keeping_its_shape() {
        let picture = plain(
            8,
            4,
            |x, _| if x % 2 == 0 { 0xff00_0000 } else { 0xffff_ffff },
        );
        let fitted = picture.fitted_within(4, 4);
        assert_eq!((fitted.width(), fitted.height()), (4, 2));
        assert_eq!(fitted.pixel(0, 0), 0xff80_8080);
        let wide = plain(2400, 900, |_, _| 0xff12_3456).fitted_within(1200, 900);
        assert_eq!((wide.width(), wide.height()), (1200, 450));
        assert_eq!(wide.pixel(600, 200), 0xff12_3456);
        let thin = plain(3000, 1, |_, _| 0xff00_0000).fitted_within(1200, 900);
        assert_eq!((thin.width(), thin.height()), (1200, 1));
    }

    #[test]
    fn a_squared_picture_keeps_its_shape_in_transparent_room() {
        let wide = plain(4, 2, |x, y| argb(x as u8, y as u8, 7, 255));
        let squared = wide.clone().squared();
        assert_eq!((squared.width(), squared.height()), (4, 4));
        for x in 0..4 {
            assert_eq!(squared.pixel(x, 0), 0, "room above at {x}");
            assert_eq!(squared.pixel(x, 1), wide.pixel(x, 0));
            assert_eq!(squared.pixel(x, 2), wide.pixel(x, 1));
            assert_eq!(squared.pixel(x, 3), 0, "room below at {x}");
        }
        // A tall one is centred across, its odd remainder after it.
        let tall = plain(2, 5, |_, _| 0xff11_2233).squared();
        assert_eq!((tall.width(), tall.height()), (5, 5));
        assert_eq!(tall.pixel(0, 2), 0);
        assert_eq!(tall.pixel(1, 2), 0xff11_2233);
        assert_eq!(tall.pixel(2, 2), 0xff11_2233);
        assert_eq!(tall.pixel(3, 2), 0);
        assert_eq!(tall.pixel(4, 2), 0);
        let square = plain(3, 3, |x, _| argb(x as u8, 0, 0, 255));
        assert_eq!(square.clone().squared(), square);
    }

    #[test]
    fn every_format_read_here_is_offered_by_its_endings() {
        let endings: Vec<&str> = super::extensions().collect();
        assert_eq!(endings.first(), Some(&"png"), "PNG's own ending first");
        for ending in ["png", "jpg", "jpeg", "gif", "bmp", "ico", "webp"] {
            assert!(endings.contains(&ending), "{ending} is not offered");
        }
        for format in Format::ALL {
            assert!(!format.extensions().is_empty(), "{format:?} has no ending");
            for ending in format.extensions() {
                assert_eq!(*ending, ending.to_lowercase(), "{ending}");
                assert!(!ending.starts_with('.'), "{ending}");
            }
        }
        let mut sorted = endings.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), endings.len());
    }

    #[test]
    fn a_colour_keyed_picture_has_transparent_pixels_with_the_original_rgb() {
        let picture = decode(&keyed_truecolour(), ROOMY).unwrap();
        assert_eq!(picture.pixel(0, 0), argb(10, 20, 30, 0));
        assert_eq!(picture.pixel(1, 0), argb(200, 100, 50, 255));
    }

    /// A two-pixel truecolour PNG with a `tRNS` colour key, written by hand
    /// because the shared encoder never writes one.
    fn keyed_truecolour() -> Vec<u8> {
        use crate::png::{write_chunk, zlib_stream};
        let mut file = super::PNG_SIGNATURE.to_vec();
        let mut header = Vec::new();
        header.extend_from_slice(&2_u32.to_be_bytes());
        header.extend_from_slice(&1_u32.to_be_bytes());
        // Eight bits a sample, truecolour, no interlacing.
        header.extend_from_slice(&[8, 2, 0, 0, 0]);
        write_chunk(&mut file, b"IHDR", &header).expect("a header");
        write_chunk(&mut file, b"tRNS", &[0, 10, 0, 20, 0, 30]).expect("a key");
        // One row, unfiltered: the keyed colour, then another.
        let row = [0_u8, 10, 20, 30, 200, 100, 50];
        write_chunk(&mut file, b"IDAT", &zlib_stream(&row)).expect("the pixels");
        write_chunk(&mut file, b"IEND", &[]).expect("the end");
        file
    }

    #[test]
    fn transparent_room_does_not_wash_out_a_reduced_edge() {
        // Half the pixels are clear: the reduction keeps the colour of the
        // opaque half and halves only its opacity.
        let picture = plain(4, 2, |x, _| if x < 2 { 0xffc8_6420 } else { 0 });
        let fitted = picture.fitted_within(1, 1);
        assert_eq!((fitted.width(), fitted.height()), (1, 1));
        assert_eq!(fitted.pixel(0, 0), 0x80c8_6420);
        let clear = plain(4, 4, |_, _| 0).fitted_within(2, 2);
        assert_eq!(clear.pixel(1, 1), 0);
    }
}

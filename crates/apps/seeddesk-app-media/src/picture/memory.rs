//! Whether a picture fits in the memory that is free, asked before any of it
//! is allocated.
//!
//! Linux grants an allocation it cannot back — memory is overcommitted — and
//! the cost arrives only as the pages are filled: the whole desktop stalls
//! until the kernel ends some process. Asking for memory fallibly therefore
//! does not protect the machine from a picture that states an enormous size
//! in a few bytes. Before a reader allocates for a picture it estimates the
//! most memory the decode holds at once and compares it with `MemAvailable`
//! from `/proc/meminfo`: what the kernel can give without swapping. Swap does
//! not count, because a picture decoded into swap stalls the desktop as
//! surely. This is no limit on pictures: a machine with the memory free opens
//! any picture its format can describe.
//!
//! The estimates, for a picture of `P` pixels, beside the encoded bytes the
//! caller already holds:
//!
//! - **PNG**: the concatenated compressed data (at most the file), with the
//!   inflated rows and their unfiltered copy together — twice the stored
//!   bytes, which is 8 bytes a pixel for 8-bit RGBA and 16 for 16-bit — or
//!   the unfiltered rows and the 4-byte output together, whichever is more
//!   ([`png`]).
//! - **JPEG**: decoded into memory, each component's coefficients at 2 bytes
//!   a sample while the scans are read, with one component's samples beside
//!   them as they are transformed, or every component's samples and the
//!   4-byte output, whichever is more: about 9 bytes a pixel for four full
//!   components ([`jpeg`]).
//! - **GIF**: the 4-byte screen frames are composed on and the 4-byte frame
//!   handed out ([`GIF_SCREEN`]); each patch's indices and their
//!   deinterlaced order are admitted as they are allocated.
//! - **BMP**: the 4-byte picture its rows are read straight into.
//! - **ICO**: whatever its PNG or BMP entry needs.
//! - **WebP**, by its coding ([`webp_lossy`], [`webp_lossless`]): a lossy
//!   picture holds its luma and halved colour planes, 384 bytes for every 16
//!   by 16 block with a few more of per-block state, beside the 4-byte
//!   output — about 5.5 bytes a pixel — and an alpha plane of one byte a
//!   pixel, or of the most a lossless picture holds when the alpha is
//!   compressed. A lossless picture is asked about once the transforms in
//!   front of its pixels are read, for what they say it holds: their own
//!   data, its 4-byte pixels at the width they are coded at, and the larger
//!   of the map of which prefix codes each area uses, held while the pixels
//!   are read, and a second 4-byte copy of the picture, made only when a
//!   palette is undone. A picture with no transforms and one set of codes
//!   costs its 4 bytes a pixel. At most — every transform and the finest
//!   maps, each a quarter byte a pixel — it is under 9 bytes a pixel
//!   ([`webp_lossless_most`]). The sets of prefix codes a lossless picture
//!   names are admitted when they are read.
//!
//! Each allocation of a whole picture is also admitted on its own as it is
//! made ([`reserve`]), so a step the estimate did not foresee is still
//! measured against what is free at that moment.

pub use seeddesk_app_storage::memory::*;

pub const GIF_SCREEN: u64 = 8;

/// About how many bytes decoding a PNG of `width` by `height` holds at once,
/// besides the file itself, whose first bytes are `header` and which is
/// `encoded` bytes long: see the module's description.
pub(crate) fn png(header: &[u8], encoded: u64, width: u32, height: u32) -> u64 {
    // The bit depth and colour type follow the size in the header; a header
    // too short to say costs as much as the deepest picture.
    let (depth, colour) = (
        u64::from(header.get(24).copied().unwrap_or(16)),
        header.get(25).copied().unwrap_or(6),
    );
    let channels = match colour {
        2 => 3,
        4 => 2,
        6 => 4,
        _ => 1,
    };
    let row = (u64::from(width) * channels * depth).div_ceil(8) + 1;
    let stored = row.saturating_mul(u64::from(height));
    let shown = pixels(width, height).saturating_mul(4);
    encoded.saturating_add(stored.saturating_mul(2).max(stored.saturating_add(shown)))
}

/// About how many bytes decoding a JPEG holds at once, given how many
/// samples each of its components has once padded to whole blocks: see the
/// module's description.
pub(crate) fn jpeg(width: u32, height: u32, samples: impl Iterator<Item = u64> + Clone) -> u64 {
    let all = samples.clone().fold(0_u64, u64::saturating_add);
    let largest = samples.max().unwrap_or(0);
    let shown = pixels(width, height).saturating_mul(4);
    all.saturating_mul(2)
        .saturating_add(largest)
        .max(all.saturating_add(shown))
}

/// About how many bytes a picture of `format` stated in its first bytes
/// needs to be decoded once a file of `length` bytes is read in whole: the
/// file, and the decode's own estimate.
pub(crate) fn whole_file(
    format: super::Format,
    prefix: &[u8],
    width: u32,
    height: u32,
    length: u64,
) -> u64 {
    use super::Format;
    let decode = match format {
        Format::Png => png(prefix, length, width, height),
        // GIF and WebP are streamed rather than read whole; their decodes
        // are admitted as they go.
        Format::Gif | Format::WebP | Format::Jpeg | Format::Bmp | Format::Ico => {
            pixels(width, height).saturating_mul(4)
        }
    };
    length.saturating_add(decode)
}

/// Peak decode bytes for lossless WebP after transforms: transform data (`held`),
/// `coded_width`-wide pixels, and max(`codes` prefix-code map, palette-unpack copy when `indexed`).
pub(crate) fn webp_lossless(
    width: u32,
    height: u32,
    coded_width: u32,
    held: u64,
    codes: u64,
    indexed: bool,
) -> u64 {
    let copy = if indexed {
        pixels(width, height).saturating_mul(4)
    } else {
        0
    };
    held.saturating_add(pixels(coded_width, height).saturating_mul(4))
        .saturating_add(codes.max(copy))
}

/// The most decoding a lossless WebP picture can hold at once, whatever its
/// transforms: for a stream whose transforms are not read yet.
pub(crate) fn webp_lossless_most(width: u32, height: u32) -> u64 {
    // A map has one 4-byte entry for every block of at least 4 by 4 pixels.
    let map = u64::from(width.div_ceil(4)) * u64::from(height.div_ceil(4)) * 4;
    pixels(width, height)
        .saturating_mul(8)
        .saturating_add(map.saturating_mul(3))
}

/// About how many bytes decoding a lossy WebP picture holds at once, with
/// no alpha channel, a stored one, or a compressed one (`Some(true)`): see
/// the module's description.
pub(crate) fn webp_lossy(width: u32, height: u32, alpha: Option<bool>) -> u64 {
    let blocks = u64::from(width.div_ceil(16)) * u64::from(height.div_ceil(16));
    let planes = blocks.saturating_mul(384 + 16);
    let alpha = match alpha {
        None => 0,
        Some(false) => pixels(width, height),
        Some(true) => pixels(width, height).saturating_add(webp_lossless_most(width, height)),
    };
    planes
        .saturating_add(pixels(width, height).saturating_mul(4))
        .saturating_add(alpha)
}

pub(crate) fn pixels(width: u32, height: u32) -> u64 {
    u64::from(width) * u64::from(height)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_webp_costs_what_its_own_coding_holds() {
        let pixels = 6_000 * 6_000;
        // An opaque lossy photograph: its planes and its output, under six
        // bytes a pixel rather than the most any coding could hold.
        let opaque = webp_lossy(6_000, 6_000, None);
        assert_eq!(opaque, 375 * 375 * 400 + 4 * pixels);
        assert!(opaque < 6 * pixels);
        assert_eq!(webp_lossy(6_000, 6_000, Some(false)), opaque + pixels);
        assert_eq!(
            webp_lossy(6_000, 6_000, Some(true)),
            opaque + pixels + webp_lossless_most(6_000, 6_000)
        );
        assert_eq!(
            webp_lossless_most(6_000, 6_000),
            8 * pixels + 3 * 1_500 * 1_500 * 4
        );
        assert!(webp_lossless_most(6_000, 6_000) < 9 * pixels);
        // A lossless picture with no transforms and one set of prefix codes
        // holds its pixels alone.
        assert_eq!(webp_lossless(6_000, 6_000, 6_000, 0, 0, false), 4 * pixels);
        // A map of code areas is held while the pixels are read...
        let map = 1_500 * 1_500 * 4;
        assert_eq!(
            webp_lossless(6_000, 6_000, 6_000, 0, map, false),
            4 * pixels + map
        );
        // ...and a palette's indexes, two to a byte, are undone into a
        // second copy after the map is gone.
        assert_eq!(
            webp_lossless(6_000, 6_000, 3_000, 64, map, true),
            64 + 2 * pixels + 4 * pixels
        );
        // Every transform and the finest maps stay within the most.
        assert!(
            webp_lossless(6_000, 6_000, 6_000, 2 * map, map, true)
                <= webp_lossless_most(6_000, 6_000)
        );
    }

    #[test]
    fn a_png_costs_its_rows_twice_or_its_rows_and_output() {
        let header = |depth: u8, colour: u8| {
            let mut bytes = vec![0; 26];
            bytes[24] = depth;
            bytes[25] = colour;
            bytes
        };
        // 8-bit RGBA, 100 by 100: rows of 401 bytes twice, plus the file.
        assert_eq!(png(&header(8, 6), 26, 100, 100), 26 + 2 * 401 * 100);
        // 8-bit grey: the rows and the 4-byte output are more.
        assert_eq!(png(&header(8, 0), 26, 100, 100), 26 + 101 * 100 + 40_000);
        // 16-bit RGBA: 16 bytes a pixel.
        assert_eq!(png(&header(16, 6), 26, 100, 100), 26 + 2 * 801 * 100);
    }
}

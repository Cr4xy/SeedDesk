//! Do not pre-upscale images: detector and recognizer already rescale internally, so 2x upscaling
//! only adds stair-stepping and reduced measured accuracy (0.96 vs 0.99).

use seeddesk_app_media::picture::{self, Limits, Unreadable};
use seeddesk_app_services::regional;

/// Top-down 8-bit RGB (3 bytes/pixel), matching the recognizer input layout directly to avoid
/// another pixel pass.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// A picture describes itself by its size and never by its pixels: those are
/// somebody's copied screen, and a failing test that printed them would put a
/// screenful of private content in a test log.
impl std::fmt::Debug for Picture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Picture({} by {})", self.width, self.height)
    }
}

/// The smallest a picture may be and still hold writing. Below this there is
/// nothing a detector could find a line in, and refusing says so plainly
/// instead of reporting an empty reading.
const MIN_EDGE: u32 = 8;

/// Pixel cap for the in-memory path to prevent decompression bombs; larger images use indexed disk
/// storage. Must stay aligned with engine::MAX_PREPARED_PIXELS.
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// What the shared reader is asked to hold: any shape, up to that many pixels.
/// Which shapes the engine reads is decided by `engine::DetectorInput::admit`.
const LIMITS: Limits = Limits {
    max_edge: u32::MAX,
    max_pixels: MAX_PIXELS,
};

/// Sniffs format from bytes rather than trusting clipboard MIME labels. Composites straight alpha
/// onto a contrasting white/black matte chosen from visible pixels so alpha-only lettering
/// survives.
pub fn decode(encoded: &[u8]) -> Result<Picture, String> {
    let decoded = picture::decode(encoded, LIMITS).map_err(decode_error)?;
    let width = decoded.width().unsigned_abs();
    let height = decoded.height().unsigned_abs();
    validate_size(width, height)?;
    let mut rgb = Vec::new();
    rgb.try_reserve_exact(decoded.pixels().len() * 3)
        .map_err(|_| "there is not enough memory to read the picture".to_owned())?;
    let mut matte = Matte::default();
    for &pixel in decoded.pixels() {
        matte.observe(pixel);
    }
    for &pixel in decoded.pixels() {
        rgb.extend_from_slice(&matte.rgb(pixel));
    }
    Ok(Picture { width, height, rgb })
}

/// Keep the existing source-format errors identical on both storage paths.
pub(crate) fn decode_error(refusal: Unreadable) -> String {
    match refusal {
        Unreadable::NotAPicture => "the bytes are not a picture this program can read".to_owned(),
        Unreadable::TooLarge { width, height } => format!(
            "the picture is {width} by {height} pixels, which is more than this program reads",
            height = regional::integer(height),
            width = regional::integer(width)
        ),
        other => format!("the picture could not be decoded: {other}"),
    }
}

pub(crate) fn validate_size(width: u32, height: u32) -> Result<(), String> {
    if width < MIN_EDGE || height < MIN_EDGE {
        return Err(format!(
            "the picture is {width} by {height} pixels, too small to hold writing",
            height = regional::integer(height),
            width = regional::integer(width)
        ));
    }
    Ok(())
}

/// One global matte, chosen before sampling any detector region or text line.
/// The sums fit every addressable raster, including ones stored on disk.
#[derive(Default)]
pub(crate) struct Matte {
    transparent: bool,
    alpha_sum: u128,
    luma_sum: u128,
}

impl Matte {
    pub(crate) fn from_sums(pixels: u64, alpha_sum: u128, luma_sum: u128) -> Self {
        Self {
            transparent: alpha_sum != u128::from(pixels) * 255,
            alpha_sum,
            luma_sum,
        }
    }

    pub(crate) fn observe(&mut self, pixel: u32) {
        let alpha = u128::from(pixel >> 24);
        self.transparent |= alpha != 255;
        let red = u128::from((pixel >> 16) & 255);
        let green = u128::from((pixel >> 8) & 255);
        let blue = u128::from(pixel & 255);
        let luma = (54 * red + 183 * green + 19 * blue) >> 8;
        self.alpha_sum += alpha;
        self.luma_sum += alpha * luma;
    }

    pub(crate) fn rgb(&self, pixel: u32) -> [u8; 3] {
        let channels = [(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8];
        if self.transparent {
            let matte = if self.luma_sum <= 128 * self.alpha_sum {
                255
            } else {
                0
            };
            let alpha = pixel >> 24;
            channels.map(|channel| {
                ((u32::from(channel) * alpha + matte * (255 - alpha) + 127) / 255) as u8
            })
        } else {
            channels
        }
    }
}

/// Reads header dimensions without decoding pixels; untrusted hint only—decode() is authoritative
/// on true raster size.
pub fn stated_size(encoded: &[u8]) -> Option<(u32, u32)> {
    picture::size(encoded)
        .ok()
        .map(|(_, width, height)| (width, height))
}

#[cfg(test)]
mod tests {
    use super::{decode, Matte};

    #[test]
    fn the_global_matte_keeps_the_existing_threshold_and_integer_compositing() {
        for (visible, expected) in [(0xff80_8080, [127, 127, 127]), (0xff81_8181, [0, 0, 0])] {
            let mut matte = Matte::default();
            matte.observe(visible);
            matte.observe(0x0000_0000);
            assert_eq!(matte.rgb(0x8000_0000), expected);
        }
        let mut matte = Matte::default();
        for pixel in [0xff00_0000, 0x0000_0000, 0x00ff_ffff] {
            matte.observe(pixel);
        }
        assert_eq!(matte.rgb(0x80ff_0000), [255, 127, 127]);
    }

    #[test]
    fn matte_sums_do_not_wrap_for_rasters_larger_than_a_memory_allocation() {
        let alpha_sum = u128::from(u64::MAX);
        let matte = Matte {
            transparent: true,
            alpha_sum,
            luma_sum: 129 * alpha_sum,
        };
        assert_eq!(matte.rgb(0x0000_0000), [0, 0, 0]);
    }

    #[test]
    fn accumulated_raster_statistics_choose_the_same_matte_as_pixel_observation() {
        for pixels in [
            [0xff12_3456, 0xffab_cdef, 0xff00_0000],
            [0x0000_0000, 0x8012_3456, 0xffff_ffff],
            [0x0012_3456, 0x00ab_cdef, 0x00ff_ffff],
        ] {
            let mut observed = Matte::default();
            for pixel in pixels {
                observed.observe(pixel);
            }
            let accumulated =
                Matte::from_sums(pixels.len() as u64, observed.alpha_sum, observed.luma_sum);
            for pixel in pixels {
                assert_eq!(accumulated.rgb(pixel), observed.rgb(pixel));
            }
        }
    }

    fn colours() -> Vec<u8> {
        (0..64u8)
            .flat_map(|index| [index * 4, 255 - index * 3, (index % 8) * 30])
            .collect()
    }

    #[test]
    fn a_png_reaches_the_recognizer_byte_for_byte() {
        let rgb = colours();
        let rgba: Vec<u8> = rgb
            .chunks_exact(3)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
            .collect();
        let png = seeddesk_app_media::png::encode(8, 8, &rgba).expect("it encodes");
        let picture = decode(&png).expect("it decodes");
        assert_eq!((picture.width, picture.height), (8, 8));
        assert_eq!(picture.rgb, rgb);
    }

    #[test]
    fn alpha_only_glyphs_keep_their_shape_on_a_white_matte() {
        let mut rgba = [0, 0, 0, 0].repeat(64);
        rgba[3] = 255;
        rgba[7] = 128;
        let png = seeddesk_app_media::png::encode(8, 8, &rgba).expect("it encodes");
        let first = decode(&png).expect("it decodes").rgb;
        assert_eq!(&first[..9], &[0, 0, 0, 127, 127, 127, 255, 255, 255]);
        rgba[3] = 0;
        rgba[11] = 255;
        let png = seeddesk_app_media::png::encode(8, 8, &rgba).expect("it encodes");
        assert_ne!(first, decode(&png).expect("it decodes").rgb);
    }

    #[test]
    fn white_glyphs_keep_their_shape_on_a_black_matte() {
        let mut rgba = [0, 0, 0, 0].repeat(64);
        rgba[..8].copy_from_slice(&[255, 255, 255, 255, 255, 255, 255, 128]);
        let png = seeddesk_app_media::png::encode(8, 8, &rgba).expect("it encodes");
        let rgb = decode(&png).expect("it decodes").rgb;
        assert_eq!(&rgb[..9], &[255, 255, 255, 128, 128, 128, 0, 0, 0]);
    }

    #[test]
    fn hidden_colours_do_not_choose_or_change_the_matte() {
        for colour in [[0, 0, 0, 0], [12, 34, 56, 0], [255, 255, 255, 0]] {
            let png =
                seeddesk_app_media::png::encode(8, 8, &colour.repeat(64)).expect("it encodes");
            assert_eq!(
                decode(&png).expect("it decodes").rgb,
                [255, 255, 255].repeat(64)
            );
        }
    }

    #[test]
    fn a_photograph_and_a_bitmap_are_read_as_well() {
        let argb = vec![0xff40_80c0; 16 * 8];
        let jpeg = seeddesk_app_media::picture::jpeg::encode(16, 8, &argb, 95).expect("it encodes");
        let picture = decode(&jpeg).expect("a JPEG decodes");
        assert_eq!((picture.width, picture.height), (16, 8));
        for pixel in picture.rgb.chunks_exact(3) {
            for (channel, wanted) in pixel.iter().zip([0x40, 0x80, 0xc0]) {
                assert!(channel.abs_diff(wanted) <= 4, "{pixel:?}");
            }
        }
        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&(54 + 8 * 8 * 3_u32).to_le_bytes());
        bmp.extend_from_slice(&[0, 0, 0, 0]);
        bmp.extend_from_slice(&54_u32.to_le_bytes());
        bmp.extend_from_slice(&40_u32.to_le_bytes());
        bmp.extend_from_slice(&8_i32.to_le_bytes());
        bmp.extend_from_slice(&8_i32.to_le_bytes());
        bmp.extend_from_slice(&1_u16.to_le_bytes());
        bmp.extend_from_slice(&24_u16.to_le_bytes());
        bmp.extend_from_slice(&[0; 24]);
        let rgb = colours();
        for row in (0..8).rev() {
            for pixel in rgb[row * 24..(row + 1) * 24].chunks_exact(3) {
                bmp.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
            }
        }
        let picture = decode(&bmp).expect("a bitmap decodes");
        assert_eq!(picture.rgb, rgb);
    }
}

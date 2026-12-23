//! Decodes PNG, JPEG, GIF, BMP, ICO, and WebP via `seeddesk_app_media::picture` (sniffed by bytes,
//! not extension).
//! Encodes PNG only to match SeedDesk clipboard/screen-capture expectations and preserve alpha.

use crate::exports::Encoding;
use crate::image::{Image, MAX_DIMENSION};
use crate::messages::{self, Notice};
use seeddesk_app_media::{picture, png};
use std::path::Path;

fn unsupported(detail: String) -> Notice {
    messages::detail(
        "The picture uses an unsupported format feature.",
        &[],
        detail,
    )
}

/// Dimension/pixel limits match Paint's coordinates (`MAX_DIMENSION`) and allocation cap
/// (`isize::MAX / 4`); actual reads are further gated by a pre-allocation free-memory check.
const LIMITS: png::Limits = png::Limits {
    max_edge: MAX_DIMENSION as u32,
    max_pixels: (isize::MAX as u64) / 4,
};

/// Read a regular file, streaming the first animation frame.
#[cfg(test)]
pub fn read(path: &Path) -> Result<Image, Notice> {
    read_at(path, path, &|| false).unwrap_or_else(|| unreachable!("this read is never cancelled"))
}

/// Reads from `at` (e.g. a storage-admission descriptor path) while naming user-chosen `path` in
/// errors.
/// Polls `cancelled` between file read and decode, returning `None` if aborted.
pub fn read_at(
    at: &Path,
    path: &Path,
    cancelled: &impl Fn() -> bool,
) -> Option<Result<Image, Notice>> {
    use seeddesk_app_storage::saved::Why;
    let decoded = match picture::read_user_file_for_editing_cancellable(at, LIMITS, cancelled) {
        Ok(decoded) => decoded,
        Err(picture::CancellableError::Cancelled) => return None,
        Err(picture::CancellableError::Failed(Why::NeedsMemory(shortfall))) => {
            return Some(Err(crate::image::needs_memory(&shortfall)));
        }
        Err(picture::CancellableError::Failed(error)) => {
            let (key, detail) = match error {
                Why::TooLarge { .. } => (
                    "The picture file is too large to open in Paint.",
                    path.display().to_string(),
                ),
                Why::NotRegular => ("Choose a regular picture file.", path.display().to_string()),
                Why::NotThisDocument(reason) => (
                    "The file does not contain a picture Paint can open.",
                    reason,
                ),
                other => (
                    "The picture file could not be read.",
                    format!("{}:\n{other}", path.display()),
                ),
            };
            return Some(Err(messages::detail(key, &[], detail)));
        }
    };
    Some(Image::from_argb(
        decoded.width(),
        decoded.height(),
        decoded.into_pixels(),
    ))
}

pub fn read_extensions() -> impl Iterator<Item = &'static str> {
    picture::extensions()
}

pub const WRITTEN_EXTENSION: &str = "png";

pub fn decode(bytes: &[u8]) -> Result<Image, Notice> {
    let picture = picture::decode(bytes, LIMITS).map_err(decoding_error)?;
    Image::from_argb(picture.width(), picture.height(), picture.into_pixels())
}

fn decoding_error(refusal: picture::Unreadable) -> Notice {
    use picture::Unreadable;
    match refusal {
        Unreadable::NotAPicture => messages::plain("That is not a picture Paint can open."),
        Unreadable::TooLarge { width, height } => messages::notice(
            "The picture is {width} × {height} pixels, which is larger than Paint holds.",
            &[
                ("width", &width.to_string()),
                ("height", &height.to_string()),
            ],
        ),
        Unreadable::TooManyBytes { .. } => {
            messages::plain("The picture needs more data than Paint can read.")
        }
        Unreadable::Truncated => messages::plain("The picture ends before all of it arrived."),
        Unreadable::Unsupported(detail) => unsupported(detail),
        Unreadable::Damaged(detail) => messages::detail("The picture is damaged.", &[], detail),
        Unreadable::OutOfMemory => {
            messages::plain("There is not enough memory to hold the picture.")
        }
        Unreadable::NeedsMemory(shortfall) => crate::image::needs_memory(&shortfall),
        Unreadable::Storage(detail) => {
            messages::detail("The picture file could not be read.", &[], detail)
        }
    }
}

pub fn encode(image: &Image) -> Result<Vec<u8>, Notice> {
    let width =
        u32::try_from(image.width()).map_err(|_| messages::plain("that picture is too wide"))?;
    let height =
        u32::try_from(image.height()).map_err(|_| messages::plain("that picture is too tall"))?;
    png::write_argb(width, height, image.argb()).map_err(|unwritable| match unwritable {
        png::Unwritable::NeedsMemory(shortfall) => crate::image::needs_memory(&shortfall),
        png::Unwritable::Other(error) => {
            messages::detail("The picture could not be encoded as PNG.", &[], error)
        }
    })
}

/// Why a picture of this size cannot be a JPEG at all, whose format has no room for longer edges.
pub fn jpeg_refusal(width: i32, height: i32) -> Option<Notice> {
    (u16::try_from(width).is_err() || u16::try_from(height).is_err()).then(|| {
        unsupported("JPEG dimensions cannot exceed 65535 pixels on either side.".to_owned())
    })
}

/// An explicit lossy copy, transparency laid over its background. Saving stays PNG and lossless.
pub fn encode_jpeg(image: &Image, encoding: Encoding) -> Result<Vec<u8>, Notice> {
    if let Some(refusal) = jpeg_refusal(image.width(), image.height()) {
        return Err(refusal);
    }
    picture::jpeg::write_with_background(
        image.width() as u32,
        image.height() as u32,
        image.argb(),
        encoding.quality.clamp(1, 100),
        encoding.background,
    )
    .map_err(|unwritable| match unwritable {
        png::Unwritable::NeedsMemory(shortfall) => crate::image::needs_memory(&shortfall),
        png::Unwritable::Other(error) => unsupported(error),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Rect;
    use crate::image::{Coverage, Paint};

    const RED: u32 = 0xffff_0000;
    const HALF_BLUE: u32 = 0x8000_00ff;
    const PLAIN: Encoding = Encoding {
        quality: 85,
        background: [255; 3],
    };

    fn drawn() -> Image {
        let mut image = Image::new(37, 23, crate::image::WHITE).expect("a picture");
        image
            .fill(Rect::new(4, 4, 10, 10), RED, Paint::Replace)
            .unwrap();
        image
            .fill(Rect::new(20, 2, 6, 18), HALF_BLUE, Paint::Replace)
            .unwrap();
        image
            .cover(
                &Coverage::of_feathered_path(&[(0.0, 0.0), (36.0, 22.0)], 2.0, 0.0),
                0xff00_8000,
                Paint::Over,
            )
            .unwrap();
        image
    }

    #[test]
    fn a_file_written_by_another_program_reads_the_way_it_was_written() {
        // Uses `icon.png` because an external compressor wrote it with dynamic Huffman tables
        // (which the shared encoder never emits), exercising that decoder path.
        let bytes = std::fs::read("icon.png").expect("the app's icon is beside its source");
        let icon = decode(&bytes).expect("and it decodes");
        assert_eq!((icon.width(), icon.height()), (128, 128));
        assert_eq!(
            icon.pixel(0, 0),
            crate::image::TRANSPARENT,
            "its corner is clear"
        );
        assert_eq!(icon.pixel(64, 64) >> 24, 0xff, "and its middle is not");
    }

    #[test]
    fn a_picture_written_and_read_again_is_the_same_picture() {
        let image = drawn();
        let file = encode(&image).expect("a picture encodes");
        let read = decode(&file).expect("and reads back");
        assert_eq!(read, image, "every pixel, alpha included");
    }

    #[test]
    fn encoding_holds_no_second_copy_of_the_pixels_and_names_a_shortage_of_memory() {
        use seeddesk_app_media::picture::memory::{largest_attempt, with_free};
        // Smooth enough that the file itself stays far smaller than the picture.
        let image = Image::new(1_000, 1_000, RED).unwrap();
        let pixels = image.argb().len() as u64 * 4;
        with_free(Some(1 << 30), || {
            encode(&image).unwrap();
            assert!(largest_attempt() < pixels, "{}", largest_attempt());
        });
        with_free(Some(1 << 30), || {
            encode_jpeg(&image, PLAIN).unwrap();
            assert!(largest_attempt() < pixels, "{}", largest_attempt());
        });
        for refused in [
            with_free(Some(0), || encode(&image)),
            with_free(Some(0), || encode_jpeg(&image, PLAIN)),
        ] {
            let trouble = refused.expect_err("no memory is free");
            assert!(trouble.contains("needs about"), "{trouble}");
        }
    }

    #[test]
    fn a_jpeg_lays_transparency_over_the_colour_asked_for() {
        let clear = Image::new(16, 16, crate::image::TRANSPARENT).unwrap();
        for (background, shown) in [([255; 3], crate::image::WHITE), ([0, 0, 255], 0xff00_00ff)] {
            let file = encode_jpeg(
                &clear,
                Encoding {
                    quality: 95,
                    background,
                },
            )
            .unwrap();
            let read = decode(&file).unwrap().pixel(8, 8);
            for shift in [0, 8, 16] {
                let channel = |colour: u32| (colour >> shift & 0xff) as i32;
                assert!((channel(read) - channel(shown)).abs() <= 2, "{read:#x}");
            }
        }
        let wide = Image::new(65_536, 1, RED).unwrap();
        assert!(encode_jpeg(&wide, PLAIN)
            .expect_err("no JPEG is that wide")
            .contains("65535"));
    }

    #[test]
    fn a_storage_failure_is_read_trouble_and_keeps_its_detail() {
        use seeddesk_app_services::regional::Language;

        let problem = "scratch write failed: no space left\n{width}";
        let error = decoding_error(picture::Unreadable::Storage(problem.to_owned()));
        let crate::messages::Notice::Detail(heading, detail) = error else {
            panic!("storage trouble must retain its detail: {error:?}");
        };
        assert_eq!(detail, problem);
        assert_eq!(
            heading.render(Language::English).unwrap(),
            "The picture file could not be read."
        );
        assert_eq!(
            heading.render(Language::German).unwrap(),
            "Die Bilddatei konnte nicht gelesen werden."
        );
    }

    #[test]
    fn every_picture_the_shared_reader_reads_opens_as_the_picture_it_holds() {
        // A bitmap, which no part of Paint writes: two pixels on one row,
        // stored bottom-up as blue, green, red.
        let mut bitmap = Vec::from(*b"BM");
        bitmap.extend_from_slice(&62_u32.to_le_bytes());
        bitmap.extend_from_slice(&[0; 4]);
        bitmap.extend_from_slice(&54_u32.to_le_bytes());
        bitmap.extend_from_slice(&40_u32.to_le_bytes());
        bitmap.extend_from_slice(&2_i32.to_le_bytes());
        bitmap.extend_from_slice(&1_i32.to_le_bytes());
        bitmap.extend_from_slice(&1_u16.to_le_bytes());
        bitmap.extend_from_slice(&24_u16.to_le_bytes());
        bitmap.extend_from_slice(&[0; 24]);
        bitmap.extend_from_slice(&[0, 0, 255, 255, 0, 0, 0, 0]);
        let read = decode(&bitmap).expect("a bitmap opens");
        assert_eq!((read.width(), read.height()), (2, 1));
        assert_eq!(read.pixel(0, 0), RED);
        assert_eq!(read.pixel(1, 0), 0xff00_00ff);
        let error = decode(b"just some words").expect_err("no picture");
        assert!(error.contains("not a picture"), "{error}");
    }

    #[test]
    fn the_open_panel_offers_every_format_and_paint_writes_one() {
        let endings: Vec<&str> = read_extensions().collect();
        for ending in ["png", "jpg", "jpeg", "gif", "bmp", "ico", "webp"] {
            assert!(endings.contains(&ending), "{ending} cannot be opened");
        }
        assert_eq!(endings.first(), Some(&WRITTEN_EXTENSION));
    }

    #[test]
    fn a_long_picture_round_trips_without_an_edge_policy() {
        let image = Image::new(8193, 1, HALF_BLUE).unwrap();
        assert_eq!(decode(&encode(&image).unwrap()).unwrap(), image);
    }

    #[test]
    fn a_picture_larger_than_paint_holds_is_refused_before_it_is_read() {
        let mut file = encode(&drawn()).expect("a picture encodes");
        let width = (MAX_DIMENSION as u32 + 1).to_be_bytes();
        file[16..20].copy_from_slice(&width);
        let error = decode(&file).expect_err("too wide");
        assert!(error.contains("larger than"), "{error}");
    }
}

#[cfg(test)]
#[path = "format_tests.rs"]
mod file_tests;

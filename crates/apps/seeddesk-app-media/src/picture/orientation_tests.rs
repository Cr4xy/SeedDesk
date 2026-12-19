use super::*;
use crate::{picture, png};
use std::io::Cursor;
const LIMITS: picture::Limits = picture::Limits {
    max_edge: 1024,
    max_pixels: 1024 * 1024,
};
fn metadata(tag: u16, little: bool) -> Vec<u8> {
    let word = |v: u16| {
        if little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    };
    let long = |v: u32| {
        if little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    };
    let mut bytes = if little {
        b"II".to_vec()
    } else {
        b"MM".to_vec()
    };
    bytes.extend(word(42));
    bytes.extend(long(8));
    bytes.extend(word(1));
    bytes.extend(word(0x112));
    bytes.extend(word(3));
    bytes.extend(long(1));
    bytes.extend(word(tag));
    bytes.extend([0; 6]);
    bytes
}
fn jpeg_metadata(bytes: &[u8], metadata: &[u8]) -> Vec<u8> {
    let mut tagged = bytes[..2].to_vec();
    tagged.extend([0xff, 0xe1]);
    tagged.extend(((metadata.len() + 8) as u16).to_be_bytes());
    tagged.extend(b"Exif\0\0");
    tagged.extend(metadata);
    tagged.extend(&bytes[2..]);
    tagged
}
fn png_metadata(bytes: &[u8], metadata: &[u8]) -> Vec<u8> {
    let mut chunk = b"eXIf".to_vec();
    chunk.extend(metadata);
    let mut crc = !0_u32;
    for byte in &chunk {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    let mut tagged = bytes[..33].to_vec();
    tagged.extend((metadata.len() as u32).to_be_bytes());
    tagged.extend(chunk);
    tagged.extend((!crc).to_be_bytes());
    tagged.extend(&bytes[33..]);
    tagged
}
#[test]
fn all_eight_orientations_have_exact_asymmetric_pixel_order() {
    let source = Picture::new(3, 2, vec![1, 2, 3, 4, 5, 6]).unwrap();
    let expected = [
        (3, 2, vec![1, 2, 3, 4, 5, 6]),
        (3, 2, vec![3, 2, 1, 6, 5, 4]),
        (3, 2, vec![6, 5, 4, 3, 2, 1]),
        (3, 2, vec![4, 5, 6, 1, 2, 3]),
        (2, 3, vec![1, 4, 2, 5, 3, 6]),
        (2, 3, vec![4, 1, 5, 2, 6, 3]),
        (2, 3, vec![6, 3, 5, 2, 4, 1]),
        (2, 3, vec![3, 6, 2, 5, 1, 4]),
    ];
    for (index, (width, height, pixels)) in expected.into_iter().enumerate() {
        let orientation = Orientation::from_tag(index as u16 + 1).unwrap();
        let result = orientation.apply(source.clone()).unwrap();
        assert_eq!(
            (result.width(), result.height(), result.into_pixels()),
            (width, height, pixels)
        );
    }
}
#[test]
fn jpeg_and_png_import_apply_both_endian_tags_once_before_export() {
    let directory = crate::test_support::Directory::new("oriented-pictures");
    let pixels = vec![
        0xffff_0000,
        0xff00_ff00,
        0xff00_00ff,
        0xffff_ffff,
        0xff00_0000,
        0xff80_8040,
    ];
    let jpeg = picture::jpeg::encode(3, 2, &pixels, 95).unwrap();
    let rgba: Vec<u8> = pixels
        .iter()
        .flat_map(|pixel| [(*pixel >> 16) as u8, (*pixel >> 8) as u8, *pixel as u8, 255])
        .collect();
    let png = png::encode(3, 2, &rgba).unwrap();
    for little in [true, false] {
        for tag in 1..=8 {
            for (format, bytes) in [(Format::Jpeg, &jpeg), (Format::Png, &png)] {
                let orientation = Orientation::from_tag(tag).unwrap();
                let expected = orientation
                    .apply(picture::decode(bytes, LIMITS).unwrap())
                    .unwrap();
                let meta = metadata(tag, little);
                let tagged = if format == Format::Jpeg {
                    jpeg_metadata(bytes, &meta)
                } else {
                    png_metadata(bytes, &meta)
                };
                assert_eq!(picture::decode(&tagged, LIMITS).unwrap(), expected);
                directory.write("photo", &tagged);
                assert_eq!(
                    picture::read_user_file_for_editing(&directory.join("photo"), LIMITS).unwrap(),
                    expected
                );
                let rgba: Vec<_> = expected
                    .pixels()
                    .iter()
                    .flat_map(|p| {
                        [
                            (*p >> 16) as u8,
                            (*p >> 8) as u8,
                            *p as u8,
                            (*p >> 24) as u8,
                        ]
                    })
                    .collect();
                let saved =
                    png::encode(expected.width() as u32, expected.height() as u32, &rgba).unwrap();
                assert_eq!(
                    picture::decode(&saved, LIMITS).unwrap(),
                    expected,
                    "export does not rotate again"
                );
            }
        }
    }
}
#[test]
fn streaming_webp_import_reads_orientation_after_the_first_frame() {
    let directory = crate::test_support::Directory::new("oriented-webp");
    let bytes = include_bytes!("../../fixtures/webp-lossless.webp");
    let original = picture::decode(bytes, LIMITS).unwrap();
    let expected = Orientation::Clockwise.apply(original).unwrap();
    let mut tagged = bytes.to_vec();
    let meta = metadata(6, true);
    tagged.extend(b"EXIF");
    tagged.extend((meta.len() as u32).to_le_bytes());
    tagged.extend(meta);
    let length = (tagged.len() - 8) as u32;
    tagged[4..8].copy_from_slice(&length.to_le_bytes());
    assert_eq!(picture::decode(&tagged, LIMITS).unwrap(), expected);
    directory.write("photo.webp", tagged);
    let path = directory.join("photo.webp");
    assert_eq!(
        picture::read_user_file_for_editing(&path, LIMITS).unwrap(),
        expected
    );
    assert_eq!(
        picture::read_for_editing(&path, LIMITS, 100_000).unwrap(),
        expected
    );
}
#[test]
fn malformed_metadata_stays_inside_its_chunk_and_never_follows_ifd_links() {
    for little in [true, false] {
        let mut meta = metadata(6, little);
        for length in 0..meta.len() {
            let tagged = jpeg_metadata(&[0xff, 0xd8, 0xff, 0xd9], &meta[..length]);
            let actual = read(&mut Cursor::new(&tagged), Format::Jpeg, tagged.len() as u64);
            assert_eq!(
                actual,
                if length >= 22 {
                    Orientation::Clockwise
                } else {
                    Orientation::Normal
                }
            );
        }
        meta[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        let tagged = jpeg_metadata(&[0xff, 0xd8, 0xff, 0xd9], &meta);
        assert_eq!(
            read(&mut Cursor::new(&tagged), Format::Jpeg, tagged.len() as u64),
            Orientation::Normal
        );
    }
    for tag in [0, 9, u16::MAX] {
        let tagged = jpeg_metadata(&[0xff, 0xd8, 0xff, 0xd9], &metadata(tag, true));
        assert_eq!(
            read(&mut Cursor::new(&tagged), Format::Jpeg, tagged.len() as u64),
            Orientation::Normal
        );
    }
}

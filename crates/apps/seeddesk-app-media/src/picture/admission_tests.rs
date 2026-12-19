//! A picture is refused before it is allocated when decoding it needs more
//! memory than is free, whatever few bytes stated its size.
use super::bmp::tests::{info, palette};
use super::memory::{self, largest_attempt, with_free, Shortfall};
use super::{decode, Limits, Unreadable};

/// Every size the formats can state: only the memory refuses.
const BOUNDLESS: Limits = Limits {
    max_edge: u32::MAX,
    max_pixels: u64::MAX,
};
const GIB: u64 = 1 << 30;
/// Far less than any refused picture here, and more than the small
/// allocations made before one is refused.
const SMALL_ALLOCATION: u64 = 1 << 20;

fn shortfall(width: u32, height: u32, needed: u64, free: u64) -> Unreadable {
    Unreadable::NeedsMemory(Shortfall {
        size: Some((width, height)),
        needed,
        free: Some(free),
    })
}

/// A GIF whose screen is `screen` and whose one picture covers `patch`, with
/// a two-colour palette and no picture data at all: the format's readers
/// show such a picture in its first colour.
fn gif(screen: (u16, u16), patch: (u16, u16)) -> Vec<u8> {
    let mut file = b"GIF89a".to_vec();
    file.extend(screen.0.to_le_bytes());
    file.extend(screen.1.to_le_bytes());
    file.extend([0x80, 0, 0, 0xff, 0, 0, 0, 0, 0xff]);
    file.extend([0x2c, 0, 0, 0, 0]);
    file.extend(patch.0.to_le_bytes());
    file.extend(patch.1.to_le_bytes());
    file.extend([0, 2, 0, 0x3b]);
    file
}

#[test]
fn a_tiny_gif_stating_a_huge_screen_is_refused_before_it_is_allocated() {
    let file = gif((65_535, 65_535), (1, 1));
    assert!(file.len() < 40, "{} bytes", file.len());
    let pixels = 65_535_u64 * 65_535;
    let refused = with_free(Some(GIB), || {
        let refused = decode(&file, BOUNDLESS);
        assert!(
            largest_attempt() < SMALL_ALLOCATION,
            "{}",
            largest_attempt()
        );
        refused
    });
    assert_eq!(
        refused,
        Err(shortfall(65_535, 65_535, pixels * memory::GIF_SCREEN, GIB))
    );
}

#[test]
fn a_gif_patch_far_larger_than_its_screen_is_refused_before_it_is_allocated() {
    // The patch's data stops at once, which every reader fills in; the
    // filling is what would cost the memory.
    let file = gif((1, 1), (65_535, 65_535));
    let refused = with_free(Some(GIB), || {
        let refused = decode(&file, BOUNDLESS);
        assert!(
            largest_attempt() < SMALL_ALLOCATION,
            "{}",
            largest_attempt()
        );
        refused
    });
    assert_eq!(
        refused,
        Err(shortfall(65_535, 65_535, 65_535 * 65_535, GIB))
    );
}

#[test]
fn a_gif_that_fits_in_the_free_memory_is_read_and_one_that_does_not_is_refused() {
    let file = gif((1_500, 1_500), (1_500, 1_500));
    let needed = 1_500 * 1_500 * memory::GIF_SCREEN;
    let refused = with_free(Some(needed - 1), || decode(&file, BOUNDLESS));
    assert_eq!(refused, Err(shortfall(1_500, 1_500, needed, needed - 1)));
    let picture = with_free(Some(4 * needed), || decode(&file, BOUNDLESS)).expect("it fits");
    assert_eq!((picture.width(), picture.height()), (1_500, 1_500));
    assert_eq!(picture.pixel(1_499, 1_499), 0xffff_0000);
}

#[test]
fn a_tiny_run_length_bitmap_stating_a_huge_size_is_refused_before_it_is_allocated() {
    // Eight-bit runs, one colour, and a stream that ends the picture at once:
    // the rest would be filled in.
    let header = info(40_000, 40_000, 8, 1, 1);
    let colours = palette(&[0xff00_ff00]);
    let offset = (14 + header.len() + colours.len()) as u32;
    let mut file = b"BM".to_vec();
    file.extend((offset + 2).to_le_bytes());
    file.extend([0; 4]);
    file.extend(offset.to_le_bytes());
    file.extend(header);
    file.extend(colours);
    file.extend([0, 1]);
    let refused = with_free(Some(GIB), || {
        let refused = decode(&file, BOUNDLESS);
        assert!(
            largest_attempt() < SMALL_ALLOCATION,
            "{}",
            largest_attempt()
        );
        refused
    });
    assert_eq!(
        refused,
        Err(shortfall(40_000, 40_000, 40_000 * 40_000 * 4, GIB))
    );
    let mut small = file.clone();
    small[18..22].copy_from_slice(&4_i32.to_le_bytes());
    small[22..26].copy_from_slice(&3_i32.to_le_bytes());
    let picture = with_free(Some(GIB), || decode(&small, BOUNDLESS)).expect("a small bitmap");
    assert_eq!((picture.width(), picture.height()), (4, 3));
}

#[test]
fn a_tiny_jpeg_stating_a_huge_size_is_refused_before_it_is_allocated() {
    // A start, and a frame of three components with the usual halved
    // colour: nothing else.
    let mut file = vec![0xff, 0xd8, 0xff, 0xc0, 0, 17, 8];
    file.extend(65_535_u16.to_be_bytes());
    file.extend(65_535_u16.to_be_bytes());
    file.extend([3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    let refused = with_free(Some(GIB), || {
        let refused = decode(&file, BOUNDLESS);
        assert!(
            largest_attempt() < SMALL_ALLOCATION,
            "{}",
            largest_attempt()
        );
        refused
    });
    let Err(Unreadable::NeedsMemory(shortfall)) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(shortfall.size, Some((65_535, 65_535)));
    assert_eq!(shortfall.free, Some(GIB));
    // Halved colour is one and a half samples a pixel, held beside the
    // picture's own four bytes: past five bytes a pixel.
    assert!(
        shortfall.needed > 65_535 * 65_535 * 5,
        "{}",
        shortfall.needed
    );
}

#[test]
fn a_small_png_stating_a_huge_size_is_refused_before_it_is_inflated() {
    use crate::png::{write_chunk, zlib_stream};
    let mut file = super::PNG_SIGNATURE.to_vec();
    let mut header = Vec::new();
    header.extend(20_000_u32.to_be_bytes());
    header.extend(20_000_u32.to_be_bytes());
    header.extend([8, 6, 0, 0, 0]);
    write_chunk(&mut file, b"IHDR", &header).unwrap();
    write_chunk(&mut file, b"IDAT", &zlib_stream(&[0; 64])).unwrap();
    write_chunk(&mut file, b"IEND", &[]).unwrap();
    let needed = memory::png(&file, file.len() as u64, 20_000, 20_000);
    // Rows of 80,001 bytes, inflated and unfiltered side by side.
    assert_eq!(needed, file.len() as u64 + 2 * 80_001 * 20_000);
    let refused = with_free(Some(GIB), || {
        let refused = decode(&file, BOUNDLESS);
        assert!(
            largest_attempt() < SMALL_ALLOCATION,
            "{}",
            largest_attempt()
        );
        refused
    });
    assert_eq!(refused, Err(shortfall(20_000, 20_000, needed, GIB)));
}

#[test]
fn a_refused_picture_reads_as_a_sentence_naming_both_amounts() {
    let refused = with_free(Some(GIB), || {
        decode(&gif((65_535, 65_535), (1, 1)), BOUNDLESS).unwrap_err()
    });
    let sentence = refused.to_string();
    assert!(
        sentence.starts_with("the 65535 by 65535 picture needs about 34 GB of memory"),
        "{sentence}"
    );
    assert!(sentence.ends_with("but only 1.1 GB is free"), "{sentence}");
}

#[test]
fn a_png_stating_its_size_a_second_time_is_damaged_and_never_allocated() {
    use crate::png::{write_chunk, zlib_stream};
    let header = |side: u32| {
        let mut header = side.to_be_bytes().repeat(2);
        header.extend([8, 6, 0, 0, 0]);
        header
    };
    // A one-pixel picture is admitted, and a second header would make it
    // sixty thousand pixels a side.
    let mut file = super::PNG_SIGNATURE.to_vec();
    write_chunk(&mut file, b"IHDR", &header(1)).unwrap();
    write_chunk(&mut file, b"IHDR", &header(60_000)).unwrap();
    write_chunk(&mut file, b"IDAT", &zlib_stream(&[0; 5])).unwrap();
    write_chunk(&mut file, b"IEND", &[]).unwrap();
    let refused = with_free(Some(GIB), || {
        let refused = decode(&file, BOUNDLESS);
        assert!(
            largest_attempt() < SMALL_ALLOCATION,
            "{}",
            largest_attempt()
        );
        refused
    });
    assert_eq!(
        refused,
        Err(Unreadable::Damaged(
            "this PNG states its size twice".to_owned()
        ))
    );
}

#[test]
fn a_tiny_lossless_webp_stating_a_huge_size_is_refused_with_its_own_cost() {
    // VP8L 5-byte header (0x2f signature, (side-1) in 14-bit fields, no alpha, v0) plus 1 stream
    // byte (no transforms/colour cache, 1 prefix-code set, which determines its memory charge).
    let side = 16_383_u32;
    let stated = (side - 1) | ((side - 1) << 14);
    let mut lossless = vec![0x2f];
    lossless.extend(stated.to_le_bytes());
    lossless.push(0);
    let mut file = b"RIFF\0\0\0\0WEBPVP8L".to_vec();
    file.extend(6_u32.to_le_bytes());
    file.extend(&lossless);
    let length = u32::try_from(file.len() - 8).unwrap();
    file[4..8].copy_from_slice(&length.to_le_bytes());
    // Its 4 bytes a pixel come to just under a gibibyte; half of one is free.
    let refused = with_free(Some(GIB / 2), || {
        let refused = decode(&file, BOUNDLESS);
        assert!(
            largest_attempt() < SMALL_ALLOCATION,
            "{}",
            largest_attempt()
        );
        refused
    });
    assert_eq!(
        refused,
        Err(shortfall(
            side,
            side,
            memory::webp_lossless(side, side, side, 0, 0, false),
            GIB / 2
        ))
    );
}

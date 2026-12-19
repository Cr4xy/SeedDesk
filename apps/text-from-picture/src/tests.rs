//! What this program does to real pictures, on fixtures the tests draw.
//!
//! Nothing here carries a picture file. Each fixture is rendered from the
//! DejaVu face beside this app with the same rasterizer SeedDesk's own shell
//! draws text with, so the words a test expects back are written a few lines
//! above the picture they are read out of, and no test depends on a network or
//! on a photograph somebody once checked in.

use crate::{engine, picture};

// Never index the result: on 64-bit targets this shape wraps to 0 (accepted by RTen 0.26 for empty
// storage), so [1, 0, 0, 0] would read at offset 2^48 if overflow checks were bypassed.
#[test]
#[should_panic(expected = "with overflow")]
fn overflowing_tensor_shape_panics_with_a_static_layout() {
    let shape = std::hint::black_box([65_536usize; 4]);
    let tensor = rten_tensor::NdTensor::<u8, 4>::try_from_data(shape, Vec::new());
    let _ = std::hint::black_box(tensor);
}

#[test]
#[should_panic(expected = "with overflow")]
fn overflowing_tensor_shape_panics_with_a_dynamic_layout() {
    let shape = std::hint::black_box([65_536usize; 4]);
    let tensor = rten_tensor::Tensor::<u8>::try_from_data(&shape, Vec::new());
    let _ = std::hint::black_box(tensor);
}

/// Vendored monospace font chosen as the hardest of SeedDesk's three fonts for OCR because fixed
/// glyph spacing differs from proportional training text.
const FIXTURE_FONT: &[u8] = include_bytes!("../third-party/DejaVuSansMono.ttf");

/// Renders a black-on-white line PNG with generous margins required by the detector; pixels is the
/// rasterization size.
fn rendered_png(text: &str, pixels: f32) -> Vec<u8> {
    let (gray, width, height) = rendered_gray(text, pixels);
    let mut rgb = Vec::with_capacity(gray.len() * 3);
    for value in &gray {
        rgb.extend_from_slice(&[*value, *value, *value]);
    }
    encoded_png(&rgb, width, height)
}

fn rendered_gray(text: &str, pixels: f32) -> (Vec<u8>, u32, u32) {
    use seeddesk_text::text_layout::{fonts, raster, FontFace};
    let font = FontFace::from_bytes(fonts::identity(FIXTURE_FONT, 0), FIXTURE_FONT, 0)
        .expect("the vendored DejaVu face is a font");
    let margin = 24usize;
    let mut glyphs = Vec::new();
    let mut pen = 0f32;
    let mut top = 0i32;
    let mut bottom = 0i32;
    for character in text.chars() {
        let glyph = font.glyph_index(character).unwrap_or(0);
        let mask = raster::rasterize(&font, glyph, pixels).expect("a fixture glyph rasterizes");
        top = top.min(mask.top);
        bottom = bottom.max(mask.top + mask.height);
        let advance = mask.advance;
        glyphs.push((pen.round() as i32 + mask.left, mask));
        pen += advance;
    }
    let width = pen.ceil() as usize + margin * 2;
    let height = (bottom - top) as usize + margin * 2;
    let mut gray = vec![255u8; width * height];
    for (x, mask) in glyphs {
        let columns = usize::try_from(mask.width).expect("a glyph width is positive");
        for (index, coverage) in mask.mask.iter().enumerate() {
            let (row, column) = (index / columns, index % columns);
            let Ok(left) = usize::try_from(x + i32::try_from(column).expect("a column fits"))
            else {
                continue;
            };
            let Ok(placed) =
                usize::try_from(mask.top - top + i32::try_from(row).expect("a row fits"))
            else {
                continue;
            };
            let (px, py) = (left + margin, placed + margin);
            if px < width && py < height {
                let slot = &mut gray[py * width + px];
                *slot = (*slot).min(255 - coverage);
            }
        }
    }
    (
        gray,
        u32::try_from(width).expect("a fixture fits a u32"),
        u32::try_from(height).expect("a fixture fits a u32"),
    )
}

/// Minimal uncompressed 8-bit RGB PNG encoder using stored deflate blocks so test fixtures avoid
/// adding a PNG encoder crate dependency.
fn encoded_png(rgb: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut raw = Vec::with_capacity(rgb.len() + height as usize);
    for row in 0..height as usize {
        raw.push(0);
        let start = row * width as usize * 3;
        raw.extend_from_slice(&rgb[start..start + width as usize * 3]);
    }
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_chunk(&mut png, b"IHDR", &header);
    push_chunk(&mut png, b"IDAT", &stored_zlib(&raw));
    push_chunk(&mut png, b"IEND", &[]);
    png
}

fn push_chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend_from_slice(
        &u32::try_from(data.len())
            .expect("a chunk fits")
            .to_be_bytes(),
    );
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    png.extend_from_slice(&body);
    png.extend_from_slice(&crc32(&body).to_be_bytes());
}

fn stored_zlib(data: &[u8]) -> Vec<u8> {
    let mut stream = vec![0x78, 0x01];
    let mut rest = data;
    loop {
        let take = rest.len().min(0xFFFF);
        let last = u8::from(take == rest.len());
        stream.push(last);
        stream.extend_from_slice(&u16::try_from(take).expect("a block fits").to_le_bytes());
        stream.extend_from_slice(&(!u16::try_from(take).expect("a block fits")).to_le_bytes());
        stream.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
        if last == 1 {
            break;
        }
    }
    stream.extend_from_slice(&adler32(data).to_be_bytes());
    stream
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let carry = crc & 1;
            crc >>= 1;
            if carry != 0 {
                crc ^= 0xEDB8_8320;
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut low = 1u32;
    let mut high = 0u32;
    for byte in data {
        low = (low + u32::from(*byte)) % 65521;
        high = (high + low) % 65521;
    }
    (high << 16) | low
}

fn squeezed(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}

fn read_text(decoded: &picture::Picture) -> Result<String, String> {
    engine::Reader::new()?.read_text(decoded)
}

#[test]
fn the_writing_in_a_rendered_picture_is_what_comes_back() {
    let wanted = "Paste this into Notepad";
    let png = rendered_png(wanted, 22.0);
    let decoded = picture::decode(&png).expect("the rendered fixture decodes");
    let read = read_text(&decoded).expect("the rendered fixture is read");
    assert_eq!(
        squeezed(&read),
        squeezed(wanted),
        "the picture was read as {read:?}"
    );
}

#[test]
fn writing_at_the_size_a_screen_draws_it_is_still_read() {
    // The writing on a desktop is drawn at the size a person reads on a
    // screen, which is smaller than the scanned and photographed pages these
    // models were trained on.
    let wanted = "seeddesk 2026";
    let png = rendered_png(wanted, 13.0);
    let decoded = picture::decode(&png).expect("the small fixture decodes");
    let read = read_text(&decoded).expect("the small fixture is read");
    assert_eq!(
        squeezed(&read),
        squeezed(wanted),
        "the small picture was read as {read:?}"
    );
}

/// Exercises full 1920x1080 desktop screenshots with 15 px text: whole-picture pre-scaling breaks
/// this via the engine's scale normalization in ways a small canvas fixture misses.
#[test]
fn a_desktop_sized_picture_of_screen_sized_writing_is_read() {
    let wanted = "Paste this into Notepad";
    let png = desktop_png(wanted);
    let decoded = picture::decode(&png).expect("a desktop-sized fixture decodes");
    assert_eq!((decoded.width, decoded.height), (1920, 1080));
    let read = read_text(&decoded).expect("a desktop-sized fixture is read");
    assert_eq!(
        squeezed(&read),
        squeezed(wanted),
        "the desktop-sized picture was read as {read:?}"
    );
}

fn desktop_png(wanted: &str) -> Vec<u8> {
    let (line, line_width, line_height) = rendered_gray(wanted, 15.0);
    let (width, height) = (1920usize, 1080usize);
    let mut rgb = Vec::with_capacity(width * height * 3);
    for _ in 0..width * height {
        rgb.extend_from_slice(&[44, 46, 50]);
    }
    let (left, top) = (300usize, 260usize);
    for row in 0..line_height as usize {
        for column in 0..line_width as usize {
            let value = line[row * line_width as usize + column];
            let pixel = ((top + row) * width + left + column) * 3;
            rgb[pixel..pixel + 3].copy_from_slice(&[value, value, value]);
        }
    }
    encoded_png(
        &rgb,
        u32::try_from(width).expect("a screen fits"),
        u32::try_from(height).expect("a screen fits"),
    )
}

/// Measure the complete OCR pass, including loading both embedded models,
/// as each clipboard conversion does. Fixture rendering and PNG decoding
/// stay outside the timed operation; scale counts consecutive conversions.
fn measure_reading(png: &[u8], wanted: &str) {
    use seeddesk_app_storage::performance;

    let decoded = picture::decode(png).expect("the performance fixture decodes");
    let expected = squeezed(wanted);
    let reads = performance::scale();
    performance::measure(
        || {
            let mut characters = 0;
            for _ in 0..reads {
                let read = read_text(&decoded).expect("the performance fixture is read");
                assert_eq!(squeezed(&read), expected);
                characters += read.len() as u64;
            }
            characters
        },
        reads,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn read_a_rendered_line() {
    let wanted = "Paste this into Notepad";
    measure_reading(&rendered_png(wanted, 22.0), wanted);
}

#[test]
#[ignore = "opt-in performance workload"]
fn read_a_desktop_picture() {
    let wanted = "Paste this into Notepad";
    measure_reading(&desktop_png(wanted), wanted);
}

#[test]
fn a_picture_with_nothing_written_in_it_is_read_as_nothing() {
    let blank = vec![255u8; 200 * 120 * 3];
    let png = encoded_png(&blank, 200, 120);
    let decoded = picture::decode(&png).expect("a blank fixture decodes");
    let read = read_text(&decoded).expect("a blank picture is read rather than refused");
    assert!(
        read.trim().is_empty(),
        "a picture with nothing written in it was read as {read:?}"
    );
}

#[test]
fn bytes_that_are_not_a_picture_are_refused_rather_than_read() {
    for bytes in [
        b"not a picture at all".as_slice(),
        // A PNG signature with nothing behind it: the format is recognized and
        // the picture is not there, which is a different failure from bytes
        // that never claimed to be one.
        b"\x89PNG\r\n\x1a\n".as_slice(),
        &[0u8; 64],
    ] {
        assert!(
            picture::decode(bytes).is_err(),
            "bytes that are not a picture were accepted"
        );
    }
}

#[test]
fn a_picture_too_small_to_hold_writing_is_refused() {
    let tiny = vec![255u8; 4 * 4 * 3];
    let png = encoded_png(&tiny, 4, 4);
    let refusal = picture::decode(&png).expect_err("a four-pixel picture holds no writing");
    assert!(refusal.contains("too small"), "the refusal was {refusal:?}");
}

/// A PNG whose header states `width` by `height` and which holds sixteen
/// bytes of picture: anything refused on it was refused from the header,
/// because there are no pixels to decode or read.
fn stated_png(width: u32, height: u32) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_chunk(&mut png, b"IHDR", &header);
    push_chunk(&mut png, b"IDAT", &stored_zlib(&[0u8; 16]));
    push_chunk(&mut png, b"IEND", &[]);
    png
}

#[test]
fn the_in_memory_decoder_keeps_its_bound_and_large_conversion_uses_indexed_storage() {
    // A PNG header describing far more pixels than the encoded bytes could
    // ever produce. Refusing on the header is the point: a decoder that
    // allocated first would be doing exactly what the bound exists to prevent.
    let png = stated_png(40_000, 40_000);
    let refusal = picture::decode(&png).expect_err("a 1.6-gigapixel picture is refused");
    assert!(
        refusal.contains("more than this program reads"),
        "the refusal was {refusal:?}"
    );
    assert!(crate::needs_indexed_storage(detector(), &png));
}

fn detector() -> engine::DetectorInput {
    engine::Reader::new()
        .expect("the embedded models build")
        .detector()
}

fn longest_strips(detector: engine::DetectorInput) -> (u32, u32) {
    let along = |edge: u32| {
        u32::try_from(engine::MAX_PREPARED_PIXELS / u64::from(edge)).expect("a length fits a u32")
    };
    (along(detector.width), along(detector.height))
}

#[test]
fn the_detector_s_size_is_read_out_of_its_model() {
    // Pins the embedded detector dimensions because MAX_PREPARED_PIXELS was measured against this
    // model; updating the model requires re-measuring those bounds.
    assert_eq!(
        detector(),
        engine::DetectorInput {
            width: 600,
            height: 800
        }
    );
    assert_eq!(longest_strips(detector()), (111_848, 83_886));
}

#[test]
fn a_long_thin_picture_at_the_bound_is_read_and_one_pixel_past_it_is_refused() {
    let detector = detector();
    let (tallest, widest) = longest_strips(detector);
    let narrow = detector.width - 1;
    let low = detector.height - 1;
    for (width, height) in [(8, tallest), (narrow, tallest), (widest, 8), (widest, low)] {
        assert!(
            detector.prepared_pixels(width, height).expect("it counts")
                <= engine::MAX_PREPARED_PIXELS,
            "{width} by {height}"
        );
        detector
            .admit(width, height)
            .unwrap_or_else(|refusal| panic!("{width} by {height} was refused: {refusal}"));
    }
    for (width, height) in [(8, tallest + 1), (narrow, tallest + 1)] {
        let refusal = detector
            .admit(width, height)
            .expect_err("one pixel past the bound is refused");
        assert!(
            refusal.contains("too long and narrow") && refusal.contains("pixels tall"),
            "{width} by {height} was refused as {refusal:?}"
        );
    }
    for (width, height) in [(widest + 1, 8), (widest + 1, low)] {
        let refusal = detector
            .admit(width, height)
            .expect_err("one pixel past the bound is refused");
        assert!(
            refusal.contains("too long and narrow") && refusal.contains("pixels wide"),
            "{width} by {height} was refused as {refusal:?}"
        );
    }
    let strip = vec![255u8; 8 * tallest as usize * 3];
    let read = crate::convert(&encoded_png(&strip, 8, tallest))
        .expect("a picture at the bound is read rather than refused");
    assert!(read.trim().is_empty(), "a blank strip was read as {read:?}");
}

#[test]
fn extreme_shapes_choose_indexed_storage_before_the_in_memory_decoder_or_ocrs() {
    // These shapes fit the old decoded limit but would make unchanged OCRS
    // padding allocate roughly 20–27 GiB. A header alone must select the
    // bounded path, before either a pixel decoder or OCRS sees the picture.
    for (width, height) in [(8, 8_388_608), (8_388_608, 8)] {
        assert!(
            crate::needs_indexed_storage(detector(), &stated_png(width, height)),
            "{width} by {height} must use bounded processing"
        );
    }
}

#[test]
fn old_admitted_shapes_keep_their_path_and_large_scans_select_indexed_storage() {
    let detector = detector();
    for (width, height) in [(1920, 1080), (8192, 8192), (8, 111_848), (83_886, 8)] {
        assert!(!crate::needs_indexed_storage(
            detector,
            &stated_png(width, height)
        ));
    }
    for (width, height) in [(8256, 8192), (3840, 20_000), (10_000, 10_000), (8, 111_849)] {
        assert!(crate::needs_indexed_storage(
            detector,
            &stated_png(width, height)
        ));
    }
}

#[test]
fn rotated_header_geometry_can_select_indexed_storage_without_decoding() {
    let detector = detector();
    let plain = stated_png(8, 111_848);
    assert!(!crate::needs_indexed_storage(detector, &plain));
    // Inline EXIF orientation=6 (90° CW), making the oriented raster 111,848x8.
    let tiff = [
        b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
    ];
    let mut rotated = plain[..33].to_vec();
    push_chunk(&mut rotated, b"eXIf", &tiff);
    rotated.extend_from_slice(&plain[33..]);
    assert!(crate::needs_indexed_storage(detector, &rotated));
}

#[test]
fn indexed_source_pixels_use_the_same_global_matte_as_an_admitted_picture() {
    seeddesk_test_seal::seal_test!(persistent_filesystem);
    use engine::PixelSource;

    std::env::set_var(
        "XDG_CACHE_HOME",
        seeddesk_test_seal::persistent_filesystem(),
    );
    let mut rgba = vec![0_u8; 8 * 8 * 4];
    for (index, pixel) in rgba.chunks_exact_mut(4).enumerate() {
        pixel.copy_from_slice(&[
            (index * 3) as u8,
            (index * 2) as u8,
            index as u8,
            [0, 128, 255][index % 3],
        ]);
    }
    let png = seeddesk_app_media::png::encode(8, 8, &rgba).expect("the fixture encodes");
    let memory = picture::decode(&png).expect("the admitted picture decodes");
    let mut indexed = crate::large_picture::LargePicture::decode(&png)
        .expect("the same source decodes into disk storage");
    assert_eq!(
        (indexed.width(), indexed.height()),
        (memory.width, memory.height)
    );
    for y in 0..memory.height {
        for x in 0..memory.width {
            let offset = ((y * memory.width + x) * 3) as usize;
            assert_eq!(
                indexed
                    .rgb_pixel(x, y)
                    .expect("the source pixel is readable"),
                memory.rgb[offset..offset + 3],
                "source pixel at {x},{y}"
            );
        }
    }
}

#[test]
fn an_indexed_source_is_read_by_the_staged_engine_without_a_page_tensor() {
    seeddesk_test_seal::seal_test!(persistent_filesystem);
    std::env::set_var(
        "XDG_CACHE_HOME",
        seeddesk_test_seal::persistent_filesystem(),
    );
    let wanted = "Paste this into Notepad";
    let png = rendered_png(wanted, 22.0);
    let mut indexed = crate::large_picture::LargePicture::decode(&png)
        .expect("the rendered source decodes into disk storage");
    let reader = engine::Reader::new().expect("the embedded models build");
    let read = reader
        .read_large_text(&mut indexed)
        .expect("the staged reading succeeds");
    assert_eq!(
        squeezed(&read),
        squeezed(wanted),
        "the staged reading was {read:?}"
    );
}

#[test]
fn the_engine_refuses_an_extreme_shape_before_ocrs_is_handed_it() {
    // Passes a dummy buffer with an oversized claimed shape directly to the engine to verify
    // admit() rejects it before OCRS checks buffer length.
    let reader = engine::Reader::new().expect("the embedded models build");
    for (width, height) in [(8, 8_388_608), (8_388_608, 8)] {
        let claimed = picture::Picture {
            width,
            height,
            rgb: Vec::new(),
        };
        let refusal = reader
            .read_text(&claimed)
            .expect_err("an extreme shape is refused");
        assert!(
            refusal.contains("too long and narrow"),
            "{width} by {height} was refused as {refusal:?}"
        );
    }
}

#[test]
fn realistic_large_pictures_are_within_what_the_engine_lays_out() {
    let detector = detector();
    for (width, height, what) in [
        (1920, 1080, "a screen"),
        (3840, 2160, "a 4K screen"),
        (7680, 4320, "an 8K screen"),
        (5120, 1440, "a super-wide screen"),
        (11_520, 2160, "three 4K screens side by side"),
        (15_360, 4320, "two 8K screens side by side"),
        (3840, 6480, "three 4K screens stacked"),
        (1920, 32_000, "a long web page captured whole"),
        (3840, 16_000, "a long web page captured at double scale"),
        (1080, 20_000, "a phone's scrolling capture"),
        (720, 60_000, "a narrow phone's very long scrolling capture"),
        (400, 30_000, "a sidebar captured whole"),
        (30_000, 400, "a timeline captured whole"),
        (8160, 6120, "a fifty-megapixel photograph"),
        (16_000, 4000, "a panorama"),
    ] {
        detector.admit(width, height).unwrap_or_else(|refusal| {
            panic!("{what}, {width} by {height}, was refused: {refusal}")
        });
    }
}

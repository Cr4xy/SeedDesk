//! Known QR matrices generated from SeedDesk payloads; see fixtures/qr/README.md.
use super::*;

fn fixture(matrix: &str) -> (usize, usize, Vec<u8>) {
    let rows: Vec<_> = matrix.lines().collect();
    let width = rows[0].len() * 4;
    let height = rows.len() * 4;
    let mut pixels = Vec::with_capacity(width * height);
    for row in rows {
        for _ in 0..4 {
            for bit in row.bytes() {
                pixels.extend([if bit == b'1' { 0 } else { 255 }; 4]);
            }
        }
    }
    (width, height, pixels)
}

#[test]
fn actual_native_decoder_preserves_newline_nul_and_empty_utf8() {
    for (matrix, expected) in [
        (
            include_str!("../fixtures/qr/text.modules"),
            "SeedDesk QR\n\0ok",
        ),
        (include_str!("../fixtures/qr/empty.modules"), ""),
    ] {
        let (width, height, pixels) = fixture(matrix);
        assert_eq!(
            crate::qr_native::decode(width, height, &pixels),
            Ok(vec![Code::Text(expected.into())])
        );
    }
}

#[test]
fn native_binary_code_is_unreadable_and_blank_is_none() {
    let (width, height, pixels) = fixture(include_str!("../fixtures/qr/binary.modules"));
    assert_eq!(
        crate::qr_native::decode(width, height, &pixels),
        Ok(vec![Code::Unreadable])
    );
    assert_eq!(crate::qr_native::decode(80, 80, &[255; 6400]), Ok(vec![]));
}

#[test]
fn text_that_is_not_utf8_is_read_in_the_character_set_it_is_written_in() {
    for (matrix, expected) in [
        (include_str!("../fixtures/qr/latin1.modules"), "Größe: äöüß"),
        (
            include_str!("../fixtures/qr/shift-jis.modules"),
            "日本語のテスト",
        ),
    ] {
        let (width, height, pixels) = fixture(matrix);
        assert_eq!(
            crate::qr_native::decode(width, height, &pixels),
            Ok(vec![Code::Text(expected.into())])
        );
    }
}

#[test]
fn a_micro_qr_code_is_read_as_any_other() {
    let (width, height, pixels) = fixture(include_str!("../fixtures/qr/micro.modules"));
    assert_eq!(
        crate::qr_native::decode(width, height, &pixels),
        Ok(vec![Code::Text("PAINT".into())])
    );
}

#[test]
fn native_multiple_codes_are_separate_exact_payloads() {
    let (width, height, left) = fixture(include_str!("../fixtures/qr/text.modules"));
    let (_, _, right) = fixture(include_str!("../fixtures/qr/binary.modules"));
    let mut pixels = Vec::new();
    for y in 0..height {
        pixels.extend_from_slice(&left[y * width..(y + 1) * width]);
        pixels.extend([255; 32]);
        pixels.extend_from_slice(&right[y * width..(y + 1) * width]);
    }
    let codes = crate::qr_native::decode(2 * width + 32, height, &pixels).unwrap();
    assert_eq!(codes.len(), 2);
    assert!(codes.contains(&Code::Text("SeedDesk QR\n\0ok".into())));
    assert!(codes.contains(&Code::Unreadable));
}

#[test]
fn native_numeric_and_slice_boundaries_refuse_before_ffi() {
    for (width, height) in [
        (0, 1),
        (1, 0),
        (usize::MAX, 1),
        (i32::MAX as usize, 1),
        (46341, 46341),
    ] {
        assert_eq!(
            crate::qr_native::decode(width, height, &[]),
            Err(Error::Dimensions)
        );
    }
    assert_eq!(
        crate::qr_native::decode(2, 2, &[0; 3]),
        Err(Error::Dimensions)
    );
}

#[test]
fn frame_roundtrip_preserves_large_text_multiple_and_empty_without_a_count_quota() {
    let mut codes = vec![
        Code::Text("\n\0雪https://example.invalid".repeat(2000)),
        Code::Text(String::new()),
        Code::Unreadable,
    ];
    codes.extend((0..300).map(|index| Code::Text(index.to_string())));
    let mut frame = MAGIC.to_vec();
    frame.push(0);
    write_codes(&mut frame, &codes).unwrap();
    assert_eq!(read_reply(&mut frame.as_slice()), Ok(codes));
}

#[test]
fn malformed_closed_and_non_utf8_result_frames_are_failures() {
    assert!(read_reply(&mut &[][..]).is_err());
    let mut frame = MAGIC.to_vec();
    frame.push(0);
    frame.extend(1_u64.to_le_bytes());
    frame.push(1);
    frame.extend(1_u64.to_le_bytes());
    frame.push(255);
    assert_eq!(read_reply(&mut frame.as_slice()), Err(Error::Protocol));
    let mut empty = MAGIC.to_vec();
    empty.push(0);
    empty.extend(0_u64.to_le_bytes());
    empty.push(4);
    assert_eq!(read_reply(&mut empty.as_slice()), Err(Error::Protocol));
}

fn request(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut request = MAGIC.to_vec();
    request.extend(width.to_le_bytes());
    request.extend(height.to_le_bytes());
    request.extend(pixels);
    request
}

#[test]
fn a_helper_without_the_memory_for_its_copy_answers_that_there_is_none() {
    use seeddesk_app_media::picture::memory::{largest_attempt, with_free};
    // A 4000 by 3000 grey picture is 12 MB, past what is free; the helper
    // answers before it reads a pixel, so none are sent here.
    let mut reply = Vec::new();
    with_free(Some(1 << 20), || {
        serve(request(4_000, 3_000, &[]).as_slice(), &mut reply).unwrap();
        assert_eq!(largest_attempt(), 0, "refused before it was tried");
    });
    assert_eq!(read_reply(&mut reply.as_slice()), Err(Error::NoMemory));
    assert_eq!(
        Error::NoMemory.to_string(),
        "There is not enough memory to read QR codes."
    );

    let (width, height, pixels) = fixture(include_str!("../fixtures/qr/text.modules"));
    let mut reply = Vec::new();
    with_free(Some(1 << 30), || {
        serve(
            request(width as u32, height as u32, &pixels).as_slice(),
            &mut reply,
        )
        .unwrap();
        assert_eq!(largest_attempt(), pixels.len() as u64);
    });
    assert_eq!(
        read_reply(&mut reply.as_slice()),
        Ok(vec![Code::Text("SeedDesk QR\n\0ok".into())])
    );
}

#[test]
fn cancellation_before_launch_does_not_run_any_executable() {
    assert_eq!(
        decode_with(Path::new("/nonexistent/paint"), 1, 1, &[255], || true),
        Err(Error::Cancelled)
    );
}

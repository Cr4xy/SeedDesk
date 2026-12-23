use super::*;
use std::io::Cursor;

/// What the reference `zstd -19 --check` makes of [`reference_text`].
const REFERENCE: &[u8] = &[
    0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x68, 0x65, 0x03, 0x00, 0x82, 0xc6, 0x12, 0x11, 0x90, 0xcf, 0x01,
    0xc0, 0xc0, 0xc7, 0xb4, 0xbb, 0x2b, 0xb0, 0x21, 0x24, 0x3b, 0xd6, 0x3f, 0x05, 0x38, 0x68, 0xcf,
    0x9a, 0x2d, 0x4b, 0x76, 0xec, 0xee, 0xd7, 0x2b, 0x16, 0xfd, 0xdc, 0xbc, 0x9c, 0x7c, 0x7c, 0xff,
    0xfb, 0xe2, 0xc8, 0xc7, 0xc6, 0xc5, 0xc4, 0xc3, 0xeb, 0xdb, 0x16, 0x46, 0xc7, 0x14, 0x32, 0xf6,
    0x06, 0x33, 0x52, 0xaa, 0xa6, 0x7c, 0x31, 0x05, 0x95, 0xa0, 0x9a, 0x6a, 0xa9, 0x19, 0x14, 0xab,
    0x61, 0xc5, 0x20, 0x82, 0x82, 0xcd, 0x05, 0x28, 0xa8, 0x11, 0xf0, 0xf4, 0xfd, 0x3f, 0x03, 0xf0,
    0x35, 0x03, 0x11, 0x34, 0x04, 0xff, 0x7f, 0x43, 0x98, 0x1f, 0xb5, 0xde, 0xfc, 0x89, 0xd5, 0xd5,
    0x72, 0x62, 0x06, 0x48, 0x55, 0x58, 0xea, 0xa7, 0xb0,
];

fn reference_text() -> Vec<u8> {
    (0..40)
        .flat_map(|index| format!("line {index} of the reference compressor\n").into_bytes())
        .collect()
}

fn packed(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    assert!(compress_into(bytes, &mut out, &mut |_| true).is_ok());
    out
}

fn unpacked(bytes: &[u8]) -> Result<Vec<u8>, Failed> {
    let mut out = Vec::new();
    decompress(bytes, &mut out, &mut |_| true).map(|()| out)
}

/// Bytes that neither repeat nor compress to nothing, over several blocks.
fn mixed(length: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_u32;
    (0..length)
        .map(|index| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            if index % 3 == 0 {
                state as u8
            } else {
                b'a'
            }
        })
        .collect()
}

#[test]
fn files_of_every_size_come_back_whole_and_the_reference_compressors_are_read() {
    for length in [0, 1, 100, CHUNK - 1, CHUNK, 3 * CHUNK + 7] {
        let bytes = mixed(length);
        assert!(unpacked(&packed(&bytes)).is_ok_and(|read| read == bytes));
    }
    assert!(unpacked(REFERENCE).is_ok_and(|read| read == reference_text()));
}

#[test]
fn frames_behind_one_another_are_one_file_and_empty_ones_between_them_are_passed_over() {
    let mut many = REFERENCE.to_vec();
    many.extend(0x184d_2a50_u32.to_le_bytes());
    many.extend(5_u32.to_le_bytes());
    many.extend(b"aside");
    many.extend(packed(b"and the rest"));
    let mut whole = reference_text();
    whole.extend(b"and the rest");
    assert!(unpacked(&many).is_ok_and(|read| read == whole));
    many.truncate(REFERENCE.len() + 10);
    assert!(matches!(unpacked(&many), Err(Failed::Incomplete)));
}

#[test]
fn a_missing_end_a_damaged_file_and_an_unsupported_one_are_told_apart() {
    for end in [0, 3, 9, REFERENCE.len() / 2, REFERENCE.len() - 1] {
        assert!(
            matches!(unpacked(&REFERENCE[..end]), Err(Failed::Incomplete)),
            "cut after {end}"
        );
    }
    let mut checksum = REFERENCE.to_vec();
    *checksum.last_mut().unwrap() ^= 1;
    assert!(matches!(unpacked(&checksum), Err(Failed::Damaged)));
    assert!(matches!(
        unpacked(b"this is not an archive"),
        Err(Failed::Damaged)
    ));
    // A frame header whose window would take a gigabyte of memory.
    let mut window = 0xfd2f_b528_u32.to_le_bytes().to_vec();
    window.extend([0x00, 0xa0, 0x01, 0x00, 0x00]);
    assert!(matches!(unpacked(&window), Err(Failed::Unsupported)));
}

#[test]
fn stop_and_a_full_disk_end_both_directions_at_the_next_piece() {
    struct Full;
    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let bytes = mixed(8 * CHUNK);
    let archive = packed(&bytes);

    let mut source = Cursor::new(&bytes);
    let mut out = Vec::new();
    let stopped = compress_into(&mut source, &mut out, &mut |read| read < CHUNK as u64);
    assert!(matches!(stopped, Err(Failed::Stopped)));
    assert!(source.position() < 3 * CHUNK as u64);

    let mut out = Vec::new();
    let mut looks = 0;
    let stopped = decompress(archive.as_slice(), &mut out, &mut |_| {
        looks += 1;
        looks < 3
    });
    assert!(matches!(stopped, Err(Failed::Stopped)));
    assert!(out.len() < bytes.len());

    assert!(matches!(
        compress_into(bytes.as_slice(), Full, &mut |_| true),
        Err(Failed::Write(_))
    ));
    assert!(matches!(
        decompress(archive.as_slice(), Full, &mut |_| true),
        Err(Failed::Write(_))
    ));
}

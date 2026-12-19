use super::*;
use crate::test_support::Directory;
use std::fs::File;
use std::io::{self, Cursor};
use std::ops::Range;
use std::path::PathBuf;

pub(super) const LIMITS: Limits = Limits {
    max_edge: 4096,
    max_pixels: 4096 * 4096,
};
// A one-pixel red GIF, followed by another frame when used as an animation.
pub(super) const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\x00\x00\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00";

#[track_caller]
fn write_sparse(
    directory: &Directory,
    name: &str,
    prefix: impl AsRef<[u8]>,
    length: u64,
) -> PathBuf {
    let path = directory.join(name);
    directory.write(name, prefix);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(length)
        .unwrap();
    path
}

struct WatchedReader<R> {
    inner: R,
    reads: usize,
    seeks: usize,
    bytes_read: usize,
    max_end: Option<(u64, &'static str)>,
    max_start: Option<(u64, &'static str)>,
    max_chunk: Option<(usize, &'static str)>,
    max_reads: Option<(usize, &'static str)>,
    max_bytes: Option<(usize, &'static str)>,
    forbidden: Option<(Vec<Range<u64>>, &'static str)>,
}

impl<R> WatchedReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            reads: 0,
            seeks: 0,
            bytes_read: 0,
            max_end: None,
            max_start: None,
            max_chunk: None,
            max_reads: None,
            max_bytes: None,
            forbidden: None,
        }
    }
}

impl<R: Read + Seek> Read for WatchedReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        if let Some((limit, msg)) = self.max_reads {
            assert!(self.reads <= limit, "{msg}");
        }
        if let Some((limit, msg)) = self.max_chunk {
            assert!(buffer.len() <= limit, "{msg}");
        }
        if self.max_end.is_some() || self.max_start.is_some() || self.forbidden.is_some() {
            let start = self.inner.stream_position()?;
            let end = start + buffer.len() as u64;
            if let Some((limit, msg)) = self.max_start {
                assert!(start < limit, "{msg}");
            }
            if let Some((limit, msg)) = self.max_end {
                assert!(end <= limit, "{msg}");
            }
            if let Some((ranges, msg)) = &self.forbidden {
                assert!(
                    ranges
                        .iter()
                        .all(|range| end <= range.start || start >= range.end),
                    "{msg}"
                );
            }
        }
        let count = self.inner.read(buffer)?;
        self.bytes_read += count;
        if let Some((limit, msg)) = self.max_bytes {
            assert!(self.bytes_read <= limit, "{msg}");
        }
        Ok(count)
    }
}

impl<R: Seek> Seek for WatchedReader<R> {
    fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
        self.seeks += 1;
        self.inner.seek(at)
    }
}

#[test]
fn oversized_webp_chunks_are_refused_before_their_sparse_payload_is_read() {
    let directory = Directory::new("webp-chunk-budget");
    let limit = 64;
    // Keep the claimed payload small enough that a broken decoder fails this
    // test without exhausting the test host. It exercises the same u32 length
    // field that can claim nearly four GiB.
    let count = 64 * 1024_u32;
    for name in [b"VP8L", b"VP8 ", b"ALPH", b"ANMF"] {
        let mut header = Vec::from(*b"RIFF");
        header.extend_from_slice(&[0; 4]);
        header.extend_from_slice(b"WEBP");
        if matches!(name, b"ALPH" | b"ANMF") {
            header.extend_from_slice(b"VP8X\x0a\x00\x00\x00");
            let mut canvas = [0; 10];
            canvas[0] = if name == b"ANMF" { 2 } else { 0x10 };
            header.extend_from_slice(&canvas);
        }
        header.extend_from_slice(name);
        header.extend_from_slice(&count.to_le_bytes());
        let headers = header.len() as u64;
        let length = headers + u64::from(count);
        header[4..8].copy_from_slice(&u32::try_from(length - 8).unwrap().to_le_bytes());
        let path = write_sparse(&directory, "still.webp", header, length);
        let mut reader = WatchedReader::new(File::open(&path).unwrap());
        reader.max_end = Some((headers, "the oversized chunk was read before refusal"));
        let result = super::super::webp::decode_reader(&mut reader, length, LIMITS, limit);
        assert_eq!(
            result,
            Err(super::super::Unreadable::TooManyBytes { limit })
        );
        assert_eq!(
            reader.stream_position().unwrap(),
            headers,
            "only the container and chunk headers may be read"
        );
        assert_eq!(
            read_for_editing(&path, LIMITS, limit),
            Err(Why::TooLarge { limit })
        );
    }
}

#[test]
fn webp_empty_chunks_are_refused_with_bounded_header_reads() {
    let directory = Directory::new("webp-chunk-count");
    // A valid one-pixel canvas followed by almost four GiB of sparse zeros:
    // each eight-byte group would otherwise mean another empty chunk.
    let length = 30 + 8 * ((u64::from(u32::MAX) - 22) / 8);
    let mut header = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
    header.extend_from_slice(&[0; 10]);
    header[4..8].copy_from_slice(&u32::try_from(length - 8).unwrap().to_le_bytes());
    let path = write_sparse(&directory, "empty-chunks.webp", header, length);
    let mut reader = WatchedReader::new(File::open(&path).unwrap());
    reader.max_reads = Some((4098, "the decoder continued beyond its chunk budget"));
    let refusal = super::super::Unreadable::Damaged(
        "it has too many chunks before its first picture".to_owned(),
    );
    assert_eq!(
        super::super::webp::decode_reader(&mut reader, length, LIMITS, 64),
        Err(refusal.clone())
    );
    assert_eq!(
        reader.reads, 4098,
        "container, canvas data and at most 4,096 chunk headers"
    );
    assert_eq!(reader.seeks, 4096);
    assert_eq!(
        read_for_editing(&path, LIMITS, 64),
        Err(Why::NotThisDocument(refusal.to_string()))
    );
}

#[test]
fn webp_picture_at_the_chunk_limit_is_accepted() {
    let fixture = include_bytes!("../../fixtures/webp-animated.webp");
    let expected = super::super::webp::decode(fixture, LIMITS).unwrap();
    let mut at = 12;
    let mut chunks = 0;
    loop {
        chunks += 1;
        if &fixture[at..at + 4] == b"ANMF" {
            break;
        }
        let count = u32::from_le_bytes(fixture[at + 4..at + 8].try_into().unwrap()) as usize;
        at += 8 + count + (count & 1);
    }
    let mut bytes = fixture[..30].to_vec();
    for _ in chunks..4096 {
        bytes.extend_from_slice(b"JUNK\0\0\0\0");
    }
    bytes.extend_from_slice(&fixture[30..]);
    let stated = u32::try_from(bytes.len() - 8).unwrap();
    bytes[4..8].copy_from_slice(&stated.to_le_bytes());
    assert_eq!(
        super::super::webp::decode_reader(
            &mut Cursor::new(&bytes),
            bytes.len() as u64,
            LIMITS,
            122
        )
        .unwrap(),
        expected
    );
    // One more empty header exceeds the budget even with a valid picture after it.
    bytes.splice(30..30, *b"JUNK\0\0\0\0");
    bytes[4..8].copy_from_slice(&(stated + 8).to_le_bytes());
    assert!(
        matches!(super::super::webp::decode_reader(&mut Cursor::new(&bytes), bytes.len() as u64, LIMITS, 122), Err(super::super::Unreadable::Damaged(reason)) if reason.contains("too many chunks"))
    );
}

#[test]
fn gif_padding_is_buffered() {
    let mut bytes = GIF[..19].to_vec();
    bytes.resize(19 + 16 * 1024, 0);
    bytes.extend_from_slice(&GIF[19..]);
    let mut reader = WatchedReader::new(Cursor::new(&bytes));
    let picture =
        super::super::gif::decode_reader(&mut reader, LIMITS, bytes.len() as u64).unwrap();
    assert_eq!(picture.pixel(0, 0), 0xffff_0000); // theme-ratchet: content
                                                  // BufReader::new currently uses an 8 KiB buffer: this fixture needs three
                                                  // fills. A standard-library default-capacity change must update this bound.
    assert!(
        reader.reads <= 3,
        "16 KiB of padding needed {} reads",
        reader.reads
    );
}

#[test]
fn gif_padding_past_the_first_frame_budget_is_refused() {
    let directory = Directory::new("gif-first-frame-budget");
    let limit = 128;
    let mut bytes = GIF[..19].to_vec();
    bytes.resize(limit as usize + 1, 0);
    bytes.extend_from_slice(&GIF[19..]);
    directory.write("padded.gif", &bytes);
    let mut reader = Cursor::new(&bytes);
    assert_eq!(
        super::super::gif::decode_reader(&mut reader, LIMITS, limit),
        Err(super::super::Unreadable::TooManyBytes { limit })
    );
    assert_eq!(
        reader.position(),
        limit,
        "buffering must not read beyond the budget"
    );
    assert_eq!(
        read_for_editing(&directory.join("padded.gif"), LIMITS, limit),
        Err(Why::TooLarge { limit })
    );
}

#[test]
fn gif_extensions_and_image_subblocks_share_the_first_frame_budget() {
    let directory = Directory::new("gif-block-budget");
    let limit = 128;
    for extension in [true, false] {
        let mut bytes = if extension {
            let mut bytes = GIF[..19].to_vec();
            bytes.extend_from_slice(&[0x21, 0xfe]); // comment extension
            bytes
        } else {
            GIF[..30].to_vec() // through the first image's LZW code size
        };
        bytes.push(255);
        bytes.extend_from_slice(&[0; 255]);
        bytes.push(0);
        if extension {
            bytes.extend_from_slice(&GIF[19..]);
        }
        directory.write("blocks.gif", &bytes);
        assert_eq!(
            read_for_editing(&directory.join("blocks.gif"), LIMITS, limit),
            Err(Why::TooLarge { limit })
        );
    }
}

#[test]
fn gif_completing_at_the_budget_is_accepted_and_shorter_data_is_truncated() {
    use super::super::Unreadable;
    let limit = GIF.len() as u64;
    let picture = super::super::gif::decode_reader(&mut Cursor::new(GIF), LIMITS, limit).unwrap();
    assert_eq!(picture.pixel(0, 0), 0xffff_0000); // theme-ratchet: content
    assert_eq!(
        super::super::gif::decode_reader(&mut Cursor::new(GIF), LIMITS, limit - 1),
        Err(Unreadable::TooManyBytes { limit: limit - 1 })
    );
    assert_eq!(
        super::super::gif::decode_reader(&mut Cursor::new(&GIF[..GIF.len() - 1]), LIMITS, limit),
        Err(Unreadable::Truncated)
    );
}

#[test]
fn gif_first_frame_stops_without_reading_again_and_accepts_a_large_animation() {
    let mut reader = WatchedReader::new(Cursor::new(GIF));
    reader.max_start = Some((
        GIF.len() as u64,
        "the reader continued after the first frame",
    ));
    reader.max_chunk = Some((64, "a read past the first-frame budget"));
    let picture = super::super::gif::decode_reader(&mut reader, LIMITS, 64).unwrap();
    assert_eq!(picture.pixel(0, 0), 0xffff_0000); // theme-ratchet: content
    let directory = Directory::new("gif-large-first-frame");
    let path = write_sparse(&directory, "animation.gif", GIF, 1 << 32);
    assert_eq!(read_for_editing(&path, LIMITS, 64).unwrap(), picture);
}

#[test]
fn streamed_webp_skips_duplicate_alpha_payloads_including_after_an_empty_first() {
    for empty_first in [false, true] {
        let mut bytes;
        let remaining;
        if empty_first {
            let fixture = include_bytes!("../../fixtures/webp-lossless.webp");
            let (width, height) = super::super::webp::size(fixture).unwrap();
            bytes = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
            let mut canvas = [0; 10];
            canvas[0] = 0x10;
            canvas[4..7].copy_from_slice(&(width - 1).to_le_bytes()[..3]);
            canvas[7..10].copy_from_slice(&(height - 1).to_le_bytes()[..3]);
            bytes.extend_from_slice(&canvas);
            bytes.extend_from_slice(b"ALPH\0\0\0\0");
            remaining = &fixture[12..];
        } else {
            let fixture = include_bytes!("../../fixtures/webp-lossy-alpha.webp");
            let count = u32::from_le_bytes(fixture[34..38].try_into().unwrap()) as usize;
            let end = 38 + count + (count & 1);
            bytes = fixture[..end].to_vec();
            remaining = &fixture[end..];
        }
        let mut duplicates = Vec::new();
        for _ in 0..3 {
            let count = 4097_u32;
            bytes.extend_from_slice(b"ALPH");
            bytes.extend_from_slice(&count.to_le_bytes());
            let start = bytes.len() as u64;
            bytes.resize(bytes.len() + count as usize, 0xff);
            duplicates.push(start..bytes.len() as u64);
            bytes.push(0);
        }
        bytes.extend_from_slice(remaining);
        let length = bytes.len() as u64;
        bytes[4..8].copy_from_slice(&u32::try_from(length - 8).unwrap().to_le_bytes());
        let expected = super::super::webp::decode(&bytes, LIMITS).unwrap();
        let mut reader = WatchedReader::new(Cursor::new(bytes.as_slice()));
        reader.forbidden = Some((duplicates, "a duplicate alpha payload was read"));
        assert_eq!(
            super::super::webp::decode_reader(&mut reader, length, LIMITS, 3000).unwrap(),
            expected
        );
    }
}

#[test]
fn streamed_webp_agrees_with_every_still_and_animation_fixture() {
    for bytes in [
        include_bytes!("../../fixtures/webp-lossy.webp").as_slice(),
        include_bytes!("../../fixtures/webp-lossy-alpha.webp").as_slice(),
        include_bytes!("../../fixtures/webp-lossy-simple.webp").as_slice(),
        include_bytes!("../../fixtures/webp-lossless.webp").as_slice(),
        include_bytes!("../../fixtures/webp-lossless-palette.webp").as_slice(),
        include_bytes!("../../fixtures/webp-animated.webp").as_slice(),
    ] {
        let expected = super::super::webp::decode(bytes, LIMITS).unwrap();
        // The limit applies to a retained chunk, not the complete container.
        // The first animation frame has 122 bytes; every still fixture has
        // its largest retained chunk before any picture has been decoded.
        let mut at = 12;
        let mut budget = 0_u64;
        loop {
            let count = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap());
            budget = budget.max(u64::from(count));
            if matches!(&bytes[at..at + 4], b"VP8L" | b"VP8 " | b"ANMF") {
                break;
            }
            at += 8 + count as usize + (count & 1) as usize;
        }
        assert_eq!(
            super::super::webp::decode_reader(
                &mut Cursor::new(bytes),
                bytes.len() as u64,
                LIMITS,
                budget
            )
            .unwrap(),
            expected
        );
        assert_eq!(
            super::super::webp::decode_reader(
                &mut Cursor::new(bytes),
                bytes.len() as u64,
                LIMITS,
                budget - 1
            ),
            Err(super::super::Unreadable::TooManyBytes { limit: budget - 1 })
        );
        for cut in [12, bytes.len() - 1] {
            assert!(super::super::webp::decode_reader(
                &mut Cursor::new(&bytes[..cut]),
                cut as u64,
                LIMITS,
                bytes.len() as u64
            )
            .is_err());
        }
    }
}

#[test]
fn webp_first_frame_skips_large_metadata_and_never_reads_later_frames() {
    let bytes = include_bytes!("../../fixtures/webp-animated.webp");
    let expected = super::super::webp::decode(bytes, LIMITS).unwrap();
    // Insert one large ancillary chunk after the canvas header. Its contents
    // are irrelevant to the decoder and must be sought past, not allocated.
    let directory = Directory::new("webp-large-first-frame");
    let path = directory.join("animation.webp");
    let replacement = seeddesk_atomic_file::Replacing::create(&path).unwrap();
    let mut file = replacement.file();
    use std::io::Write;
    let metadata = 256 * 1024 * 1024_u32;
    let mut header = bytes[..30].to_vec();
    let stated = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) + 8 + metadata;
    header[4..8].copy_from_slice(&stated.to_le_bytes());
    file.write_all(&header).unwrap();
    file.write_all(b"JUNK").unwrap();
    file.write_all(&metadata.to_le_bytes()).unwrap();
    file.seek(SeekFrom::Current(i64::from(metadata))).unwrap();
    file.write_all(&bytes[30..]).unwrap();
    replacement.commit().unwrap();
    assert_eq!(read_for_editing(&path, LIMITS, 122).unwrap(), expected);

    let bound = {
        let mut at = 12;
        loop {
            let length = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
            if &bytes[at..at + 4] == b"ANMF" {
                break at + 8 + length + 8;
            }
            at += 8 + length + (length & 1);
        }
    };
    let mut reader = WatchedReader::new(File::open(&path).unwrap());
    reader.max_bytes = Some((bound, "metadata or later frames were read"));
    let length = reader.inner.metadata().unwrap().len();
    assert_eq!(
        super::super::webp::decode_reader(&mut reader, length, LIMITS, 122).unwrap(),
        expected
    );
}

#[test]
fn editing_pictures_refuses_nonregular_descriptors_without_waiting_for_a_writer() {
    let directory = Directory::new("picture-nonregular");
    let fifo = directory.join("fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .unwrap();
    let link = directory.join("fifo-link");
    std::os::unix::fs::symlink(&fifo, &link).unwrap();
    for path in [&fifo, &link, Path::new("/dev/zero"), &directory.path] {
        assert_eq!(read_for_editing(path, LIMITS, 1024), Err(Why::NotRegular));
    }
    assert!(matches!(
        read_for_editing(&directory.join("missing"), LIMITS, 1024),
        Err(Why::Unopenable(_))
    ));
    let regular = directory.join("regular.gif");
    directory.write("regular.gif", GIF);
    let link = directory.join("regular-link");
    std::os::unix::fs::symlink(regular, &link).unwrap();
    assert_eq!(
        read_for_editing(&link, LIMITS, 1024).unwrap().pixels(),
        &[0xffff0000]
    );
}

struct CountedZeros {
    at: u64,
    length: u64,
    read: u64,
}
impl Read for CountedZeros {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = (buffer.len() as u64).min(self.length - self.at) as usize;
        buffer[..count].fill(0);
        self.at += count as u64;
        self.read += count as u64;
        Ok(count)
    }
}
impl Seek for CountedZeros {
    fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
        let SeekFrom::Start(at) = at else {
            unreachable!("the reader seeks from the start")
        };
        self.at = at;
        Ok(at)
    }
}

#[test]
fn a_large_file_that_is_no_picture_is_refused_after_reading_its_first_bytes() {
    let not_a_picture = Why::NotThisDocument(super::super::Unreadable::NotAPicture.to_string());
    let length = 1 << 40;
    let mut zeros = CountedZeros {
        at: 0,
        length,
        read: 0,
    };
    let refused = read_user_reader(&mut zeros, length, LIMITS, &ReadCheck::new(&|| false));
    assert_eq!(
        refused,
        Err(CancellableError::Failed(not_a_picture.clone()))
    );
    assert_eq!(zeros.read, Format::PREFIX as u64, "only the first bytes");

    let directory = Directory::new("picture-not-a-picture");
    let path = write_sparse(
        &directory,
        "large.txt",
        b"Not a picture, and very long.",
        64 << 30,
    );
    assert_eq!(
        read_user_file_for_editing(&path, LIMITS),
        Err(not_a_picture.clone())
    );
    assert_eq!(
        read_for_editing(&path, LIMITS, u64::MAX),
        Err(not_a_picture)
    );
}

#[test]
fn bitmaps_and_icons_are_told_from_their_first_bytes_and_open() {
    let directory = Directory::new("picture-bmp-ico");
    for (name, bytes, side) in [
        (
            "picture.bmp",
            include_bytes!("../../fixtures/bmp-24bit-13x7.bmp").as_slice(),
            (13, 7),
        ),
        (
            "icon.ico",
            include_bytes!("../../fixtures/ico-png-16-32-48.ico").as_slice(),
            (48, 48),
        ),
        (
            "masked.ico",
            include_bytes!("../../fixtures/ico-bmp-24bit-masked.ico").as_slice(),
            (32, 32),
        ),
    ] {
        assert!(
            Format::of(&bytes[..Format::PREFIX]).is_some(),
            "{name} is told from its prefix"
        );
        directory.write(name, bytes);
        let path = directory.join(name);
        for picture in [
            read_user_file_for_editing(&path, LIMITS).expect(name),
            read_for_editing(&path, LIMITS, 1 << 20).expect(name),
        ] {
            assert_eq!((picture.width(), picture.height()), side, "{name}");
            assert_eq!(
                picture,
                super::super::decode(bytes, LIMITS).unwrap(),
                "{name}"
            );
        }
    }
}

#[test]
fn a_file_read_in_whole_is_refused_before_reading_when_it_would_not_fit() {
    use super::super::memory::{largest_attempt, with_free, Shortfall};
    const GIB: u64 = 1 << 30;
    let directory = Directory::new("picture-whole-file-memory");
    let roomy = Limits {
        max_edge: u32::MAX,
        max_pixels: u64::MAX,
    };
    // A PNG stating its size: the file, its compressed copy and the decode.
    let mut png = super::super::PNG_SIGNATURE.to_vec();
    let mut header = 20_000_u32.to_be_bytes().repeat(2);
    header.extend([8, 6, 0, 0, 0]);
    crate::png::write_chunk(&mut png, b"IHDR", &header).unwrap();
    directory.write("large.png", &png);
    // A JPEG does not state its size in its first bytes, so only the file
    // is counted: here a sparse 2 GiB.
    write_sparse(&directory, "large.jpg", [0xff, 0xd8, 0xff, 0xe0], 2 * GIB);
    with_free(Some(GIB), || {
        let length = png.len() as u64;
        assert_eq!(
            read_user_file_for_editing(&directory.join("large.png"), roomy),
            Err(Why::NeedsMemory(Shortfall {
                size: Some((20_000, 20_000)),
                needed: length + super::super::memory::png(&png, length, 20_000, 20_000),
                free: Some(GIB),
            }))
        );
        assert_eq!(
            read_user_file_for_editing(&directory.join("large.jpg"), roomy),
            Err(Why::NeedsMemory(Shortfall {
                size: None,
                needed: 2 * GIB,
                free: Some(GIB),
            }))
        );
        assert_eq!(
            read_for_editing(&directory.join("large.jpg"), roomy, u64::MAX),
            Err(Why::NeedsMemory(Shortfall {
                size: None,
                needed: 2 * GIB,
                free: Some(GIB),
            }))
        );
        assert!(largest_attempt() < 1 << 20, "{}", largest_attempt());
    });
}

#[test]
fn a_file_growing_past_its_stated_length_is_measured_against_the_free_memory() {
    use super::super::memory::{with_free, Shortfall};
    struct Growing;
    impl Read for Growing {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            buffer.fill(0);
            Ok(buffer.len())
        }
    }
    const MIB: u64 = 1 << 20;
    let refused = with_free(Some(MIB), || {
        read_regular_checked(&mut Growing, 0, &ReadCheck::new(&|| false))
    });
    // Doubled from a mebibyte, it needs two more than the one that is free.
    assert_eq!(
        refused,
        Err(CancellableError::Failed(Why::NeedsMemory(Shortfall {
            size: None,
            needed: 2 * MIB,
            free: Some(MIB),
        })))
    );
}

#[test]
fn the_first_bytes_read_tell_every_picture_format_apart() {
    let fixtures: [(&str, &[u8], Format); 6] = [
        (
            "bmp",
            include_bytes!("../../fixtures/bmp-24bit-13x7.bmp"),
            Format::Bmp,
        ),
        (
            "ico",
            include_bytes!("../../fixtures/ico-bmp-8bit-palette.ico"),
            Format::Ico,
        ),
        (
            "ico",
            include_bytes!("../../fixtures/ico-png-16-32-48.ico"),
            Format::Ico,
        ),
        (
            "jpg",
            include_bytes!("../../fixtures/jpeg-one-pixel.jpg"),
            Format::Jpeg,
        ),
        (
            "webp",
            include_bytes!("../../fixtures/webp-lossless.webp"),
            Format::WebP,
        ),
        ("gif", GIF, Format::Gif),
    ];
    let png = crate::png::encode(2, 1, &[255; 8]).unwrap();
    let directory = Directory::new("picture-first-bytes");
    for (index, (extension, bytes, format)) in fixtures
        .into_iter()
        .chain([("png", png.as_slice(), Format::Png)])
        .enumerate()
    {
        assert_eq!(
            Format::of(&bytes[..Format::SIGNATURE_BYTES]),
            Some(format),
            "{extension}"
        );
        let name = format!("picture-{index}.{extension}");
        directory.write(&name, bytes);
        assert_eq!(
            read_user_file_for_editing(&directory.join(&name), LIMITS),
            Ok(super::super::decode(bytes, LIMITS).unwrap()),
            "{extension}"
        );
    }
    // ICO's first directory entry is the longest question asked; one byte
    // short of it and an icon is not yet recognisable.
    let icon = include_bytes!("../../fixtures/ico-bmp-8bit-palette.ico");
    assert_eq!(Format::of(&icon[..Format::SIGNATURE_BYTES - 1]), None);
}

#[test]
fn a_file_shorter_than_the_first_bytes_still_reaches_its_reader() {
    let directory = Directory::new("picture-short");
    // A recognisable start whose picture is cut off is damaged, not unknown.
    let jpeg = include_bytes!("../../fixtures/jpeg-one-pixel.jpg");
    let cut = &jpeg[..Format::SIGNATURE_BYTES - 4];
    directory.write("cut.jpg", cut);
    let expected = super::super::decode(cut, LIMITS).unwrap_err();
    assert_ne!(expected, super::super::Unreadable::NotAPicture);
    assert_eq!(
        read_user_file_for_editing(&directory.join("cut.jpg"), LIMITS),
        Err(Why::NotThisDocument(expected.to_string()))
    );
    for (name, bytes) in [("empty", &b""[..]), ("text", &b"BM, said the text"[..])] {
        directory.write(name, bytes);
        assert_eq!(
            read_user_file_for_editing(&directory.join(name), LIMITS),
            Err(Why::NotThisDocument(
                super::super::Unreadable::NotAPicture.to_string()
            )),
            "{name}"
        );
    }
}

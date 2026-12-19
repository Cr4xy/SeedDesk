//! PNG encoding for broker-owned screen captures.
//!
//! A screen capture only becomes clipboard content once it carries an image
//! form applications actually accept, and that form is PNG. The encoder lives
//! in this repository rather than behind an image library because all it needs
//! is one DEFLATE stream and two checksums: keeping it here keeps the exact
//! bytes the broker offers under this repository's own tests, and keeps the
//! compositor's dependency set unchanged.
//!
//! Input is top-down, 8-bit canonical sRGB RGBA, before physical-output ICC,
//! temperature, zoom or theme presentation effects. The output is an sRGB-tagged
//! 8-bit truecolor (RGB) PNG; no monitor profile describes these pixels. A desktop is
//! opaque — the broker clears every frame to an opaque background before
//! compositing over it — so the captured alpha channel carries no information
//! and is dropped instead of being stored.

use anyhow::{bail, Result};

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
/// Bytes per encoded pixel: red, green, blue.
const CHANNELS: usize = 3;
/// Bytes per captured pixel: red, green, blue, alpha.
const CAPTURED_CHANNELS: usize = 4;

/// Encodes a top-down, row-major canonical sRGB RGBA image (`4 * width * height` bytes from
/// top-left) as an opaque 8-bit sRGB PNG.
/// Discards every pixel's alpha byte (see module docs for why desktop captures drop alpha).
pub fn encode_rgba(width: u32, height: u32, pixels: &[u8]) -> Result<Vec<u8>> {
    if width == 0 || height == 0 {
        bail!("a PNG needs a positive width and height, not {width}x{height}");
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|count| count.checked_mul(CAPTURED_CHANNELS))
        .filter(|expected| *expected == pixels.len());
    if expected.is_none() {
        bail!(
            "a {width}x{height} RGBA image needs {} bytes, not {}",
            (width as u64) * u64::from(height) * CAPTURED_CHANNELS as u64,
            pixels.len()
        );
    }

    let filtered = filter_rows(width as usize, height as usize, pixels);
    let mut image = Vec::from(SIGNATURE);
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    // Bit depth 8, color type 2 (truecolor), the only defined compression and
    // filter methods, and no interlacing.
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    write_chunk(&mut image, b"IHDR", &header);
    // PNG 11.3.2.5: sRGB precedes PLTE/IDAT; intent 0 is perceptual.
    // This describes the canonical pixels, never the physical output profile.
    write_chunk(&mut image, b"sRGB", &[0]);
    // The PNG specification's fallback values for decoders without sRGB.
    write_chunk(&mut image, b"gAMA", &45_455_u32.to_be_bytes());
    let chromaticities = [
        31_270_u32, 32_900, 64_000, 33_000, 30_000, 60_000, 15_000, 6_000,
    ]
    .into_iter()
    .flat_map(u32::to_be_bytes)
    .collect::<Vec<_>>();
    write_chunk(&mut image, b"cHRM", &chromaticities);
    write_chunk(&mut image, b"IDAT", &zlib_stream(&filtered));
    write_chunk(&mut image, b"IEND", &[]);
    Ok(image)
}

/// Deterministic packed-row fixture for decoder and drawing regressions.
#[cfg(any(test, feature = "harness-clock"))]
pub fn test_png_rows(
    shape: (u32, u32),
    depth: u8,
    colour: u8,
    rows: &[u8],
    palette: &[u8],
    transparency: &[u8],
) -> Vec<u8> {
    let mut image = Vec::from(SIGNATURE);
    let mut header = Vec::new();
    header.extend_from_slice(&shape.0.to_be_bytes());
    header.extend_from_slice(&shape.1.to_be_bytes());
    header.extend_from_slice(&[depth, colour, 0, 0, 0]);
    write_chunk(&mut image, b"IHDR", &header);
    if !palette.is_empty() {
        write_chunk(&mut image, b"PLTE", palette);
    }
    if !transparency.is_empty() {
        write_chunk(&mut image, b"tRNS", transparency);
    }
    write_chunk(&mut image, b"IDAT", &zlib_stream(rows));
    write_chunk(&mut image, b"IEND", &[]);
    image
}

fn write_chunk(image: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    let length = u32::try_from(data.len()).expect("a PNG chunk stays below four gibibytes");
    image.extend_from_slice(&length.to_be_bytes());
    image.extend_from_slice(kind);
    image.extend_from_slice(data);
    let mut checksum = Crc32::new();
    checksum.update(kind);
    checksum.update(data);
    image.extend_from_slice(&checksum.finish().to_be_bytes());
}

/// Encodes PNG scanlines (each row prefixed by its chosen filter byte) using the PNG spec's minimum
/// sum-of-absolute-signed-bytes heuristic over all 5 filters.
/// Per-row filtering turns flat screenshot backgrounds into runs of zeroes (e.g. under `Up`) so
/// DEFLATE can collapse them.
fn filter_rows(width: usize, height: usize, pixels: &[u8]) -> Vec<u8> {
    let row_bytes = width * CHANNELS;
    let mut filtered = Vec::with_capacity(height * (row_bytes + 1));
    let mut current = vec![0u8; row_bytes];
    let mut previous = vec![0u8; row_bytes];
    let mut candidate = vec![0u8; row_bytes];
    let mut best = vec![0u8; row_bytes];
    for row in 0..height {
        for (pixel, source) in current.as_chunks_mut::<CHANNELS>().0.iter_mut().zip(
            pixels[row * width * CAPTURED_CHANNELS..]
                .as_chunks::<CAPTURED_CHANNELS>()
                .0,
        ) {
            pixel.copy_from_slice(&source[..CHANNELS]);
        }
        let mut best_filter = 0u8;
        let mut best_cost = u64::MAX;
        for filter in 0..=4u8 {
            apply_filter(filter, &current, &previous, &mut candidate);
            let cost = candidate
                .iter()
                .map(|byte| u64::from((*byte as i8).unsigned_abs()))
                .sum::<u64>();
            if cost < best_cost {
                best_cost = cost;
                best_filter = filter;
                best.copy_from_slice(&candidate);
            }
        }
        filtered.push(best_filter);
        filtered.extend_from_slice(&best);
        std::mem::swap(&mut current, &mut previous);
    }
    filtered
}

fn apply_filter(filter: u8, current: &[u8], previous: &[u8], out: &mut [u8]) {
    for index in 0..current.len() {
        let raw = current[index];
        let left = if index >= CHANNELS {
            current[index - CHANNELS]
        } else {
            0
        };
        let above = previous[index];
        let above_left = if index >= CHANNELS {
            previous[index - CHANNELS]
        } else {
            0
        };
        out[index] = match filter {
            1 => raw.wrapping_sub(left),
            2 => raw.wrapping_sub(above),
            3 => raw.wrapping_sub(((u16::from(left) + u16::from(above)) / 2) as u8),
            4 => raw.wrapping_sub(paeth(left, above, above_left)),
            _ => raw,
        };
    }
}

fn paeth(left: u8, above: u8, above_left: u8) -> u8 {
    let estimate = i16::from(left) + i16::from(above) - i16::from(above_left);
    let to_left = (estimate - i16::from(left)).abs();
    let to_above = (estimate - i16::from(above)).abs();
    let to_above_left = (estimate - i16::from(above_left)).abs();
    if to_left <= to_above && to_left <= to_above_left {
        left
    } else if to_above <= to_above_left {
        above
    } else {
        above_left
    }
}

/// The zlib wrapper PNG's `IDAT` carries: a two-byte header naming a 32 KiB
/// DEFLATE window, the compressed stream, and the uncompressed data's Adler-32.
fn zlib_stream(data: &[u8]) -> Vec<u8> {
    let mut stream = vec![0x78, 0x01];
    stream.extend_from_slice(&deflate(data));
    stream.extend_from_slice(&adler32(data).to_be_bytes());
    stream
}

const WINDOW_SIZE: usize = 32768;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
/// Max 3-byte hash-chain candidates checked per match search; capped at 16 so full-screen capture
/// encoding fits well inside one frame.
/// Nearest candidates already cover the flat filtered runs screenshots consist of.
const MAX_MATCH_CANDIDATES: usize = 16;

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA_BITS: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DISTANCE_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DISTANCE_EXTRA_BITS: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// Hash heads and recycled predecessor slots for one legal DEFLATE window.
// Capture input is bounded to 32 Mi-pixels by desktop_protocol::capture;
// its filtered RGB stream fits absolute u32 positions. Application images
// use usize positions in the uncapped app-commons encoder instead.
struct MatchHistory {
    head: Vec<u32>,
    chain: Vec<u32>,
}
impl MatchHistory {
    fn new(data_len: usize) -> Self {
        Self {
            head: vec![u32::MAX; HASH_SIZE],
            chain: vec![u32::MAX; data_len.min(WINDOW_SIZE)],
        }
    }
}

/// Encodes `data` as one final fixed-Huffman DEFLATE block (no symbol-statistics pass; compression
/// comes from PNG filtering plus match search).
/// Hash chains keep absolute positions and recycle predecessor slots only after leaving the legal
/// DEFLATE window.
fn deflate(data: &[u8]) -> Vec<u8> {
    let literals = canonical_codes(&fixed_literal_lengths());
    let distances = canonical_codes(&[5u8; 30]);
    let mut writer = BitWriter::new(data.len() / 4 + 64);
    // One final block, using the fixed Huffman tables.
    writer.write_bits(1, 1);
    writer.write_bits(1, 2);

    let mut history = MatchHistory::new(data.len());
    let mut position = 0;
    while position < data.len() {
        let (length, distance) = if position + MIN_MATCH <= data.len() {
            longest_match(data, position, &history.head, &history.chain)
        } else {
            (0, 0)
        };
        if length >= MIN_MATCH {
            let (symbol, extra_bits, extra) = length_symbol(length);
            writer.write_code(literals[symbol]);
            writer.write_bits(extra, extra_bits);
            let (symbol, extra_bits, extra) = distance_symbol(distance);
            writer.write_code(distances[symbol]);
            writer.write_bits(extra, extra_bits);
            for offset in 0..length {
                insert_hash(
                    data,
                    position + offset,
                    &mut history.head,
                    &mut history.chain,
                );
            }
            position += length;
        } else {
            writer.write_code(literals[usize::from(data[position])]);
            insert_hash(data, position, &mut history.head, &mut history.chain);
            position += 1;
        }
    }
    // End of block.
    writer.write_code(literals[256]);
    writer.finish()
}

fn hash_at(data: &[u8], position: usize) -> usize {
    let bytes = &data[position..position + MIN_MATCH];
    let mixed =
        (usize::from(bytes[0]) << 10) ^ (usize::from(bytes[1]) << 5) ^ usize::from(bytes[2]);
    mixed & (HASH_SIZE - 1)
}

fn insert_hash(data: &[u8], position: usize, head: &mut [u32], chain: &mut [u32]) {
    if position + MIN_MATCH > data.len() {
        return;
    }
    let bucket = hash_at(data, position);
    chain[position & (WINDOW_SIZE - 1)] = head[bucket];
    head[bucket] = position as u32;
}

/// The longest earlier occurrence of the bytes at `position`, as a length and
/// a backward distance, or a zero length when nothing worth encoding matches.
fn longest_match(data: &[u8], position: usize, head: &[u32], chain: &[u32]) -> (usize, usize) {
    let limit = (data.len() - position).min(MAX_MATCH);
    if limit < MIN_MATCH {
        return (0, 0);
    }
    let earliest = position.saturating_sub(WINDOW_SIZE);
    let mut candidate = head[hash_at(data, position)];
    let mut best_length = 0;
    let mut best_distance = 0;
    for _ in 0..MAX_MATCH_CANDIDATES {
        if candidate == u32::MAX {
            break;
        }
        let start = candidate as usize;
        if start < earliest || start >= position {
            break;
        }
        let mut length = 0;
        while length < limit && data[start + length] == data[position + length] {
            length += 1;
        }
        if length > best_length {
            best_length = length;
            best_distance = position - start;
            if best_length == limit {
                break;
            }
        }
        candidate = chain[start & (WINDOW_SIZE - 1)];
    }
    if best_length >= MIN_MATCH {
        (best_length, best_distance)
    } else {
        (0, 0)
    }
}

fn length_symbol(length: usize) -> (usize, u32, u32) {
    let index = LENGTH_BASE
        .iter()
        .rposition(|base| usize::from(*base) <= length)
        .expect("a match is at least three bytes long");
    (
        257 + index,
        LENGTH_EXTRA_BITS[index],
        (length - usize::from(LENGTH_BASE[index])) as u32,
    )
}

fn distance_symbol(distance: usize) -> (usize, u32, u32) {
    let index = DISTANCE_BASE
        .iter()
        .rposition(|base| usize::from(*base) <= distance)
        .expect("a match distance is at least one byte");
    (
        index,
        DISTANCE_EXTRA_BITS[index],
        (distance - usize::from(DISTANCE_BASE[index])) as u32,
    )
}

fn fixed_literal_lengths() -> [u8; 288] {
    let mut lengths = [8u8; 288];
    for length in &mut lengths[144..256] {
        *length = 9;
    }
    for length in &mut lengths[256..280] {
        *length = 7;
    }
    lengths
}

/// One Huffman code, already bit-reversed for a DEFLATE bit stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Code {
    reversed: u32,
    bits: u32,
}

/// Derives DEFLATE canonical Huffman codes (shorter codes first, then symbol order) from `lengths`.
/// Computing instead of transcribing shares one path for literal and distance alphabets and lets
/// tests verify against the spec's exact codes.
fn canonical_codes(lengths: &[u8]) -> Vec<Code> {
    let longest = usize::from(*lengths.iter().max().unwrap_or(&0));
    let mut counts = vec![0u32; longest + 1];
    for length in lengths.iter().filter(|length| **length > 0) {
        counts[usize::from(*length)] += 1;
    }
    let mut next = vec![0u32; longest + 2];
    let mut code = 0u32;
    for bits in 1..=longest {
        code = (code + counts[bits - 1]) << 1;
        next[bits] = code;
    }
    lengths
        .iter()
        .map(|length| {
            let bits = u32::from(*length);
            if bits == 0 {
                return Code {
                    reversed: 0,
                    bits: 0,
                };
            }
            let value = next[bits as usize];
            next[bits as usize] += 1;
            Code {
                reversed: reverse_bits(value, bits),
                bits,
            }
        })
        .collect()
}

fn reverse_bits(value: u32, bits: u32) -> u32 {
    let mut reversed = 0;
    for bit in 0..bits {
        reversed |= ((value >> (bits - 1 - bit)) & 1) << bit;
    }
    reversed
}

/// DEFLATE LSB-first bit writer: DEFLATE packs bits low-bit-first while Huffman codes are
/// MSB-first.
/// [`canonical_codes`] pre-reverses codes so everything this writer emits goes out low-bit-first.
struct BitWriter {
    bytes: Vec<u8>,
    buffer: u64,
    count: u32,
}

impl BitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
            buffer: 0,
            count: 0,
        }
    }

    fn write_bits(&mut self, value: u32, bits: u32) {
        debug_assert!(bits <= 32);
        self.buffer |= u64::from(value) << self.count;
        self.count += bits;
        while self.count >= 8 {
            self.bytes.push((self.buffer & 0xff) as u8);
            self.buffer >>= 8;
            self.count -= 8;
        }
    }

    fn write_code(&mut self, code: Code) {
        self.write_bits(code.reversed, code.bits);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.bytes.push((self.buffer & 0xff) as u8);
        }
        self.bytes
    }
}

fn adler32(data: &[u8]) -> u32 {
    // The largest run that cannot overflow the 32-bit accumulators.
    const CHUNK: usize = 5552;
    const MODULUS: u32 = 65521;
    let mut low = 1u32;
    let mut high = 0u32;
    for chunk in data.chunks(CHUNK) {
        for byte in chunk {
            low += u32::from(*byte);
            high += low;
        }
        low %= MODULUS;
        high %= MODULUS;
    }
    (high << 16) | low
}

struct Crc32 {
    value: u32,
}

impl Crc32 {
    fn new() -> Self {
        Self { value: 0xffff_ffff }
    }

    fn update(&mut self, data: &[u8]) {
        for byte in data {
            self.value ^= u32::from(*byte);
            for _ in 0..8 {
                let carry = self.value & 1;
                self.value >>= 1;
                if carry != 0 {
                    self.value ^= 0xedb8_8320;
                }
            }
        }
    }

    fn finish(self) -> u32 {
        self.value ^ 0xffff_ffff
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn predecessor_history_output_baselines() {
        let mut random = 0x1234_5678u32;
        let noise: Vec<u8> = (0..WINDOW_SIZE * 3 + 257)
            .map(|_| {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                random as u8
            })
            .collect();
        let repeated: Vec<u8> = (0..WINDOW_SIZE * 4 + 513)
            .map(|i| b"SeedDesk fixed match history"[i % 27])
            .collect();
        for (data, expected) in [
            (noise, (103_939, 1_298_517_096)),
            (repeated, (1_049, 3_679_908_293)),
        ] {
            let compressed = deflate(&data);
            let mut crc = Crc32::new();
            crc.update(&compressed);
            assert_eq!((compressed.len(), crc.finish()), expected);
            assert_eq!(inflate(&zlib_stream(&data)), data);
        }
    }

    use super::*;
    use proptest::prelude::*;

    #[test]
    fn predecessor_storage_and_matches_obey_the_window_at_every_wrap() {
        for len in [
            WINDOW_SIZE - 1,
            WINDOW_SIZE,
            WINDOW_SIZE + 1,
            WINDOW_SIZE * 3 + MAX_MATCH,
        ] {
            let data = vec![42; len];
            let mut history = MatchHistory::new(len);
            assert_eq!(history.chain.len(), len.min(WINDOW_SIZE));
            assert!(history.chain.capacity() <= WINDOW_SIZE);
            for position in 0..len {
                if position > 0 && len - position >= MIN_MATCH {
                    assert_eq!(
                        longest_match(&data, position, &history.head, &history.chain),
                        ((len - position).min(MAX_MATCH), 1)
                    );
                }
                insert_hash(&data, position, &mut history.head, &mut history.chain);
            }
        }
        let mut data = vec![17; WINDOW_SIZE + MAX_MATCH + 1];
        for i in 0..MAX_MATCH {
            data[i] = (i % 7) as u8;
            data[WINDOW_SIZE + i] = (i % 7) as u8;
        }
        let mut history = MatchHistory::new(data.len());
        insert_hash(&data, 0, &mut history.head, &mut history.chain);
        assert_eq!(
            longest_match(&data, WINDOW_SIZE, &history.head, &history.chain),
            (MAX_MATCH, WINDOW_SIZE)
        );
        // Search before insertion keeps exact distance WINDOW_SIZE legal.
        insert_hash(&data, WINDOW_SIZE, &mut history.head, &mut history.chain);
        assert_eq!(history.chain[0], 0);
        history.head[hash_at(&data, WINDOW_SIZE + 1)] = 0;
        history.chain[0] = u32::MAX - 1; // an expired predecessor must never be followed
        assert_eq!(
            longest_match(&data, WINDOW_SIZE + 1, &history.head, &history.chain),
            (0, 0)
        );
        let collision = [0, 1, 0, 9, 0, 0, 32];
        assert_eq!(hash_at(&collision, 0), hash_at(&collision, 4));
        let mut history = MatchHistory::new(collision.len());
        insert_hash(&collision, 0, &mut history.head, &mut history.chain);
        assert_eq!(
            longest_match(&collision, 4, &history.head, &history.chain),
            (0, 0)
        );
    }

    /// Every chunk of an encoded image, as `(kind, payload)` in file order,
    /// with each chunk's own CRC-32 already verified.
    fn chunks(image: &[u8]) -> Vec<(String, Vec<u8>)> {
        assert_eq!(&image[..8], &SIGNATURE, "PNG signature");
        let mut chunks = Vec::new();
        let mut offset = 8;
        while offset < image.len() {
            let length = u32::from_be_bytes(image[offset..offset + 4].try_into().unwrap()) as usize;
            let kind = &image[offset + 4..offset + 8];
            let data = &image[offset + 8..offset + 8 + length];
            let stored = u32::from_be_bytes(
                image[offset + 8 + length..offset + 12 + length]
                    .try_into()
                    .unwrap(),
            );
            let mut checksum = Crc32::new();
            checksum.update(kind);
            checksum.update(data);
            assert_eq!(
                checksum.finish(),
                stored,
                "chunk {} carries a wrong CRC-32",
                String::from_utf8_lossy(kind)
            );
            chunks.push((String::from_utf8(kind.to_vec()).unwrap(), data.to_vec()));
            offset += 12 + length;
        }
        chunks
    }

    /// A DEFLATE reader for the stored and fixed-Huffman blocks this encoder
    /// emits. It exists to prove the encoder's output against the format
    /// rather than against itself.
    struct BitReader<'a> {
        data: &'a [u8],
        position: usize,
        bit: u32,
    }

    impl<'a> BitReader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self {
                data,
                position: 0,
                bit: 0,
            }
        }

        fn read_bit(&mut self) -> u32 {
            let value = (u32::from(self.data[self.position]) >> self.bit) & 1;
            self.bit += 1;
            if self.bit == 8 {
                self.bit = 0;
                self.position += 1;
            }
            value
        }

        fn read_bits(&mut self, bits: u32) -> u32 {
            (0..bits).fold(0, |value, index| value | (self.read_bit() << index))
        }

        fn align(&mut self) {
            if self.bit > 0 {
                self.bit = 0;
                self.position += 1;
            }
        }
    }

    /// Decodes one canonical Huffman symbol, most significant bit first, by
    /// walking the code lengths the way RFC 1951 describes.
    fn read_symbol(reader: &mut BitReader<'_>, lengths: &[u8]) -> usize {
        let codes = canonical_codes(lengths);
        let mut value = 0u32;
        for bits in 1..=15u32 {
            value = (value << 1) | reader.read_bit();
            for (symbol, code) in codes.iter().enumerate() {
                if code.bits == bits && reverse_bits(code.reversed, bits) == value {
                    return symbol;
                }
            }
        }
        panic!("no fixed Huffman symbol matches the stream");
    }

    fn inflate(stream: &[u8]) -> Vec<u8> {
        assert_eq!(stream[0] & 0x0f, 8, "zlib names the deflate method");
        assert_eq!(
            (u32::from(stream[0]) * 256 + u32::from(stream[1])) % 31,
            0,
            "zlib header check bits"
        );
        let literal_lengths = fixed_literal_lengths();
        let distance_lengths = [5u8; 30];
        let mut reader = BitReader::new(&stream[2..stream.len() - 4]);
        let mut out = Vec::new();
        loop {
            let final_block = reader.read_bit() == 1;
            let kind = reader.read_bits(2);
            match kind {
                0 => {
                    reader.align();
                    let length = u32::from_le_bytes([
                        reader.data[reader.position],
                        reader.data[reader.position + 1],
                        0,
                        0,
                    ]) as usize;
                    reader.position += 4;
                    out.extend_from_slice(&reader.data[reader.position..reader.position + length]);
                    reader.position += length;
                }
                1 => loop {
                    let symbol = read_symbol(&mut reader, &literal_lengths);
                    if symbol == 256 {
                        break;
                    }
                    if symbol < 256 {
                        out.push(symbol as u8);
                        continue;
                    }
                    let index = symbol - 257;
                    let length = usize::from(LENGTH_BASE[index])
                        + reader.read_bits(LENGTH_EXTRA_BITS[index]) as usize;
                    let index = read_symbol(&mut reader, &distance_lengths);
                    let distance = usize::from(DISTANCE_BASE[index])
                        + reader.read_bits(DISTANCE_EXTRA_BITS[index]) as usize;
                    for _ in 0..length {
                        out.push(out[out.len() - distance]);
                    }
                },
                other => panic!("unexpected deflate block type {other}"),
            }
            if final_block {
                break;
            }
        }
        let stored = u32::from_be_bytes(stream[stream.len() - 4..].try_into().unwrap());
        assert_eq!(adler32(&out), stored, "zlib Adler-32 of the inflated data");
        out
    }

    fn unfilter(width: usize, height: usize, filtered: &[u8]) -> Vec<u8> {
        let row_bytes = width * CHANNELS;
        assert_eq!(filtered.len(), height * (row_bytes + 1));
        let mut raw = vec![0u8; height * row_bytes];
        for row in 0..height {
            let filter = filtered[row * (row_bytes + 1)];
            let source = &filtered[row * (row_bytes + 1) + 1..(row + 1) * (row_bytes + 1)];
            for index in 0..row_bytes {
                let left = if index >= CHANNELS {
                    raw[row * row_bytes + index - CHANNELS]
                } else {
                    0
                };
                let above = if row > 0 {
                    raw[(row - 1) * row_bytes + index]
                } else {
                    0
                };
                let above_left = if row > 0 && index >= CHANNELS {
                    raw[(row - 1) * row_bytes + index - CHANNELS]
                } else {
                    0
                };
                raw[row * row_bytes + index] = match filter {
                    0 => source[index],
                    1 => source[index].wrapping_add(left),
                    2 => source[index].wrapping_add(above),
                    3 => {
                        source[index].wrapping_add(((u16::from(left) + u16::from(above)) / 2) as u8)
                    }
                    4 => source[index].wrapping_add(paeth(left, above, above_left)),
                    other => panic!("unexpected PNG filter {other}"),
                };
            }
        }
        raw
    }

    fn decode(image: &[u8], width: usize, height: usize) -> Vec<u8> {
        let chunks = chunks(image);
        let kinds = chunks
            .iter()
            .map(|(kind, _)| kind.as_str())
            .collect::<Vec<_>>();
        assert_eq!(kinds, vec!["IHDR", "sRGB", "gAMA", "cHRM", "IDAT", "IEND"]);
        assert_eq!(chunks[1].1, [0], "sRGB uses perceptual rendering intent");
        assert_eq!(
            chunks[0].1,
            [
                (width as u32).to_be_bytes().as_slice(),
                (height as u32).to_be_bytes().as_slice(),
                &[8, 2, 0, 0, 0],
            ]
            .concat()
        );
        assert_eq!(chunks[2].1, 45_455_u32.to_be_bytes());
        assert_eq!(
            chunks[3].1,
            [31_270_u32, 32_900, 64_000, 33_000, 30_000, 60_000, 15_000, 6_000]
                .into_iter()
                .flat_map(u32::to_be_bytes)
                .collect::<Vec<_>>()
        );
        unfilter(width, height, &inflate(&chunks[4].1))
    }

    fn rgb_of(rgba: &[u8]) -> Vec<u8> {
        rgba.as_chunks::<CAPTURED_CHANNELS>()
            .0
            .iter()
            .flat_map(|pixel| pixel[..CHANNELS].to_vec())
            .collect()
    }

    #[test]
    fn the_chunk_checksum_matches_the_value_every_png_ends_with() {
        // Every PNG in existence ends with this exact IEND chunk, so its CRC
        // is a known answer for the checksum this encoder computes itself.
        let mut checksum = Crc32::new();
        checksum.update(b"IEND");
        assert_eq!(checksum.finish(), 0xae42_6082);
    }

    #[test]
    fn the_stream_checksum_matches_the_specifications_own_example() {
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        assert_eq!(adler32(b""), 1);
    }

    #[test]
    fn the_fixed_huffman_tables_are_the_ones_deflate_defines() {
        let literals = canonical_codes(&fixed_literal_lengths());
        // RFC 1951 section 3.2.6 lists these four boundaries explicitly.
        for (symbol, value, bits) in [
            (0, 0b0011_0000, 8),
            (143, 0b1011_1111, 8),
            (144, 0b1_1001_0000, 9),
            (255, 0b1_1111_1111, 9),
            (256, 0b000_0000, 7),
            (279, 0b001_0111, 7),
            (280, 0b1100_0000, 8),
            (287, 0b1100_0111, 8),
        ] {
            assert_eq!(
                literals[symbol],
                Code {
                    reversed: reverse_bits(value, bits),
                    bits,
                }
            );
        }
        let distances = canonical_codes(&[5u8; 30]);
        for (symbol, value) in [(0, 0), (29, 29)] {
            assert_eq!(
                distances[symbol],
                Code {
                    reversed: reverse_bits(value, 5),
                    bits: 5,
                }
            );
        }
    }

    #[test]
    fn an_empty_deflate_stream_is_the_canonical_one() {
        // A final fixed-Huffman block holding nothing but the end-of-block
        // symbol is the shortest legal deflate stream, and every zlib
        // implementation writes it as these exact bytes.
        assert_eq!(zlib_stream(b""), vec![0x78, 0x01, 0x03, 0x00, 0, 0, 0, 1]);
    }

    #[test]
    fn canonical_srgb_metadata_precedes_pixels_with_its_standard_checksum() {
        let pixels = [0, 10, 128, 255, 255, 64, 192, 255];
        let image = encode_rgba(1, 2, &pixels).unwrap();
        // IHDR is 25 bytes after the signature. Pin the complete sRGB chunk,
        // including its independently known CRC, not just our checksum helper.
        assert_eq!(
            &image[33..46],
            &[0, 0, 0, 1, b's', b'R', b'G', b'B', 0, 0xae, 0xce, 0x1c, 0xe9]
        );
        assert_eq!(decode(&image, 1, 2), rgb_of(&pixels));
    }

    #[test]
    fn one_opaque_pixel_survives_the_round_trip() {
        let image = encode_rgba(1, 1, &[17, 34, 51, 255]).unwrap();
        assert_eq!(decode(&image, 1, 1), vec![17, 34, 51]);
    }

    #[test]
    fn a_captured_alpha_channel_is_dropped_rather_than_stored() {
        let translucent = encode_rgba(1, 1, &[17, 34, 51, 128]).unwrap();
        let opaque = encode_rgba(1, 1, &[17, 34, 51, 255]).unwrap();
        assert_eq!(translucent, opaque);
    }

    #[test]
    fn a_gradient_wider_than_one_match_survives_the_round_trip() {
        let width = 97;
        let height = 61;
        let pixels = (0..width * height)
            .flat_map(|index| {
                [
                    (index % 251) as u8,
                    (index / 7 % 199) as u8,
                    (index * 3 % 233) as u8,
                    255,
                ]
            })
            .collect::<Vec<u8>>();
        let image = encode_rgba(width as u32, height as u32, &pixels).unwrap();
        assert_eq!(decode(&image, width, height), rgb_of(&pixels));
    }

    #[test]
    fn a_repeated_row_compresses_far_below_its_raw_size() {
        // A desktop capture is mostly flat colour. Filtering turns that into
        // runs of zeroes and the match search has to collapse them, or every
        // screenshot would reach the clipboard at its full uncompressed size.
        let width = 640;
        let height = 480;
        let pixels = std::iter::repeat_n([31, 31, 31, 255], width * height)
            .flatten()
            .collect::<Vec<u8>>();
        let image = encode_rgba(width as u32, height as u32, &pixels).unwrap();
        assert!(
            image.len() * 100 < width * height * CHANNELS,
            "a uniform {width}x{height} capture encoded to {} bytes",
            image.len()
        );
        assert_eq!(decode(&image, width, height), rgb_of(&pixels));
    }

    #[test]
    fn an_image_with_no_pixels_is_refused() {
        assert!(encode_rgba(0, 4, &[]).is_err());
        assert!(encode_rgba(4, 0, &[]).is_err());
    }

    #[test]
    fn a_pixel_buffer_that_does_not_match_the_image_is_refused() {
        assert!(encode_rgba(2, 2, &[0; 15]).is_err());
        assert!(encode_rgba(2, 2, &[0; 17]).is_err());
        assert!(encode_rgba(2, 2, &[0; 16]).is_ok());
    }

    seeddesk_proptest::proptest! {
        #![cases(48)]

        #[test]
        fn every_encoded_image_decodes_back_to_its_own_pixels(
            width in 1usize..40,
            height in 1usize..40,
            seed in any::<u64>(),
        ) {
            // A cheap deterministic mix of flat runs and noise: both the match
            // search and the per-row filter choice have to be right for the
            // decoded image to come back identical.
            let mut state = seed | 1;
            let pixels = (0..width * height)
                .flat_map(|index| {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let noisy = (state >> 33) as u8;
                    let flat = (index % 5 != 0) as u8;
                    [noisy * flat, noisy.wrapping_add(7) * flat, 40, 255]
                })
                .collect::<Vec<u8>>();
            let image = encode_rgba(width as u32, height as u32, &pixels).unwrap();
            prop_assert_eq!(decode(&image, width, height), rgb_of(&pixels));
        }
    }
}

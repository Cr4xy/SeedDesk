//! Shared RFC 1951 DEFLATE/zlib/gzip decoder whose tables `crate::png` also uses for encoding.
//! Errors instead of returning truncated data; `limit` guards against decompression bombs.

pub fn inflate(stream: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let mut reader = BitReader::new(stream);
    expand(&mut reader, limit)
}

pub fn zlib(stream: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    if stream.len() < 2 {
        return Err("the compressed data is too short to carry a header".to_owned());
    }
    zlib_header([stream[0], stream[1]])?;
    let mut reader = BitReader::new(&stream[2..]);
    let out = expand(&mut reader, limit)?;
    reader.align();
    let stated = u32::from_be_bytes(reader.take(4)?.try_into().expect("four bytes"));
    if stated != adler32(&out) {
        return Err("the compressed data fails its own checksum".to_owned());
    }
    Ok(out)
}

fn zlib_header(header: [u8; 2]) -> Result<(), String> {
    if header[0] & 0x0f != 8 {
        return Err("the compressed data names a compression that does not exist".to_owned());
    }
    if (u16::from(header[0]) * 256 + u16::from(header[1])) % 31 != 0 {
        return Err("the compressed data fails its own header check".to_owned());
    }
    if header[1] & 0x20 != 0 {
        return Err("the compressed data was written against a preset dictionary".to_owned());
    }
    Ok(())
}

/// A source-data failure remains distinct from a failure writing the decoded
/// bytes, so a disk-backed consumer can preserve its own I/O error.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StreamError<E> {
    Data(String),
    Sink(E),
}

impl<E> From<String> for StreamError<E> {
    fn from(reason: String) -> Self {
        Self::Data(reason)
    }
}

/// Decode a zlib stream without retaining its compressed or expanded bytes.
/// Input can span separate borrowed chunks; output is handed over in bounded
/// runs. Only DEFLATE's fixed 32 KiB history and two fixed buffers are held.
pub(crate) fn zlib_to<I, E>(
    mut stream: I,
    limit: usize,
    put: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<usize, StreamError<E>>
where
    I: ExactSizeIterator<Item = u8>,
{
    if stream.len() < 2 {
        return Err(StreamError::Data(
            "the compressed data is too short to carry a header".to_owned(),
        ));
    }
    let header = [
        stream.next().expect("one byte"),
        stream.next().expect("one byte"),
    ];
    zlib_header(header)?;
    let mut reader = StreamReader::new(stream);
    let mut out = WindowOutput::new(limit, put);
    expand_to(&mut reader, &mut out)?;
    reader.align();
    let mut trailer = [0u8; 4];
    for byte in &mut trailer {
        *byte = reader.read_bits(8)? as u8;
    }
    if u32::from_be_bytes(trailer) != out.checksum() {
        return Err(StreamError::Data(
            "the compressed data fails its own checksum".to_owned(),
        ));
    }
    out.flush()?;
    Ok(out.len)
}

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

#[must_use]
pub fn is_gzip(bytes: &[u8]) -> bool {
    bytes.starts_with(&GZIP_MAGIC)
}

/// Decodes single- or multi-member gzip streams (skipping optional header fields and header CRC);
/// each member has independent history, CRC, and length under a cumulative `limit`.
/// Damaged later members fail the whole document; trailing bytes not starting another gzip member
/// are ignored.
pub fn gunzip(bytes: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let (mut out, mut at) = gzip_member(bytes, limit)?;
    while is_gzip(&bytes[at..]) {
        let (member, consumed) = gzip_member(&bytes[at..], limit - out.len())?;
        room(&mut out, member.len(), limit)?;
        out.extend_from_slice(&member);
        at += consumed;
    }
    Ok(out)
}

fn gzip_member(bytes: &[u8], limit: usize) -> Result<(Vec<u8>, usize), String> {
    const TEXT_EXTRA: u8 = 0x04;
    const NAME: u8 = 0x08;
    const COMMENT: u8 = 0x10;
    const HEADER_CHECK: u8 = 0x02;
    if !is_gzip(bytes) || bytes.len() < 10 {
        return Err("this is not a gzip file".to_owned());
    }
    if bytes[2] != 8 {
        return Err("this gzip file is compressed with something other than DEFLATE".to_owned());
    }
    let flags = bytes[3];
    let mut at = 10;
    if flags & TEXT_EXTRA != 0 {
        let length = usize::from(u16::from_le_bytes([
            *bytes.get(at).ok_or(ENDS_EARLY)?,
            *bytes.get(at + 1).ok_or(ENDS_EARLY)?,
        ]));
        at += 2 + length;
    }
    for flag in [NAME, COMMENT] {
        if flags & flag != 0 {
            let end = bytes
                .get(at..)
                .and_then(|rest| rest.iter().position(|byte| *byte == 0))
                .ok_or(ENDS_EARLY)?;
            at += end + 1;
        }
    }
    if flags & HEADER_CHECK != 0 {
        at += 2;
    }
    let mut reader = BitReader::new(bytes.get(at..).ok_or(ENDS_EARLY)?);
    let out = expand(&mut reader, limit)?;
    reader.align();
    let trailer = reader.take(8)?;
    let stated_checksum = u32::from_le_bytes(trailer[..4].try_into().expect("four bytes"));
    let stated_length = u32::from_le_bytes(trailer[4..].try_into().expect("four bytes"));
    let mut checksum = Crc32::new();
    checksum.update(&out);
    if checksum.finish() != stated_checksum {
        return Err("this gzip file fails its own checksum".to_owned());
    }
    // The length is stated modulo 2^32, which is all a gzip trailer can say.
    if (out.len() & 0xffff_ffff) as u32 != stated_length {
        // theme-ratchet: content
        return Err("this gzip file holds a different length than it states".to_owned());
    }
    Ok((out, at + reader.position))
}

const ENDS_EARLY: &str = "the compressed data ends early";
const TOO_MUCH: &str = "the compressed data expands to more than it may hold";

/// Read every block of one DEFLATE stream, leaving the reader just past the
/// last one, which is where a wrapper's trailer begins.
fn expand(reader: &mut BitReader<'_>, limit: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    expand_to(
        reader,
        &mut VecOutput {
            bytes: &mut out,
            limit,
        },
    )?;
    Ok(out)
}

fn expand_to<R: ReadBits, O: Output>(reader: &mut R, out: &mut O) -> Result<(), O::Error> {
    loop {
        let last = reader.read_bits(1)? == 1;
        match reader.read_bits(2)? {
            0 => {
                reader.align();
                let length = reader.read_bits(16)? as usize;
                let complement = reader.read_bits(16)? as usize;
                if length ^ 0xffff != complement {
                    return Err(String::from(
                        "a stored block of the compressed data disagrees with its own check",
                    )
                    .into());
                }
                // Check truncation before expansion allowance, as the slice
                // decoder does, even when the input crosses chunk boundaries.
                if length > reader.remaining() {
                    return Err(ENDS_EARLY.to_owned().into());
                }
                out.room(length)?;
                let mut remaining = length;
                while remaining != 0 {
                    let bytes = reader.take(remaining)?;
                    remaining -= bytes.len();
                    out.write(bytes)?;
                }
            }
            1 => block(reader, &fixed_literals()?, &fixed_distances()?, out)?,
            2 => {
                let (literals, distances) = dynamic_tables(reader)?;
                block(reader, &literals, &distances, out)?;
            }
            _ => {
                return Err("the compressed data names a block type that does not exist"
                    .to_owned()
                    .into())
            }
        }
        if last {
            return Ok(());
        }
    }
}

/// Make room for `more` bytes, refusing past `limit` and answering a refusal
/// rather than ending the program when the memory is not there.
fn room(out: &mut Vec<u8>, more: usize, limit: usize) -> Result<(), String> {
    if out.len().saturating_add(more) > limit {
        return Err(TOO_MUCH.to_owned());
    }
    out.try_reserve(more)
        .map_err(|_| "there is not enough memory to expand the compressed data".to_owned())
}

fn block<R: ReadBits, O: Output>(
    reader: &mut R,
    literals: &Huffman,
    distances: &Huffman,
    out: &mut O,
) -> Result<(), O::Error> {
    loop {
        let symbol = literals.decode(reader)?;
        match symbol {
            0..=255 => {
                out.room(1)?;
                out.write(&[symbol as u8])?;
            }
            256 => return Ok(()),
            257..=285 => {
                let index = symbol as usize - 257;
                let length = usize::from(LENGTH_BASE[index])
                    + reader.read_bits(LENGTH_EXTRA_BITS[index])? as usize;
                let distance_symbol = distances.decode(reader)? as usize;
                let base = *DISTANCE_BASE.get(distance_symbol).ok_or_else(|| {
                    "the compressed data names a back-reference that does not exist".to_owned()
                })?;
                let distance = usize::from(base)
                    + reader.read_bits(DISTANCE_EXTRA_BITS[distance_symbol])? as usize;
                if distance == 0 || distance > out.len() {
                    return Err("the compressed data copies from before its own beginning"
                        .to_owned()
                        .into());
                }
                out.room(length)?;
                for _ in 0..length {
                    let byte = out.back(distance);
                    out.write(&[byte])?;
                }
            }
            other => {
                return Err(format!(
                    "the compressed data names symbol {other}, which DEFLATE does not define"
                )
                .into())
            }
        }
    }
}

trait Output {
    type Error: From<String>;
    fn len(&self) -> usize;
    fn room(&mut self, more: usize) -> Result<(), Self::Error>;
    fn write(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;
    fn back(&self, distance: usize) -> u8;
}

struct VecOutput<'a> {
    bytes: &'a mut Vec<u8>,
    limit: usize,
}

impl Output for VecOutput<'_> {
    type Error = String;

    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn room(&mut self, more: usize) -> Result<(), String> {
        room(self.bytes, more, self.limit)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn back(&self, distance: usize) -> u8 {
        self.bytes[self.bytes.len() - distance]
    }
}

const HISTORY_BYTES: usize = 32 * 1024;
const STREAM_BUFFER_BYTES: usize = 8 * 1024;

struct WindowOutput<F> {
    history: [u8; HISTORY_BYTES],
    pending: [u8; STREAM_BUFFER_BYTES],
    pending_len: usize,
    len: usize,
    limit: usize,
    low: u32,
    high: u32,
    checksum_run: usize,
    put: F,
}

impl<F, E> WindowOutput<F>
where
    F: FnMut(&[u8]) -> Result<(), E>,
{
    fn new(limit: usize, put: F) -> Self {
        Self {
            history: [0; HISTORY_BYTES],
            pending: [0; STREAM_BUFFER_BYTES],
            pending_len: 0,
            len: 0,
            limit,
            low: 1,
            high: 0,
            checksum_run: 0,
            put,
        }
    }

    fn checksum(&self) -> u32 {
        ((self.high % 65_521) << 16) | (self.low % 65_521)
    }

    fn flush(&mut self) -> Result<(), StreamError<E>> {
        if self.pending_len != 0 {
            (self.put)(&self.pending[..self.pending_len]).map_err(StreamError::Sink)?;
            self.pending_len = 0;
        }
        Ok(())
    }
}

impl<F, E> Output for WindowOutput<F>
where
    F: FnMut(&[u8]) -> Result<(), E>,
{
    type Error = StreamError<E>;

    fn len(&self) -> usize {
        self.len
    }

    fn room(&mut self, more: usize) -> Result<(), Self::Error> {
        if self.len.saturating_add(more) > self.limit {
            return Err(StreamError::Data(TOO_MUCH.to_owned()));
        }
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        for byte in bytes {
            self.history[self.len % HISTORY_BYTES] = *byte;
            self.len += 1;
            self.low += u32::from(*byte);
            self.high += self.low;
            self.checksum_run += 1;
            // The same maximal safe accumulator run used by adler32.
            if self.checksum_run == 5_552 {
                self.low %= 65_521;
                self.high %= 65_521;
                self.checksum_run = 0;
            }
            self.pending[self.pending_len] = *byte;
            self.pending_len += 1;
            if self.pending_len == self.pending.len() {
                self.flush()?;
            }
        }
        Ok(())
    }

    fn back(&self, distance: usize) -> u8 {
        self.history[(self.len - distance) % HISTORY_BYTES]
    }
}

/// Stored blocks can borrow a whole slice or take a bounded run from a
/// noncontiguous input. Both readers feed the same block and Huffman decoder.
trait ReadBits {
    fn read_bits(&mut self, count: u32) -> Result<u32, String>;
    fn align(&mut self);
    fn remaining(&self) -> usize;
    fn take(&mut self, count: usize) -> Result<&[u8], String>;
}

struct StreamReader<I> {
    bytes: I,
    current: u8,
    bit: u32,
    buffer: [u8; STREAM_BUFFER_BYTES],
}

impl<I: ExactSizeIterator<Item = u8>> StreamReader<I> {
    fn new(bytes: I) -> Self {
        Self {
            bytes,
            current: 0,
            bit: 0,
            buffer: [0; STREAM_BUFFER_BYTES],
        }
    }
}

impl<I: ExactSizeIterator<Item = u8>> ReadBits for StreamReader<I> {
    fn read_bits(&mut self, count: u32) -> Result<u32, String> {
        let mut value = 0;
        for index in 0..count {
            if self.bit == 0 {
                self.current = self.bytes.next().ok_or(ENDS_EARLY)?;
            }
            value |= u32::from((self.current >> self.bit) & 1) << index;
            self.bit = (self.bit + 1) % 8;
        }
        Ok(value)
    }

    fn align(&mut self) {
        self.bit = 0;
    }

    fn remaining(&self) -> usize {
        self.bytes.len()
    }

    fn take(&mut self, count: usize) -> Result<&[u8], String> {
        let count = count.min(self.buffer.len());
        for byte in &mut self.buffer[..count] {
            *byte = self.bytes.next().ok_or(ENDS_EARLY)?;
        }
        Ok(&self.buffer[..count])
    }
}

/// How the bits of a compressed stream are read: least significant first,
/// which is the order DEFLATE is written in.
struct BitReader<'a> {
    bytes: &'a [u8],
    position: usize,
    bit: u32,
}

impl<'a> BitReader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            position: 0,
            bit: 0,
        }
    }

    fn read_bits(&mut self, count: u32) -> Result<u32, String> {
        let mut value = 0;
        for index in 0..count {
            let byte = *self.bytes.get(self.position).ok_or(ENDS_EARLY)?;
            value |= u32::from((byte >> self.bit) & 1) << index;
            self.bit += 1;
            if self.bit == 8 {
                self.bit = 0;
                self.position += 1;
            }
        }
        Ok(value)
    }

    /// Step to the start of the next whole byte, which a stored block and a
    /// wrapper's trailer begin at.
    fn align(&mut self) {
        if self.bit != 0 {
            self.bit = 0;
            self.position += 1;
        }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], String> {
        let end = self
            .position
            .checked_add(count)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(ENDS_EARLY)?;
        let taken = &self.bytes[self.position..end];
        self.position = end;
        Ok(taken)
    }
}

impl ReadBits for BitReader<'_> {
    fn read_bits(&mut self, count: u32) -> Result<u32, String> {
        self.read_bits(count)
    }

    fn align(&mut self) {
        self.align();
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }

    fn take(&mut self, count: usize) -> Result<&[u8], String> {
        self.take(count)
    }
}

/// One canonical Huffman code, held as the shape DEFLATE defines it by: how
/// many codes there are of each length, and the symbols in code order.
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    /// The code a list of per-symbol code lengths describes. A length of
    /// nought means the symbol has no code at all.
    fn from_lengths(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u16; 16];
        for length in lengths {
            if usize::from(*length) >= counts.len() {
                return Err("the compressed data names a code longer than DEFLATE has".to_owned());
            }
            counts[usize::from(*length)] += 1;
        }
        counts[0] = 0;
        let mut offsets = [0u16; 16];
        for length in 1..16 {
            offsets[length] = offsets[length - 1] + counts[length - 1];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (symbol, length) in lengths.iter().enumerate() {
            if *length != 0 {
                symbols[usize::from(offsets[usize::from(*length)])] = u16::try_from(symbol)
                    .map_err(|_| "the compressed data names too many symbols".to_owned())?;
                offsets[usize::from(*length)] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut impl ReadBits) -> Result<u16, String> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for length in 1..16 {
            code |= reader.read_bits(1)? as i32;
            let count = i32::from(self.counts[length]);
            if code - first < count {
                let at = usize::try_from(index + code - first)
                    .ok()
                    .filter(|at| *at < self.symbols.len())
                    .ok_or("the compressed data holds a code no table defines")?;
                return Ok(self.symbols[at]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("the compressed data holds a code no table defines".to_owned())
    }
}

fn fixed_literals() -> Result<Huffman, String> {
    Huffman::from_lengths(&fixed_literal_lengths())
}

fn fixed_distances() -> Result<Huffman, String> {
    Huffman::from_lengths(&[5u8; 30])
}

fn dynamic_tables(reader: &mut impl ReadBits) -> Result<(Huffman, Huffman), String> {
    /// The order the code-length code's own lengths are written in.
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let literals = reader.read_bits(5)? as usize + 257;
    let distances = reader.read_bits(5)? as usize + 1;
    let code_lengths = reader.read_bits(4)? as usize + 4;
    if literals > 286 || distances > 30 {
        return Err("the compressed data names more codes than DEFLATE defines".to_owned());
    }
    let mut lengths = [0u8; 19];
    for index in ORDER.iter().take(code_lengths) {
        lengths[*index] = reader.read_bits(3)? as u8;
    }
    let code = Huffman::from_lengths(&lengths)?;

    let mut all = Vec::with_capacity(literals + distances);
    while all.len() < literals + distances {
        let symbol = code.decode(reader)?;
        match symbol {
            0..=15 => all.push(symbol as u8),
            16 => {
                let last = *all
                    .last()
                    .ok_or("the compressed data repeats a code length before stating one")?;
                let repeat = 3 + reader.read_bits(2)?;
                all.extend(std::iter::repeat_n(last, repeat as usize));
            }
            17 => {
                let repeat = 3 + reader.read_bits(3)?;
                all.extend(std::iter::repeat_n(0, repeat as usize));
            }
            18 => {
                let repeat = 11 + reader.read_bits(7)?;
                all.extend(std::iter::repeat_n(0, repeat as usize));
            }
            other => {
                return Err(format!(
                    "the compressed data names code length symbol {other}"
                ))
            }
        }
    }
    if all.len() != literals + distances {
        return Err("the compressed data overruns the code lengths it declared".to_owned());
    }
    Ok((
        Huffman::from_lengths(&all[..literals])?,
        Huffman::from_lengths(&all[literals..])?,
    ))
}

/// The code lengths of the literal code every fixed-Huffman block uses, which
/// a writer encodes with as a reader decodes with.
pub(crate) fn fixed_literal_lengths() -> [u8; 288] {
    let mut lengths = [8u8; 288];
    lengths[144..256].fill(9);
    lengths[256..280].fill(7);
    lengths
}

/// What each length symbol stands for, and how many extra bits follow it.
pub(crate) const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
pub(crate) const LENGTH_EXTRA_BITS: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
/// What each distance symbol stands for, and how many extra bits follow it.
pub(crate) const DISTANCE_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12_289, 16_385, 24_577,
];
pub(crate) const DISTANCE_EXTRA_BITS: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

pub(crate) fn adler32(data: &[u8]) -> u32 {
    // The largest run that cannot overflow the accumulators.
    const CHUNK: usize = 5_552;
    const MODULUS: u32 = 65_521;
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

/// CRC-32 of the uncompressed bytes, as used by gzip, PNG and ZIP.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut checksum = Crc32::new();
    checksum.update(bytes);
    checksum.finish()
}

pub(crate) struct Crc32 {
    value: u32,
}

impl Crc32 {
    pub(crate) const fn new() -> Self {
        Self { value: 0xffff_ffff } // theme-ratchet: content
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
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

    pub(crate) const fn finish(self) -> u32 {
        self.value ^ 0xffff_ffff // theme-ratchet: content
    }
}

#[cfg(test)]
mod tests {
    use super::{adler32, gunzip, inflate, is_gzip, zlib, Crc32};

    #[test]
    fn streamed_zlib_matches_the_slice_reader_through_history_wrap_and_damage() {
        let raw: Vec<u8> = (0..100_000).map(|index| (index % 37) as u8).collect();
        let mut streams = vec![crate::png::zlib_stream(&raw), wrapped_runs()];
        let mut dynamic = vec![0x78, 0x01];
        dynamic.extend_from_slice(SHEET);
        dynamic.extend_from_slice(&adler32(SHEET_TEXT.as_bytes()).to_be_bytes());
        streams.push(dynamic);
        let mut uncompressed = vec![0x78, 0x01];
        uncompressed.extend(stored(b"a stored block"));
        uncompressed.extend_from_slice(&adler32(b"a stored block").to_be_bytes());
        streams.push(uncompressed);
        let mut full_stored = vec![0x78, 0x01];
        full_stored.extend(stored(&raw[..65_535]));
        full_stored.extend_from_slice(&adler32(&raw[..65_535]).to_be_bytes());
        streams.push(full_stored);
        for stream in streams {
            let expected = zlib(&stream, 100_000).unwrap();
            let mut actual = Vec::new();
            let count = super::zlib_to(stream.iter().copied(), expected.len(), |run| {
                assert!(run.len() <= super::STREAM_BUFFER_BYTES);
                actual.extend_from_slice(run);
                Ok::<_, ()>(())
            })
            .unwrap();
            assert_eq!(count, expected.len());
            assert_eq!(actual, expected);
            // Start near the end on long streams to cover final-block and checksum truncation
            // without quadratic runtime.
            let from = if expected.len() < 1000 {
                0
            } else {
                stream.len() - 20
            };
            for end in from..stream.len() {
                let prefix = &stream[..end];
                let memory = zlib(prefix, 100_000).unwrap_err();
                let indexed = super::zlib_to(prefix.iter().copied(), 100_000, |_| Ok::<_, ()>(()))
                    .unwrap_err();
                assert_eq!(indexed, super::StreamError::Data(memory));
            }
            let mut damaged = stream.clone();
            *damaged.last_mut().unwrap() ^= 1;
            assert_eq!(
                super::zlib_to(damaged.iter().copied(), 100_000, |_| Ok::<_, ()>(())),
                Err(super::StreamError::Data(
                    zlib(&damaged, 100_000).unwrap_err()
                ))
            );
            if !expected.is_empty() {
                assert_eq!(
                    super::zlib_to(stream.iter().copied(), expected.len() - 1, |_| Ok::<_, ()>(
                        ()
                    )),
                    Err(super::StreamError::Data(
                        zlib(&stream, expected.len() - 1).unwrap_err()
                    ))
                );
            }
        }
        let encoded = crate::png::zlib_stream(&raw);
        assert_eq!(
            super::zlib_to(encoded.iter().copied(), raw.len(), |_| Err(
                "scratch write failed"
            )),
            Err(super::StreamError::Sink("scratch write failed"))
        );
    }

    fn stored(data: &[u8]) -> Vec<u8> {
        let mut stream = vec![0x01];
        let length = u16::try_from(data.len()).expect("a short block");
        stream.extend_from_slice(&length.to_le_bytes());
        stream.extend_from_slice(&(!length).to_le_bytes());
        stream.extend_from_slice(data);
        stream
    }

    #[test]
    fn a_stored_block_comes_back_exactly_as_it_went_in() {
        let text = b"<table:table table:name=\"Rainfall\"/>";
        assert_eq!(inflate(&stored(text), 4096).expect("the block"), text);
        assert_eq!(inflate(&stored(b""), 4096).expect("nothing"), b"");
    }

    /// Independently compressed DEFLATE fixtures (unproducible by this file, preventing circular
    /// tests).
    /// `RUNS` is a fixed-Huffman block with back-references; `SHEET` is a dynamic-Huffman block
    /// from a real spreadsheet.
    const RUNS: &[u8] = &[0x4b, 0x4c, 0x24, 0x15, 0x24, 0x91, 0x0c, 0x00];
    const SHEET: &[u8] = &[
        0x25, 0xce, 0x41, 0x0e, 0x82, 0x30, 0x10, 0x85, 0xe1, 0x7d, 0x4f, 0xd1, 0x03, 0x48, 0x99,
        0x96, 0x8a, 0xe8, 0x6c, 0xdd, 0xea, 0xc2, 0x78, 0x81, 0x06, 0x06, 0x68, 0x2c, 0xad, 0x69,
        0xab, 0x04, 0x4e, 0x2f, 0xc4, 0xfd, 0xf7, 0xe7, 0xbd, 0xab, 0xc9, 0x84, 0x0f, 0x63, 0x7d,
        0x6f, 0x9c, 0xc3, 0x27, 0x4d, 0x6f, 0x8a, 0x26, 0x7f, 0x22, 0xe1, 0x3d, 0x64, 0x4a, 0x0c,
        0xaa, 0x12, 0x64, 0xa9, 0x6a, 0xd4, 0x42, 0xa1, 0x94, 0xe8, 0xec, 0x30, 0x66, 0xde, 0x45,
        0xbb, 0xae, 0x8e, 0x98, 0x02, 0x55, 0x17, 0x50, 0x15, 0xa0, 0x10, 0x04, 0xa0, 0xd4, 0xd8,
        0x3a, 0x32, 0x91, 0xa7, 0x97, 0xdd, 0xda, 0x4a, 0x54, 0x62, 0x17, 0x28, 0x95, 0xa8, 0xf1,
        0x8c, 0x23, 0x99, 0xef, 0xc2, 0xd3, 0x18, 0x66, 0x8a, 0x89, 0xdd, 0x4c, 0x6c, 0x47, 0xae,
        0x0f, 0xfc, 0x4f, 0x44, 0xb3, 0x31, 0x9c, 0xad, 0xef, 0x16, 0x6e, 0xfa, 0x4c, 0xd1, 0x87,
        0xe0, 0x19, 0xe8, 0x72, 0x7b, 0xb0, 0x0b, 0x0e, 0xa7, 0x8b, 0x3c, 0x6e, 0x33, 0x1a, 0x1b,
        0x9c, 0x42, 0xf4, 0xd6, 0x0f, 0xbc, 0x0f, 0x03, 0xfb, 0x01,
    ];
    const SHEET_TEXT: &str = concat!(
        "Date;Rainfall;Temperature;Notes\n",
        "03/01/26;4.2;11;light drizzle\n",
        "2026-03-02;0.0;14;clear skies\n",
        "3.3.2026;12.6;9;heavy showers\n",
        "March 4, 2026;1.8;12;windy afternoon\n",
        "04/03/2026 07:15;0.4;8;morning fog\n",
    );

    #[test]
    fn a_fixed_huffman_block_expands_through_its_own_back_references() {
        let expanded = inflate(RUNS, 4096).expect("the stream");
        assert_eq!(
            String::from_utf8(expanded).expect("text"),
            format!("{}{}", "a".repeat(50), "b".repeat(50))
        );
    }

    #[test]
    fn a_dynamic_huffman_block_written_elsewhere_expands_to_what_it_held() {
        let expanded = inflate(SHEET, 4096).expect("the stream");
        assert_eq!(String::from_utf8(expanded).expect("text"), SHEET_TEXT);
    }

    #[test]
    fn a_stream_that_expands_past_what_it_may_hold_is_refused() {
        let refusal = inflate(SHEET, 8).expect_err("a refusal");
        assert!(refusal.contains("more than it may hold"), "{refusal}");
        let refusal = inflate(&stored(b"0123456789"), 4).expect_err("a refusal");
        assert!(refusal.contains("more than it may hold"), "{refusal}");
        assert_eq!(
            inflate(&stored(b"0123456789"), 10).expect("exactly the limit"),
            b"0123456789"
        );
    }

    #[test]
    fn a_damaged_stream_is_refused_rather_than_half_read() {
        assert!(
            inflate(b"", 4096).is_err(),
            "nothing at all is not a stream"
        );
        // A block type of three exists in no version of DEFLATE.
        assert!(inflate(&[0x07], 4096).is_err());
        // A stored block whose check does not match its own length.
        assert!(inflate(&[0x01, 0x04, 0x00, 0x00, 0x00, 1, 2, 3, 4], 4096).is_err());
        // A stored block that stops before the bytes it promised.
        assert!(inflate(&[0x01, 0x04, 0x00, 0xfb, 0xff, 1, 2], 4096).is_err());
        let mut truncated = SHEET.to_vec();
        truncated.truncate(6);
        assert!(inflate(&truncated, 4096).is_err());
    }

    /// A zlib stream around [`RUNS`]: the header a compressor writes for its
    /// default window, the stream, and the Adler-32 of what it holds.
    fn wrapped_runs() -> Vec<u8> {
        let mut stream = vec![0x78, 0x9c];
        stream.extend_from_slice(RUNS);
        let held = format!("{}{}", "a".repeat(50), "b".repeat(50));
        stream.extend_from_slice(&adler32(held.as_bytes()).to_be_bytes());
        stream
    }

    #[test]
    fn a_zlib_stream_is_read_through_its_header_and_its_checksum() {
        let expanded = zlib(&wrapped_runs(), 4096).expect("the stream");
        assert_eq!(expanded.len(), 100);
        let mut patched = wrapped_runs();
        let last = patched.len() - 1;
        patched[last] ^= 1;
        let refusal = zlib(&patched, 4096).expect_err("a refusal");
        assert!(refusal.contains("checksum"), "{refusal}");
        let mut foreign = wrapped_runs();
        foreign[0] = 0x79;
        assert!(zlib(&foreign, 4096).is_err(), "no such compression method");
        let mut checked = wrapped_runs();
        checked[1] = 0x9d;
        assert!(zlib(&checked, 4096).is_err(), "the header fails its check");
        assert!(zlib(&[0x78], 4096).is_err(), "too short for a header");
        assert!(zlib(&wrapped_runs()[..12], 4096).is_err(), "no checksum");
    }

    /// A gzip file written by a compressor elsewhere, holding exactly
    /// [`SITEMAP`].
    const SITEMAP_GZ: &[u8] = &[
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x03, 0x4d, 0x8f, 0xb1, 0x0e, 0x83,
        0x30, 0x0c, 0x44, 0x7f, 0x05, 0xb1, 0x07, 0x77, 0x2d, 0x4a, 0xb3, 0xf4, 0x4b, 0x22, 0xb0,
        0x02, 0x92, 0x13, 0x47, 0xd8, 0x28, 0xf4, 0xef, 0x21, 0x90, 0xa1, 0x93, 0x6d, 0xdd, 0xbd,
        0x3b, 0xd9, 0xee, 0x1b, 0x09, 0x6a, 0x77, 0x44, 0x4a, 0x32, 0x26, 0x2c, 0xf2, 0xe9, 0x17,
        0xd5, 0x3c, 0x02, 0x94, 0x52, 0x86, 0xc0, 0x1c, 0x08, 0x87, 0x89, 0x23, 0xc8, 0xb4, 0x60,
        0xf4, 0x02, 0xb2, 0xea, 0x35, 0xb3, 0xa9, 0x5e, 0x78, 0x0d, 0xef, 0xde, 0xd9, 0x2b, 0xc3,
        0x59, 0xe2, 0xc9, 0x55, 0x52, 0x1a, 0x8a, 0x87, 0x8f, 0xb9, 0xb1, 0xde, 0x10, 0xa7, 0x60,
        0x44, 0x79, 0xfb, 0x19, 0xa1, 0x3d, 0x58, 0xa8, 0x76, 0x5b, 0x33, 0xee, 0xd2, 0xb6, 0xea,
        0xaa, 0x84, 0xee, 0xcb, 0x31, 0x6f, 0x28, 0x82, 0x73, 0xb7, 0xa0, 0x9f, 0x69, 0x4d, 0x68,
        0xe1, 0x4f, 0x6f, 0xc7, 0xc3, 0xc1, 0x5d, 0x0e, 0xcf, 0x1b, 0xee, 0x04, 0x3b, 0x08, 0xd0,
        0xc5, 0xcf, 0x00, 0x00, 0x00,
    ];
    const SITEMAP: &str = concat!(
        "<urlset xmlns:news=\"http://www.google.com/schemas/sitemap-news/0.9\">",
        "<url><loc>https://www.example.com/a-long-story-slug</loc>",
        "<news:news><news:title>Compressed headline</news:title></news:news></url></urlset>",
    );

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
        bytes.extend(stored(data));
        let mut crc = Crc32::new();
        crc.update(data);
        bytes.extend(crc.finish().to_le_bytes());
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes
    }

    #[test]
    fn consecutive_gzip_members_are_one_complete_document() {
        let mut bytes = gzip(b"<doc>");
        bytes.extend(gzip(b"tail</doc>"));
        let expected = b"<doc>tail</doc>";
        assert_eq!(gunzip(&bytes, expected.len()).unwrap(), expected);
        assert!(gunzip(&bytes, expected.len() - 1).is_err());
        for suffix in [vec![0; 8], b"trailing bytes".to_vec(), vec![0x1f]] {
            let mut padded = bytes.clone();
            padded.extend(suffix);
            assert_eq!(gunzip(&padded, expected.len()).unwrap(), expected);
        }
        let mut optional = gzip(b"");
        optional[3] = 0x1e;
        optional.splice(10..10, [2, 0, 1, 2, b'n', 0, b'c', 0, 0, 0]);
        optional.extend(gzip(b"tail"));
        assert_eq!(gunzip(&optional, 4).unwrap(), b"tail");
    }

    #[test]
    fn a_damaged_later_gzip_member_never_returns_a_prefix() {
        let first = gzip(b"prefix");
        let second = gzip(b"tail");
        for index in [2, 13, second.len() - 8, second.len() - 4] {
            let mut damaged = second.clone();
            damaged[index] ^= 1;
            let mut bytes = first.clone();
            bytes.extend(damaged);
            assert!(gunzip(&bytes, 100).is_err(), "damaged byte {index}");
        }
        for length in 2..second.len() {
            let mut bytes = first.clone();
            bytes.extend_from_slice(&second[..length]);
            assert!(gunzip(&bytes, 100).is_err(), "cut at {length}");
        }
        // Fixed-Huffman (len=3, dist=1) in a fresh member; would only decode if history leaked
        // across members.
        let mut invalid = gzip(b"aaa");
        invalid.splice(10..invalid.len() - 8, [0x03, 0x02, 0x00]);
        let mut bytes = first;
        bytes.extend(invalid);
        assert!(gunzip(&bytes, 100)
            .unwrap_err()
            .contains("before its own beginning"));
    }

    #[test]
    fn a_gzipped_document_is_the_document() {
        assert!(is_gzip(SITEMAP_GZ));
        assert!(!is_gzip(SITEMAP.as_bytes()));
        let expanded = gunzip(SITEMAP_GZ, 4096).expect("the file");
        assert_eq!(String::from_utf8(expanded).expect("text"), SITEMAP);
    }

    #[test]
    fn a_gzip_header_with_a_name_in_it_is_stepped_over() {
        let mut named = SITEMAP_GZ[..10].to_vec();
        named[3] = 0x08;
        named.extend_from_slice(b"news.xml\0");
        named.extend_from_slice(&SITEMAP_GZ[10..]);
        let expanded = gunzip(&named, 4096).expect("the file");
        assert_eq!(String::from_utf8(expanded).expect("text"), SITEMAP);
    }

    #[test]
    fn a_damaged_cut_or_foreign_gzip_file_is_refused() {
        assert!(gunzip(b"<urlset/>", 4096).is_err());
        assert!(gunzip(&SITEMAP_GZ[..8], 4096).is_err());
        let mut other = SITEMAP_GZ.to_vec();
        other[2] = 9;
        assert!(gunzip(&other, 4096).is_err());
        assert!(gunzip(SITEMAP_GZ, 16).is_err(), "past its limit");
        let mut unnamed = SITEMAP_GZ[..10].to_vec();
        unnamed[3] = 0x08;
        unnamed.extend_from_slice(b"no terminator");
        assert!(gunzip(&unnamed, 4096).is_err());
        let refusal = gunzip(&SITEMAP_GZ[..SITEMAP_GZ.len() - 4], 4096).expect_err("cut short");
        assert!(refusal.contains("ends early"), "{refusal}");
        let mut patched = SITEMAP_GZ.to_vec();
        let checksum = patched.len() - 8;
        patched[checksum] ^= 1;
        let refusal = gunzip(&patched, 4096).expect_err("a wrong checksum");
        assert!(refusal.contains("checksum"), "{refusal}");
        let mut longer = SITEMAP_GZ.to_vec();
        let length = longer.len() - 4;
        longer[length] ^= 1;
        let refusal = gunzip(&longer, 4096).expect_err("a wrong length");
        assert!(refusal.contains("length"), "{refusal}");
    }

    #[test]
    fn the_checksums_are_the_ones_the_formats_define() {
        // The check values every description of the two algorithms states.
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        let mut crc = Crc32::new();
        crc.update(b"123456789");
        assert_eq!(crc.finish(), 0xcbf4_3926);
        assert_eq!(super::crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(super::crc32(b""), 0);
    }
}

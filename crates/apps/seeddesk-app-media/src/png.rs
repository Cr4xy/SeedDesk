//! Self-contained PNG codec (straight RGBA): keeps app deps limited to their GUI toolkit and shares
//! `crate::deflate` for exact test bytes.
//! Decodes all colour types/depths/Adam7; encodes 8-bit RGBA, or RGB when every pixel is opaque, so
//! any image survives losslessly.

use crate::deflate::{
    adler32, fixed_literal_lengths, zlib, Crc32, DISTANCE_BASE, DISTANCE_EXTRA_BITS, LENGTH_BASE,
    LENGTH_EXTRA_BITS,
};

mod indexed;
pub(crate) use indexed::decode_indexed;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// The largest picture a reader takes in: along one edge, and in total. A
/// file claiming to be larger is refused before any of it is allocated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_edge: u32,
    pub max_pixels: u64,
}

impl Limits {
    /// Decompression bomb cap if header lies: 8 bytes/pixel covers 16-bit RGBA, plus filter and
    /// partial trailing bytes across all 7 Adam7 passes.
    fn max_inflated_bytes(self) -> usize {
        let bytes = self
            .max_pixels
            .saturating_mul(8)
            .saturating_add(u64::from(self.max_edge).saturating_mul(4))
            .saturating_add(64);
        usize::try_from(bytes).unwrap_or(usize::MAX)
    }
}

/// One picture as PNG carries it: `width * height` pixels, row by row from the
/// top left, each four bytes of red, green, blue and straight alpha.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decodes a PNG to straight-alpha RGBA, folding any colour-key transparency into per-pixel alpha
/// so edits preserve it.
/// Errors on non-PNG input, exceeded `limits`, mismatched decompressed size, or bad IHDR/PLTE/tRNS
/// CRCs.
pub fn decode(bytes: &[u8], limits: Limits) -> Result<Pixels, String> {
    let read = Read::parse(bytes, limits)?;
    let count = read.header.pixel_count();
    let mut rgba = Vec::new();
    let size = Some((read.header.width, read.header.height));
    crate::picture::memory::reserve(&mut rgba, count * 4, size)
        .map_err(|_| "there is not enough memory to hold this picture".to_owned())?;
    rgba.resize(count * 4, 0);
    read.each_pixel(|index, pixel| rgba[index * 4..index * 4 + 4].copy_from_slice(&pixel))?;
    Ok(Pixels {
        width: read.header.width,
        height: read.header.height,
        rgba,
    })
}

/// Reads one PNG file to be shown: its size and its pixels in a
/// [`crate::picture::Picture`]'s order, with a colour key honoured.
pub(crate) fn decode_shown(bytes: &[u8], limits: Limits) -> Result<(u32, u32, Vec<u32>), String> {
    let read = Read::parse(bytes, limits)?;
    let count = read.header.pixel_count();
    let mut argb = Vec::new();
    let size = Some((read.header.width, read.header.height));
    crate::picture::memory::reserve(&mut argb, count, size)
        .map_err(|_| "there is not enough memory to hold this picture".to_owned())?;
    argb.resize(count, 0);
    read.each_pixel(|index, [red, green, blue, alpha]| {
        argb[index] = crate::picture::argb(red, green, blue, alpha);
    })?;
    Ok((read.header.width, read.header.height, argb))
}

struct Read {
    header: Header,
    palette: Vec<[u8; 4]>,
    key: Option<[u16; 3]>,
    rows: Vec<u8>,
}

impl Read {
    fn parse(bytes: &[u8], limits: Limits) -> Result<Self, String> {
        if bytes.len() < SIGNATURE.len() || bytes[..SIGNATURE.len()] != SIGNATURE {
            return Err("that is not a PNG picture".to_owned());
        }
        let mut position = SIGNATURE.len();
        let mut header: Option<Header> = None;
        let mut palette: Vec<[u8; 4]> = Vec::new();
        let mut key = None;
        let mut compressed: Vec<u8> = Vec::new();
        while position + 8 <= bytes.len() {
            let length = u32::from_be_bytes(bytes[position..position + 4].try_into().expect("four"))
                as usize;
            let kind = &bytes[position + 4..position + 8];
            let start = position + 8;
            let end = start
                .checked_add(length)
                .ok_or("this PNG's chunks reach past the end of the file")?;
            let crc_end = end
                .checked_add(4)
                .filter(|end| *end <= bytes.len())
                .ok_or("this PNG's chunks reach past the end of the file")?;
            let data = &bytes[start..end];
            // Only check CRCs for IHDR/PLTE/tRNS; damaged CRCs on ignored chunks or zlib-checked
            // IDAT stay readable.
            if matches!(kind, b"IHDR" | b"PLTE" | b"tRNS") {
                let mut checksum = Crc32::new();
                checksum.update(kind);
                checksum.update(data);
                let stored = u32::from_be_bytes(bytes[end..crc_end].try_into().expect("four"));
                if checksum.finish() != stored {
                    return Err("this PNG has a damaged chunk checksum".to_owned());
                }
            }
            match kind {
                // The format allows exactly one header. A second one would
                // change the size after the first was checked and admitted.
                b"IHDR" if header.is_some() => {
                    return Err("this PNG states its size twice".to_owned());
                }
                b"IHDR" => header = Some(Header::parse(data, limits)?),
                b"PLTE" => {
                    palette = data
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .map(|colour| [colour[0], colour[1], colour[2], 255])
                        .collect();
                }
                b"tRNS" => {
                    let header = header
                        .as_ref()
                        .ok_or("this PNG states its transparency before its size")?;
                    apply_transparency(header, &mut palette, data);
                    key = colour_key(header, data);
                }
                b"IDAT" => {
                    compressed.try_reserve(data.len()).map_err(|_| {
                        "there is not enough memory to read this picture".to_owned()
                    })?;
                    compressed.extend_from_slice(data);
                }
                b"IEND" => break,
                _ => {}
            }
            position = crc_end;
        }
        let header = header.ok_or("this PNG carries no size")?;
        if compressed.is_empty() {
            return Err("this PNG carries no picture".to_owned());
        }
        let expected = header.filtered_bytes()?;
        let raw = zlib(&compressed, expected)?;
        let rows = unfilter(&header, &raw)?;
        Ok(Self {
            header,
            palette,
            key,
            rows,
        })
    }

    /// Hands every pixel, as eight-bit red, green, blue and alpha, to `put`
    /// with its index in the whole picture, row by row from the top left.
    /// An interlaced picture's passes each put their own share of the pixels.
    fn each_pixel(&self, mut put: impl FnMut(usize, [u8; 4])) -> Result<(), String> {
        let header = &self.header;
        let width = header.width as usize;
        let channels = header.channels();
        let mut offset = 0;
        for pass in header.passes() {
            let row_bytes = header.row_bytes(pass.width);
            for row_index in 0..pass.height as usize {
                let row = &self.rows[offset + row_index * row_bytes..][..row_bytes];
                let y = pass.top as usize + row_index * pass.down as usize;
                for column in 0..pass.width as usize {
                    let mut samples = [0u16; 4];
                    for (channel, value) in samples.iter_mut().take(channels).enumerate() {
                        *value = sample(row, column * channels + channel, header.depth);
                    }
                    let x = pass.left as usize + column * pass.across as usize;
                    put(
                        y * width + x,
                        header.pixel(samples, &self.palette, self.key)?,
                    );
                }
            }
            offset += row_bytes * pass.height as usize;
        }
        Ok(())
    }
}

struct Header {
    width: u32,
    height: u32,
    depth: u8,
    colour_type: u8,
    interlaced: bool,
    limits: Limits,
}

#[derive(Clone, Copy)]
struct Pass {
    left: u32,
    top: u32,
    across: u32,
    down: u32,
    width: u32,
    height: u32,
}

/// The seven passes of the Adam7 interlace, as the specification lays them
/// out: first column, first row, column step, row step.
const ADAM7: [(u32, u32, u32, u32); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

impl Header {
    fn parse(data: &[u8], limits: Limits) -> Result<Self, String> {
        if data.len() != 13 {
            return Err(format!(
                "this PNG's header chunk is {} bytes, not thirteen",
                data.len()
            ));
        }
        let header = Self {
            width: u32::from_be_bytes(data[0..4].try_into().expect("four")),
            height: u32::from_be_bytes(data[4..8].try_into().expect("four")),
            depth: data[8],
            colour_type: data[9],
            interlaced: data[12] == 1,
            limits,
        };
        let pixels = u64::from(header.width) * u64::from(header.height);
        if header.width == 0
            || header.height == 0
            || header.width > limits.max_edge
            || header.height > limits.max_edge
            || pixels > limits.max_pixels
            || usize::try_from(pixels)
                .ok()
                .and_then(|count| count.checked_mul(4))
                .is_none_or(|bytes| bytes > isize::MAX as usize)
            || usize::try_from(header.width)
                .ok()
                .and_then(|width| width.checked_mul(64))
                .is_none()
        {
            return Err(format!(
                "a {}x{} picture is larger than this app can hold",
                header.width, header.height
            ));
        }
        if data[10] != 0 || data[11] != 0 {
            return Err(
                "this PNG names a compression or filter method that does not exist".to_owned(),
            );
        }
        if data[12] > 1 {
            return Err("this PNG names an interlace method that does not exist".to_owned());
        }
        let allowed: &[u8] = match header.colour_type {
            0 => &[1, 2, 4, 8, 16],
            3 => &[1, 2, 4, 8], // theme-ratchet: content
            2 | 4 | 6 => &[8, 16],
            other => {
                return Err(format!(
                    "this PNG names colour type {other}, which does not exist"
                ))
            }
        };
        if !allowed.contains(&header.depth) {
            return Err(format!(
                "this PNG states {} bits for colour type {}",
                header.depth, header.colour_type
            ));
        }
        Ok(header)
    }

    fn pixel_count(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    const fn channels(&self) -> usize {
        match self.colour_type {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            _ => 4,
        }
    }

    /// The passes the rows arrive in, leaving out the passes an interlaced
    /// picture too small to reach them has no pixels in — which the format
    /// sends nothing for, not even a filter byte.
    fn passes(&self) -> Vec<Pass> {
        if !self.interlaced {
            return vec![Pass {
                left: 0,
                top: 0,
                across: 1,
                down: 1,
                width: self.width,
                height: self.height,
            }];
        }
        ADAM7
            .iter()
            .map(|&(left, top, across, down)| Pass {
                left,
                top,
                across,
                down,
                width: self.width.saturating_sub(left).div_ceil(across),
                height: self.height.saturating_sub(top).div_ceil(down),
            })
            .filter(|pass| pass.width > 0 && pass.height > 0)
            .collect()
    }

    fn row_bytes(&self, width: u32) -> usize {
        let bits = (width as usize) * self.channels() * (self.depth as usize);
        bits.div_ceil(8)
    }

    /// How many bytes the filtered rows of every pass come to, which is what
    /// the compressed stream has to expand into exactly.
    fn filtered_bytes(&self) -> Result<usize, String> {
        self.passes()
            .iter()
            .try_fold(0_usize, |total, pass| {
                self.row_bytes(pass.width)
                    .checked_add(1)?
                    .checked_mul(pass.height as usize)?
                    .checked_add(total)
            })
            .filter(|bytes| {
                *bytes <= isize::MAX as usize && *bytes <= self.limits.max_inflated_bytes()
            })
            .ok_or_else(|| "this PNG's rows are larger than this app can hold".to_owned())
    }

    /// The filter unit, in whole bytes and never below one: how far back the
    /// byte a filter calls "left" stands.
    fn filter_unit(&self) -> usize {
        ((self.channels() * (self.depth as usize)) / 8).max(1)
    }

    fn pixel(
        &self,
        samples: [u16; 4],
        palette: &[[u8; 4]],
        key: Option<[u16; 3]>,
    ) -> Result<[u8; 4], String> {
        // Scale sub-8-bit samples across `[0, 255]` instead of shifting into low bits so 1-bit
        // white stays `255` rather than `1`.
        let maximum = f64::from((1u32 << self.depth.min(16)) - 1);
        let eight = |value: u16| {
            if self.depth == 8 {
                value as u8
            } else {
                (f64::from(value) * 255.0 / maximum).round() as u8
            }
        };
        let keyed = |count: usize| key.is_some_and(|key| key[..count] == samples[..count]);
        Ok(match self.colour_type {
            0 => {
                let grey = eight(samples[0]);
                [grey, grey, grey, if keyed(1) { 0 } else { 255 }]
            }
            2 => [
                eight(samples[0]),
                eight(samples[1]),
                eight(samples[2]),
                if keyed(3) { 0 } else { 255 },
            ],
            3 => *palette
                .get(samples[0] as usize)
                .ok_or("this PNG names a colour its own palette does not hold")?,
            4 => {
                let grey = eight(samples[0]);
                [grey, grey, grey, eight(samples[1])]
            }
            _ => [
                eight(samples[0]),
                eight(samples[1]),
                eight(samples[2]),
                eight(samples[3]),
            ],
        })
    }
}

fn apply_transparency(header: &Header, palette: &mut [[u8; 4]], data: &[u8]) {
    if header.colour_type == 3 {
        for (entry, alpha) in palette.iter_mut().zip(data) {
            entry[3] = *alpha;
        }
    }
}

/// The one colour a greyscale or truecolour picture calls transparent, as the
/// raw samples it is compared against.
fn colour_key(header: &Header, data: &[u8]) -> Option<[u16; 3]> {
    let value = |at: usize| Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]));
    match header.colour_type {
        0 => Some([value(0)?, 0, 0]),
        2 => Some([value(0)?, value(2)?, value(4)?]),
        _ => None,
    }
}

fn sample(row: &[u8], index: usize, depth: u8) -> u16 {
    match depth {
        16 => u16::from_be_bytes([row[index * 2], row[index * 2 + 1]]),
        8 => u16::from(row[index]),
        _ => {
            let per_byte = 8 / usize::from(depth);
            let byte = row[index / per_byte];
            let shift = 8 - usize::from(depth) * (index % per_byte + 1);
            u16::from((byte >> shift) & ((1 << depth) - 1))
        }
    }
}

/// Reverses the per-row filters a PNG's rows were written through, pass by
/// pass: each pass of an interlaced picture is filtered as a picture of its
/// own, so its first row has no row above it.
fn unfilter(header: &Header, raw: &[u8]) -> Result<Vec<u8>, String> {
    let unit = header.filter_unit();
    let expected = header.filtered_bytes()?;
    if raw.len() < expected {
        return Err(format!(
            "this PNG's picture is {} bytes, short of the {expected} its size states",
            raw.len()
        ));
    }
    let passes = header.passes();
    let row_data = passes
        .iter()
        .try_fold(0_usize, |total, pass| {
            header
                .row_bytes(pass.width)
                .checked_mul(pass.height as usize)?
                .checked_add(total)
        })
        .ok_or("this PNG has more rows than this app can address")?;
    let mut rows = Vec::new();
    crate::picture::memory::reserve(&mut rows, row_data, Some((header.width, header.height)))
        .map_err(|_| "there is not enough memory to rebuild this picture".to_owned())?;
    rows.resize(row_data, 0);
    let (mut read, mut written) = (0, 0);
    for pass in passes {
        let row_bytes = header.row_bytes(pass.width);
        let height = pass.height as usize;
        let source = &raw[read..read + (row_bytes + 1) * height];
        unfilter_pass(
            source,
            &mut rows[written..written + row_bytes * height],
            row_bytes,
            unit,
        )?;
        read += (row_bytes + 1) * height;
        written += row_bytes * height;
    }
    Ok(rows)
}

fn unfilter_pass(raw: &[u8], rows: &mut [u8], row_bytes: usize, unit: usize) -> Result<(), String> {
    let height = rows.len().checked_div(row_bytes).unwrap_or(0);
    for y in 0..height {
        let filter = raw[y * (row_bytes + 1)];
        let source = &raw[y * (row_bytes + 1) + 1..(y + 1) * (row_bytes + 1)];
        for x in 0..row_bytes {
            let left = if x >= unit {
                rows[y * row_bytes + x - unit]
            } else {
                0
            };
            let above = if y > 0 {
                rows[(y - 1) * row_bytes + x]
            } else {
                0
            };
            let above_left = if y > 0 && x >= unit {
                rows[(y - 1) * row_bytes + x - unit]
            } else {
                0
            };
            rows[y * row_bytes + x] = match filter {
                0 => source[x],
                1 => source[x].wrapping_add(left),
                2 => source[x].wrapping_add(above),
                3 => source[x].wrapping_add(((u16::from(left) + u16::from(above)) / 2) as u8),
                4 => source[x].wrapping_add(paeth(left, above, above_left)),
                other => return Err(format!("this PNG filters a row with method {other}")),
            };
        }
    }
    Ok(())
}

/// The PNG predictor: whichever of the three neighbours the plane through them
/// lands nearest.
fn paeth(left: u8, above: u8, above_left: u8) -> u8 {
    let estimate = i16::from(left) + i16::from(above) - i16::from(above_left);
    let to_left = (estimate - i16::from(left)).abs();
    let to_above = (estimate - i16::from(above)).abs();
    let to_corner = (estimate - i16::from(above_left)).abs();
    if to_left <= to_above && to_left <= to_corner {
        left
    } else if to_above <= to_corner {
        above
    } else {
        above_left
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unwritable {
    NeedsMemory(crate::picture::memory::Shortfall),
    Other(String),
}

impl std::fmt::Display for Unwritable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsMemory(shortfall) => shortfall.fmt(formatter),
            Self::Other(words) => formatter.write_str(words),
        }
    }
}

impl From<String> for Unwritable {
    fn from(words: String) -> Self {
        Self::Other(words)
    }
}

impl From<&str> for Unwritable {
    fn from(words: &str) -> Self {
        Self::Other(words.to_owned())
    }
}

impl From<crate::picture::memory::Shortfall> for Unwritable {
    fn from(shortfall: crate::picture::memory::Shortfall) -> Self {
        Self::NeedsMemory(shortfall)
    }
}

/// Encodes `width * height` straight-alpha RGBA8 pixels into an 8-bit truecolour PNG, with an alpha
/// channel only when some pixel is not opaque.
/// Errors if `rgba.len()` mismatches, dimensions overflow `usize`, or memory is insufficient.
pub fn encode(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    write(width, height, rgba).map_err(|unwritable| unwritable.to_string())
}

/// Like [`encode`], returning [`Unwritable::NeedsMemory`] on OOM; checks memory before allocating
/// filtered rows (+3 scratch rows), each stream capacity doubling, and final chunk framing.
pub fn write(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, Unwritable> {
    let (pixels, rest) = rgba.as_chunks::<4>();
    if !rest.is_empty() {
        return Err(format!("{} bytes are not whole pixels", rgba.len()).into());
    }
    write_pixels(width, height, pixels, |pixel| pixel)
}

/// Like [`write`], for pixels held as `0xAARRGGBB` words with straight alpha, which are read in
/// place rather than copied into bytes first.
pub fn write_argb(width: u32, height: u32, argb: &[u32]) -> Result<Vec<u8>, Unwritable> {
    write_pixels(width, height, argb, |pixel| {
        let [alpha, red, green, blue] = pixel.to_be_bytes();
        [red, green, blue, alpha]
    })
}

/// Writes pixels of any layout that `rgba` turns into red, green, blue and straight alpha.
fn write_pixels<P: Copy>(
    width: u32,
    height: u32,
    pixels: &[P],
    rgba: impl Fn(P) -> [u8; 4],
) -> Result<Vec<u8>, Unwritable> {
    let count = usize::try_from(u64::from(width) * u64::from(height))
        .map_err(|_| "that picture is too large to write".to_owned())?;
    if count == 0 || count != pixels.len() {
        return Err(format!(
            "a {width}x{height} picture needs {count} pixels, not {}",
            pixels.len()
        )
        .into());
    }
    let size = Some((width, height));
    let opaque = pixels.iter().all(|pixel| rgba(*pixel)[3] == 0xff);
    let (filtered, colour_type) = if opaque {
        let rgb = |pixel| {
            let [red, green, blue, _] = rgba(pixel);
            [red, green, blue]
        };
        (filter_rows(width as usize, pixels, rgb, size)?, 2)
    } else {
        (filter_rows(width as usize, pixels, rgba, size)?, 6)
    };
    let stream = try_zlib_stream(&filtered, size)?;
    // The rows are compressed: only the stream and the file are held from
    // here on.
    drop(filtered);
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    // Bit depth 8, truecolour with or without alpha, the only defined
    // compression and filter methods, and no interlacing.
    header.extend_from_slice(&[8, colour_type, 0, 0, 0]);
    // The signature, then twelve bytes of framing round each chunk's data.
    let chunks = stream.len().div_ceil(MAX_CHUNK_LENGTH).max(1) + 2;
    let length = chunks
        .checked_mul(12)
        .and_then(|framing| framing.checked_add(SIGNATURE.len() + header.len()))
        .and_then(|length| length.checked_add(stream.len()))
        .ok_or("that picture's file cannot be represented")?;
    let mut file = Vec::new();
    crate::picture::memory::reserve(&mut file, length, size)?;
    file.extend_from_slice(&SIGNATURE);
    write_chunk(&mut file, b"IHDR", &header)?;
    write_idat_chunks(&mut file, &stream, MAX_CHUNK_LENGTH)?;
    write_chunk(&mut file, b"IEND", &[])?;
    Ok(file)
}

const MAX_CHUNK_LENGTH: usize = (1 << 31) - 1;

pub(crate) fn write_chunk(file: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) -> Result<(), String> {
    let length = u32::try_from(data.len())
        .ok()
        .filter(|_| data.len() <= MAX_CHUNK_LENGTH)
        .ok_or_else(|| "that picture is larger than one PNG chunk can hold".to_owned())?;
    let additional = data
        .len()
        .checked_add(12)
        .ok_or("that PNG chunk cannot be represented")?;
    file.try_reserve(additional)
        .map_err(|_| "there is not enough memory to write this picture".to_owned())?;
    file.extend_from_slice(&length.to_be_bytes());
    file.extend_from_slice(kind);
    file.extend_from_slice(data);
    let mut checksum = Crc32::new();
    checksum.update(kind);
    checksum.update(data);
    file.extend_from_slice(&checksum.finish().to_be_bytes());
    Ok(())
}

fn write_idat_chunks(file: &mut Vec<u8>, data: &[u8], chunk_size: usize) -> Result<(), String> {
    if chunk_size == 0 || chunk_size > MAX_CHUNK_LENGTH {
        return Err("invalid PNG chunk size".into());
    }
    for chunk in data.chunks(chunk_size) {
        write_chunk(file, b"IDAT", chunk)?;
    }
    Ok(())
}

fn row(length: usize, size: Option<(u32, u32)>) -> Result<Vec<u8>, Unwritable> {
    let mut bytes = Vec::new();
    crate::picture::memory::reserve(&mut bytes, length, size)?;
    bytes.resize(length, 0);
    Ok(bytes)
}

fn filter_length(width: usize, height: usize, channels: usize) -> Result<(usize, usize), String> {
    let row = width
        .checked_mul(channels)
        .ok_or("that picture's row cannot be represented")?;
    let length = row
        .checked_add(1)
        .and_then(|row| row.checked_mul(height))
        .filter(|length| *length <= isize::MAX as usize)
        .ok_or("that picture's filtered rows cannot be represented")?;
    Ok((row, length))
}

/// Prefixes each scanline with the cheapest of PNG's 5 filters (spec heuristic), turning uniform
/// regions into zero runs for LZ77 compression. `channels` gives each pixel's `N` stored bytes.
fn filter_rows<P: Copy, const N: usize>(
    width: usize,
    pixels: &[P],
    channels: impl Fn(P) -> [u8; N],
    size: Option<(u32, u32)>,
) -> Result<Vec<u8>, Unwritable> {
    let (row_bytes, length) = filter_length(width, pixels.len() / width, N)?;
    // Admit `filtered` plus 3 scratch rows (previous, current, candidate) up front: on wide,
    // shallow images, 3 rows rival the whole image.
    let scratch = (row_bytes as u64).saturating_mul(3);
    crate::picture::memory::admit(size, (length as u64).saturating_add(scratch))?;
    let mut filtered = Vec::new();
    crate::picture::memory::reserve(&mut filtered, length, size)?;
    let mut previous = row(row_bytes, size)?;
    let mut current = row(row_bytes, size)?;
    let mut candidate = row(row_bytes, size)?;
    for pixels in pixels.chunks_exact(width) {
        for (bytes, pixel) in current.as_chunks_mut::<N>().0.iter_mut().zip(pixels) {
            *bytes = channels(*pixel);
        }
        // The first filter leaves the row as it is; a cheaper one replaces it.
        let start = filtered.len();
        filtered.push(0);
        filtered.extend_from_slice(&current);
        let mut best_cost = filter_cost(&current);
        for filter in 1..=4u8 {
            apply_filter::<N>(filter, &current, &previous, &mut candidate);
            let cost = filter_cost(&candidate);
            if cost < best_cost {
                best_cost = cost;
                filtered[start] = filter;
                filtered[start + 1..].copy_from_slice(&candidate);
            }
        }
        std::mem::swap(&mut previous, &mut current);
    }
    Ok(filtered)
}

fn filter_cost(row: &[u8]) -> u64 {
    row.iter()
        .map(|byte| u64::from((*byte as i8).unsigned_abs()))
        .sum()
}

/// Filters one row of `N`-byte pixels.
fn apply_filter<const N: usize>(filter: u8, current: &[u8], previous: &[u8], out: &mut [u8]) {
    for index in 0..current.len() {
        let raw = current[index];
        let left = if index >= N { current[index - N] } else { 0 };
        let above = previous[index];
        let above_left = if index >= N { previous[index - N] } else { 0 };
        out[index] = match filter {
            1 => raw.wrapping_sub(left),
            2 => raw.wrapping_sub(above),
            3 => raw.wrapping_sub(((u16::from(left) + u16::from(above)) / 2) as u8),
            4 => raw.wrapping_sub(paeth(left, above, above_left)),
            _ => raw,
        };
    }
}

/// The zlib wrapper a PNG's `IDAT` carries: a two-byte header naming a 32 KiB
/// window, the compressed stream, and the data's Adler-32. The stream grows
/// for a picture of `size`, as [`write`] describes.
pub(crate) fn try_zlib_stream(
    data: &[u8],
    size: Option<(u32, u32)>,
) -> Result<Vec<u8>, Unwritable> {
    let mut writer = BitWriter::new(data.len().min(64 * 1024), size)?;
    writer.push(0x78)?;
    writer.push(0x01)?;
    let mut writer = deflate_into(writer, data)?;
    for byte in adler32(data).to_be_bytes() {
        writer.push(byte)?;
    }
    Ok(writer.bytes)
}
#[cfg(test)]
pub(crate) fn zlib_stream(data: &[u8]) -> Vec<u8> {
    try_zlib_stream(data, None).expect("the fixture fits")
}

const WINDOW_SIZE: usize = 32_768;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
/// Chain search cap per 3-byte hash: filtered PNG runs match the nearest candidate, so 16 bounds
/// large-image encode time.
const MAX_MATCH_CANDIDATES: usize = 16;

/// Hash heads and recycled predecessor slots for one legal DEFLATE window.
struct MatchHistory {
    head: Vec<usize>,
    chain: Vec<usize>,
}
impl MatchHistory {
    fn new(data_len: usize) -> Result<Self, String> {
        let allocate = |length| {
            let mut positions = Vec::new();
            positions
                .try_reserve_exact(length)
                .map_err(|_| "there is not enough memory to encode this picture".to_owned())?;
            positions.resize(length, usize::MAX);
            Ok::<_, String>(positions)
        };
        Ok(Self {
            head: allocate(HASH_SIZE)?,
            chain: allocate(data_len.min(WINDOW_SIZE))?,
        })
    }
}

#[cfg(test)]
fn deflate(data: &[u8]) -> Vec<u8> {
    BitWriter::new(data.len().min(64 * 1024), None)
        .and_then(|writer| deflate_into(writer, data))
        .expect("the fixture fits")
        .bytes
}
/// The most bytes one stored block can hold.
const MAX_STORED: usize = 0xffff;

/// Compresses `data` with the fixed Huffman tables, a stretch at a time. A stretch they would make
/// larger, as they do noise and photographs, is stored as it is instead, so the stream never grows
/// past its data by more than the few bytes each stored block is framed in.
fn deflate_into(mut writer: BitWriter, data: &[u8]) -> Result<BitWriter, Unwritable> {
    let literals = canonical_codes(&fixed_literal_lengths());
    let distances = canonical_codes(&[5u8; 30]);
    let mut history = MatchHistory::new(data.len())?;
    let mut position = 0;
    // Neighbouring compressed stretches share one block. Which block is the last is known only at
    // the end, when its header's first bit is set.
    let mut open = false;
    let mut last_header = writer.position();
    loop {
        let start = position;
        let before = writer.mark();
        if !open {
            last_header = writer.position();
            writer.write_bits(0, 1)?;
            writer.write_bits(1, 2)?;
        }
        // A stretch ends early enough that its last match cannot carry it past a stored block.
        while position < data.len() && position - start <= MAX_STORED - MAX_MATCH {
            let (length, distance) = if position + MIN_MATCH <= data.len() {
                longest_match(data, position, &history.head, &history.chain)
            } else {
                (0, 0)
            };
            if length >= MIN_MATCH {
                let (symbol, extra_bits, extra) = length_symbol(length);
                writer.write_code(literals[symbol])?;
                writer.write_bits(extra, extra_bits)?;
                let (symbol, extra_bits, extra) = distance_symbol(distance);
                writer.write_code(distances[symbol])?;
                writer.write_bits(extra, extra_bits)?;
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
                writer.write_code(literals[usize::from(data[position])])?;
                insert_hash(data, position, &mut history.head, &mut history.chain);
                position += 1;
            }
        }
        // Each way's end, counting the code that ends a compressed block.
        let end_of_block = literals[256];
        let compressed = writer.position() + u64::from(end_of_block.bits);
        let header = before.position()
            + if open {
                u64::from(end_of_block.bits)
            } else {
                0
            };
        let stretch = &data[start..position];
        let stored = (header + 3).next_multiple_of(8) + 32 + stretch.len() as u64 * 8;
        if stored < compressed {
            writer.return_to(&before);
            if open {
                writer.write_code(end_of_block)?;
            }
            last_header = writer.position();
            writer.write_stored(stretch)?;
            open = false;
        } else {
            open = true;
        }
        if position == data.len() {
            break;
        }
    }
    if open {
        writer.write_code(literals[256])?;
    }
    writer.flush()?;
    writer.bytes[(last_header / 8) as usize] |= 1 << (last_header % 8);
    Ok(writer)
}

fn hash_at(data: &[u8], position: usize) -> usize {
    let bytes = &data[position..position + MIN_MATCH];
    let mixed =
        (usize::from(bytes[0]) << 10) ^ (usize::from(bytes[1]) << 5) ^ usize::from(bytes[2]);
    mixed & (HASH_SIZE - 1)
}

fn insert_hash(data: &[u8], position: usize, head: &mut [usize], chain: &mut [usize]) {
    if position + MIN_MATCH > data.len() {
        return;
    }
    insert_predecessor(position, hash_at(data, position), head, chain);
}

fn insert_predecessor(position: usize, bucket: usize, head: &mut [usize], chain: &mut [usize]) {
    chain[position & (WINDOW_SIZE - 1)] = head[bucket];
    head[bucket] = position;
}

fn longest_match(data: &[u8], position: usize, head: &[usize], chain: &[usize]) -> (usize, usize) {
    let limit = (data.len() - position).min(MAX_MATCH);
    if limit < MIN_MATCH {
        return (0, 0);
    }
    let earliest = position.saturating_sub(WINDOW_SIZE);
    let mut candidate = head[hash_at(data, position)];
    let mut best_length = 0;
    let mut best_distance = 0;
    for _ in 0..MAX_MATCH_CANDIDATES {
        let Some(start) = valid_predecessor(candidate, position, earliest) else {
            break;
        };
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

fn valid_predecessor(candidate: usize, position: usize, earliest: usize) -> Option<usize> {
    (candidate != usize::MAX && candidate >= earliest && candidate < position).then_some(candidate)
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

/// One Huffman code, already bit-reversed for a DEFLATE bit stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Code {
    reversed: u32,
    bits: u32,
}

/// The canonical Huffman codes DEFLATE assigns to symbols with these code
/// lengths: shorter codes first, and equal lengths in symbol order.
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

/// A DEFLATE bit sink, which packs bits into bytes starting at the least
/// significant one, for a picture of `size`.
struct BitWriter {
    bytes: Vec<u8>,
    buffer: u64,
    count: u32,
    size: Option<(u32, u32)>,
}

/// Where a [`BitWriter`] stood, to return to.
struct Mark {
    bytes: usize,
    buffer: u64,
    count: u32,
}

impl Mark {
    /// How many bits were written by then.
    const fn position(&self) -> u64 {
        self.bytes as u64 * 8 + self.count as u64
    }
}

impl BitWriter {
    fn new(capacity: usize, size: Option<(u32, u32)>) -> Result<Self, Unwritable> {
        let mut bytes = Vec::new();
        crate::picture::memory::reserve(&mut bytes, capacity, size)?;
        Ok(Self {
            bytes,
            buffer: 0,
            count: 0,
            size,
        })
    }
    /// One more byte; each doubling of the bytes is measured against the
    /// free memory before it is allocated.
    fn push(&mut self, byte: u8) -> Result<(), Unwritable> {
        if self.bytes.len() == self.bytes.capacity() {
            let more = self.bytes.capacity().max(64);
            crate::picture::memory::reserve(&mut self.bytes, more, self.size)?;
        }
        self.bytes.push(byte);
        Ok(())
    }
    fn write_bits(&mut self, value: u32, bits: u32) -> Result<(), Unwritable> {
        debug_assert!(bits <= 32);
        self.buffer |= u64::from(value) << self.count;
        self.count += bits;
        while self.count >= 8 {
            self.push((self.buffer & 0xff) as u8)?;
            self.buffer >>= 8;
            self.count -= 8;
        }
        Ok(())
    }
    const fn mark(&self) -> Mark {
        Mark {
            bytes: self.bytes.len(),
            buffer: self.buffer,
            count: self.count,
        }
    }
    const fn position(&self) -> u64 {
        self.mark().position()
    }
    fn return_to(&mut self, mark: &Mark) {
        self.bytes.truncate(mark.bytes);
        self.buffer = mark.buffer;
        self.count = mark.count;
    }
    /// One stored block: its header, then whole bytes of the length, its complement and the data.
    fn write_stored(&mut self, data: &[u8]) -> Result<(), Unwritable> {
        let length = u16::try_from(data.len()).map_err(|_| "a stored block is too long")?;
        self.write_bits(0, 3)?;
        self.flush()?;
        for byte in length
            .to_le_bytes()
            .into_iter()
            .chain((!length).to_le_bytes())
            .chain(data.iter().copied())
        {
            self.push(byte)?;
        }
        Ok(())
    }
    fn write_code(&mut self, code: Code) -> Result<(), Unwritable> {
        self.write_bits(code.reversed, code.bits)
    }
    fn flush(&mut self) -> Result<(), Unwritable> {
        if self.count > 0 {
            self.push((self.buffer & 0xff) as u8)?;
            self.buffer = 0;
            self.count = 0;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_unrepresentable_encoder_allocation_is_a_refusal() {
        assert!(BitWriter::new(usize::MAX, None).is_err());
        let history = MatchHistory::new(usize::MAX).unwrap();
        assert_eq!(history.chain.len(), WINDOW_SIZE);
        assert_eq!(try_zlib_stream(b"small", None), Ok(zlib_stream(b"small")));
    }

    /// `width` by `height` pixels of noise, which hardly compresses, so the
    /// written stream grows to about the size of the filtered rows.
    fn noise(width: u32, height: u32) -> Vec<u8> {
        let mut state = 0x2545_f491_u32;
        (0..width * height * 4)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect()
    }

    #[test]
    fn writing_a_picture_asks_for_each_of_its_buffers_against_the_free_memory() {
        use crate::picture::memory::{largest_attempt, with_free, Shortfall};
        // 100x100 filtered rows need 40,100 bytes; small enough to skip `/proc/meminfo` yet still
        // rejected under 30,000 free with the exact shortfall.
        let pixels = noise(100, 100);
        with_free(Some(30_000), || {
            assert_eq!(
                write(100, 100, &pixels),
                Err(Unwritable::NeedsMemory(Shortfall {
                    size: Some((100, 100)),
                    needed: 40_100,
                    free: Some(30_000),
                }))
            );
            assert_eq!(largest_attempt(), 40_100, "nothing past the rows was tried");
        });
        // 128x255 filtered rows (130,815 B) fit in 131,000 B, as does 64->128 KiB stream capacity,
        // but the next 128 KiB doubling, for trying to compress the noise's second stretch, fails.
        let pixels = noise(128, 255);
        with_free(Some(131_000), || {
            assert_eq!(
                write(128, 255, &pixels),
                Err(Unwritable::NeedsMemory(Shortfall {
                    size: Some((128, 255)),
                    needed: 128 << 10,
                    free: Some(131_000),
                }))
            );
            assert_eq!(largest_attempt(), 128 << 10, "the doubling was the last");
        });
        let written = with_free(Some(1 << 20), || {
            let written = write(128, 255, &pixels).expect("it is written");
            // The stream's last doubling is more than the file, since noise is stored as it is.
            assert_eq!(largest_attempt(), 128 << 10);
            assert!(written.len() < 128 << 10, "{}", written.len());
            written
        });
        let read = decode(&written, LIMITS).expect("it reads back");
        assert_eq!(read.rgba, pixels);
        let refused = with_free(Some(30_000), || encode(100, 100, &noise(100, 100)));
        assert!(
            refused
                .as_ref()
                .is_err_and(|words| words.starts_with("the 100 by 100 picture needs about")),
            "{refused:?}"
        );
    }

    #[test]
    fn a_wide_shallow_picture_asks_for_its_scratch_rows_with_its_filtered_rows() {
        use crate::picture::memory::{largest_attempt, with_free, Shortfall};
        // One row of 3 MiB: its filtered copy alone fits in 10 MiB, but the
        // three scratch rows filtering holds beside it do not, so nothing is
        // allocated at all.
        let width = 3 << 18;
        let row = 3 << 20;
        let pixels = vec![0; row];
        with_free(Some(10 << 20), || {
            assert_eq!(
                write(width, 1, &pixels),
                Err(Unwritable::NeedsMemory(Shortfall {
                    size: Some((width, 1)),
                    needed: (row as u64 + 1) + 3 * row as u64,
                    free: Some(10 << 20),
                }))
            );
            assert_eq!(largest_attempt(), 0, "refused before any row was tried");
        });
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn absolute_match_history_positions_cross_the_old_four_gib_boundary() {
        let mut history = MatchHistory::new(WINDOW_SIZE * 3).unwrap();
        let position = u32::MAX as usize + WINDOW_SIZE + 1;
        insert_predecessor(
            position - WINDOW_SIZE,
            0,
            &mut history.head,
            &mut history.chain,
        );
        insert_predecessor(position - 1, 0, &mut history.head, &mut history.chain);
        assert_eq!(history.head[0], position - 1);
        assert_eq!(
            history.chain[(position - 1) & (WINDOW_SIZE - 1)],
            position - WINDOW_SIZE
        );
        let earliest = position - WINDOW_SIZE;
        assert_eq!(
            valid_predecessor(history.head[0], position, earliest),
            Some(position - 1)
        );
        assert_eq!(
            valid_predecessor(earliest, position, earliest),
            Some(earliest)
        );
        for rejected in [usize::MAX, position, position + 1, earliest - 1] {
            assert_eq!(valid_predecessor(rejected, position, earliest), None);
        }
        assert_eq!(history.chain.len(), WINDOW_SIZE);
    }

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
        // Every stretch of the noise is stored, each with three bits, padding and two lengths.
        let compressed = deflate(&noise);
        assert_eq!(compressed.len(), noise.len() + 2 * 5);
        assert_eq!(zlib(&zlib_stream(&noise), noise.len()).unwrap(), noise);
        let compressed = deflate(&repeated);
        let mut crc = Crc32::new();
        crc.update(&compressed);
        assert_eq!((compressed.len(), crc.finish()), (1_049, 3_679_908_293));
        assert_eq!(
            zlib(&zlib_stream(&repeated), repeated.len()).unwrap(),
            repeated
        );
    }

    #[test]
    fn noise_beside_flat_colour_is_stored_and_the_flat_colour_still_compresses() {
        // Every order of the two kinds, so each kind of block follows and ends with each other.
        let noise = noise(200, 200);
        let flat = vec![7_u8; 200_000];
        for parts in [
            vec![&noise, &flat],
            vec![&flat, &noise],
            vec![&flat, &noise, &flat],
            vec![&noise, &flat, &noise],
        ] {
            let data: Vec<u8> = parts.iter().flat_map(|part| part.iter().copied()).collect();
            let noisy = parts
                .iter()
                .filter(|part| part.len() == noise.len())
                .count()
                * noise.len();
            let stream = zlib_stream(&data);
            // A stretch holding both kinds may be stored whole, at most one for each change.
            let most = noisy + parts.len() * MAX_STORED + 4_096;
            assert!(stream.len() < most.min(data.len()), "{}", stream.len());
            assert_eq!(zlib(&stream, data.len()).unwrap(), data);
        }
        for length in [0, 1, MAX_STORED - 1, MAX_STORED, MAX_STORED + 1] {
            let data = &noise[..length];
            let stream = zlib_stream(data);
            let blocks = length / (MAX_STORED - MAX_MATCH) + 1;
            assert!(stream.len() <= length + 2 + 4 + 5 * blocks, "{length}");
            assert_eq!(zlib(&stream, length).unwrap(), data);
        }
    }

    #[test]
    fn predecessor_storage_and_matches_obey_the_window_at_every_wrap() {
        for len in [
            WINDOW_SIZE - 1,
            WINDOW_SIZE,
            WINDOW_SIZE + 1,
            WINDOW_SIZE * 3 + MAX_MATCH,
        ] {
            let data = vec![42; len];
            let mut history = MatchHistory::new(len).unwrap();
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
        let mut history = MatchHistory::new(data.len()).unwrap();
        insert_hash(&data, 0, &mut history.head, &mut history.chain);
        assert_eq!(
            longest_match(&data, WINDOW_SIZE, &history.head, &history.chain),
            (MAX_MATCH, WINDOW_SIZE)
        );
        // Search before insertion keeps exact distance WINDOW_SIZE legal.
        insert_hash(&data, WINDOW_SIZE, &mut history.head, &mut history.chain);
        assert_eq!(history.chain[0], 0);
        history.head[hash_at(&data, WINDOW_SIZE + 1)] = 0;
        history.chain[0] = usize::MAX - 1; // an expired predecessor must never be followed
        assert_eq!(
            longest_match(&data, WINDOW_SIZE + 1, &history.head, &history.chain),
            (0, 0)
        );
        let collision = [0, 1, 0, 9, 0, 0, 32];
        assert_eq!(hash_at(&collision, 0), hash_at(&collision, 4));
        let mut history = MatchHistory::new(collision.len()).unwrap();
        insert_hash(&collision, 0, &mut history.head, &mut history.chain);
        assert_eq!(
            longest_match(&collision, 4, &history.head, &history.chain),
            (0, 0)
        );
    }

    #[test]
    fn a_picture_over_several_match_windows_round_trips_through_the_png_reader() {
        let (width, height) = (257, 129);
        let rgba: Vec<u8> = (0..width * height * 4).map(|i| (i % 251) as u8).collect();
        let encoded = encode(width, height, &rgba).unwrap();
        let decoded = decode(&encoded, LIMITS).unwrap();
        assert_eq!((decoded.width, decoded.height), (width, height));
        assert_eq!(decoded.rgba, rgba);
    }

    #[test]
    fn idat_splitting_preserves_the_stream_and_each_checksum() {
        let data: Vec<u8> = (0..93).collect();
        let mut file = Vec::new();
        write_idat_chunks(&mut file, &data, 17).unwrap();
        let mut decoded = Vec::new();
        let mut at = 0;
        while at < file.len() {
            let len = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
            assert!(len <= 17);
            assert_eq!(&file[at + 4..at + 8], b"IDAT");
            let payload = &file[at + 8..at + 8 + len];
            let mut crc = Crc32::new();
            crc.update(b"IDAT");
            crc.update(payload);
            assert_eq!(
                &file[at + 8 + len..at + 12 + len],
                &crc.finish().to_be_bytes()
            );
            decoded.extend_from_slice(payload);
            at += len + 12;
        }
        assert_eq!(decoded, data);
        assert!(filter_length(usize::MAX, 2, 4).is_err());
        assert!(filter_length(1, usize::MAX, 4).is_err());
        crate::picture::memory::with_free(None, || assert!(row(usize::MAX, None).is_err()));
    }

    /// What Paint holds, which is as good a reader's limit as any.
    const LIMITS: Limits = Limits {
        max_edge: 8_192,
        max_pixels: 16_000_000,
    };

    /// A picture of `width` by `height` pixels of one `0xAARRGGBB` colour.
    fn filled(width: u32, height: u32, colour: u32) -> Pixels {
        let mut pixels = Pixels {
            width,
            height,
            rgba: Vec::new(),
        };
        for _ in 0..width * height {
            pixels.rgba.extend_from_slice(&rgba(colour));
        }
        pixels
    }

    fn rgba(colour: u32) -> [u8; 4] {
        [
            (colour >> 16) as u8,
            (colour >> 8) as u8,
            colour as u8,
            (colour >> 24) as u8,
        ]
    }

    fn set(pixels: &mut Pixels, x: u32, y: u32, colour: u32) {
        let at = ((y * pixels.width + x) * 4) as usize;
        pixels.rgba[at..at + 4].copy_from_slice(&rgba(colour));
    }

    fn pixel(pixels: &Pixels, x: u32, y: u32) -> u32 {
        let at = ((y * pixels.width + x) * 4) as usize;
        let bytes = &pixels.rgba[at..at + 4];
        u32::from(bytes[3]) << 24
            | u32::from(bytes[0]) << 16
            | u32::from(bytes[1]) << 8
            | u32::from(bytes[2])
    }

    fn read(file: &[u8]) -> Result<Pixels, String> {
        decode(file, LIMITS)
    }

    fn written(pixels: &Pixels) -> Vec<u8> {
        encode(pixels.width, pixels.height, &pixels.rgba).expect("a picture encodes")
    }

    /// White, with an opaque red square, a half-transparent blue bar and an
    /// opaque green diagonal across both.
    fn drawn() -> Pixels {
        let mut pixels = filled(37, 23, 0xffff_ffff);
        for y in 4..14 {
            for x in 4..14 {
                set(&mut pixels, x, y, 0xffff_0000);
            }
        }
        for y in 2..20 {
            for x in 20..26 {
                set(&mut pixels, x, y, 0x8000_00ff);
            }
        }
        for x in 0..23 {
            set(&mut pixels, x, x, 0xff00_8000);
        }
        pixels
    }

    fn chunk<'a>(file: &'a [u8], wanted: &[u8; 4]) -> Option<&'a [u8]> {
        let mut position = SIGNATURE.len();
        while position + 8 <= file.len() {
            let length =
                u32::from_be_bytes(file[position..position + 4].try_into().expect("four")) as usize;
            let kind = &file[position + 4..position + 8];
            let start = position + 8;
            if kind == wanted {
                return Some(&file[start..start + length]);
            }
            position = start + length + 4;
        }
        None
    }

    #[test]
    fn a_picture_written_and_read_again_is_the_same_picture() {
        let pixels = drawn();
        let file = written(&pixels);
        assert_eq!(&file[..8], &SIGNATURE, "and starts as a PNG does");
        let read = read(&file).expect("and reads back");
        assert_eq!(read, pixels, "every pixel, alpha included");
    }

    #[test]
    fn the_written_header_says_what_the_bytes_are() {
        let file = written(&drawn());
        let header = chunk(&file, b"IHDR").expect("every PNG has a header");
        assert_eq!(header.len(), 13);
        assert_eq!(u32::from_be_bytes(header[0..4].try_into().unwrap()), 37);
        assert_eq!(u32::from_be_bytes(header[4..8].try_into().unwrap()), 23);
        // Eight bits, truecolour with alpha, no interlacing.
        assert_eq!(&header[8..], &[8, 6, 0, 0, 0]);
        assert!(chunk(&file, b"IEND").expect("and an end").is_empty());
    }

    #[test]
    fn an_opaque_picture_is_written_without_alpha_and_smaller() {
        // A shaded picture whose rows do not repeat, so its size follows its stored bytes.
        let mut opaque = filled(120, 90, 0xffff_ffff);
        for y in 0..90 {
            for x in 0..120 {
                let value = (x * x + y * 3) % 256;
                let colour = (value << 16) | (((x * y) % 256) << 8) | ((y * y) % 256);
                set(&mut opaque, x, y, 0xff00_0000 | colour);
            }
        }
        let file = written(&opaque);
        let header = chunk(&file, b"IHDR").unwrap();
        assert_eq!(&header[8..], &[8, 2, 0, 0, 0]);
        assert_eq!(read(&file).unwrap(), opaque, "and reads back opaque");

        // One pixel short of opaque keeps the channel for the whole picture.
        let mut nearly = opaque.clone();
        nearly.rgba[3] = 0xfe;
        let with_alpha = written(&nearly);
        let header = chunk(&with_alpha, b"IHDR").unwrap();
        assert_eq!(&header[8..], &[8, 6, 0, 0, 0]);
        assert_eq!(read(&with_alpha).unwrap(), nearly);
        assert!(
            file.len() < with_alpha.len(),
            "{} then {}",
            file.len(),
            with_alpha.len()
        );
    }

    #[test]
    fn a_picture_with_transparency_keeps_the_bytes_it_was_always_written_with() {
        let file = written(&drawn());
        let mut crc = Crc32::new();
        crc.update(&file);
        assert_eq!((file.len(), crc.finish()), (268, 759_576_602));
    }

    #[test]
    fn noise_is_written_in_hardly_more_than_its_own_bytes() {
        let (width, height) = (300, 200);
        let mut pixels = Pixels {
            width,
            height,
            rgba: noise(width, height),
        };
        for channels in [4, 3] {
            if channels == 3 {
                for pixel in pixels.rgba.as_chunks_mut::<4>().0 {
                    pixel[3] = 0xff;
                }
            }
            let file = written(&pixels);
            let rows = ((width * channels + 1) * height) as usize;
            // Five bytes a stored block, the stream's and the file's own framing.
            let framing = 5 * (rows / (MAX_STORED - MAX_MATCH) + 1) + 6 + 8 + 25 + 12 + 12;
            assert!(file.len() <= rows + framing, "{} for {rows}", file.len());
            assert_eq!(read(&file).unwrap(), pixels);
        }
    }

    #[test]
    fn argb_words_are_written_as_the_same_file_as_their_bytes() {
        use crate::picture::memory::{largest_attempt, with_free};
        for pixels in [drawn(), filled(64, 48, 0xff12_3456)] {
            let argb: Vec<u32> = (0..pixels.height)
                .flat_map(|y| (0..pixels.width).map(move |x| (x, y)))
                .map(|(x, y)| pixel(&pixels, x, y))
                .collect();
            assert_eq!(
                write_argb(pixels.width, pixels.height, &argb).unwrap(),
                written(&pixels)
            );
            assert!(write_argb(pixels.width + 1, pixels.height, &argb).is_err());
        }
        assert!(write_argb(0, 0, &[]).is_err());
        // Nothing as large as a copy of the pixels is asked for: only the rows as they are stored.
        let opaque = vec![0xff12_3456_u32; 400 * 300];
        with_free(Some(1 << 20), || {
            write_argb(400, 300, &opaque).expect("it is written");
            assert_eq!(largest_attempt(), (400 * 3 + 1) * 300);
        });
        with_free(Some(100_000), || {
            assert!(matches!(
                write_argb(400, 300, &opaque),
                Err(Unwritable::NeedsMemory(_))
            ));
        });
    }

    #[test]
    fn bytes_that_are_not_the_stated_picture_are_not_written() {
        let pixels = drawn();
        assert!(encode(pixels.width + 1, pixels.height, &pixels.rgba).is_err());
        assert!(encode(pixels.width, pixels.height, &pixels.rgba[4..]).is_err());
        assert!(encode(0, 0, &[]).is_err(), "nor an empty one");
    }

    #[test]
    fn a_picture_of_one_colour_compresses_to_a_fraction_of_its_pixels() {
        let pixels = filled(256, 256, 0xffff_0000);
        let file = written(&pixels);
        assert!(
            file.len() < pixels.rgba.len() / 20,
            "one colour took {} bytes for {} pixels",
            file.len(),
            pixels.rgba.len()
        );
        assert_eq!(read(&file).expect("it reads back"), pixels);
    }

    #[test]
    fn a_photograph_shaped_picture_survives_every_row_filter() {
        // Rows that share nothing with their neighbours make the encoder
        // choose different filters per row, which is the part a picture of one
        // colour never exercises.
        let mut pixels = filled(64, 48, 0xffff_ffff);
        for y in 0..48 {
            for x in 0..64 {
                let value = (x * 7 + y * 13) % 251;
                let alpha = (x * 3 + y * 5) % 256;
                set(
                    &mut pixels,
                    x,
                    y,
                    alpha << 24 | value << 16 | ((value * 3) % 256) << 8 | ((value * 7) % 256),
                );
            }
        }
        let file = written(&pixels);
        assert_eq!(read(&file).expect("it reads back"), pixels);
    }

    #[test]
    fn the_pictures_other_programs_write_are_read_too() {
        // Eight-bit truecolour without alpha, written by hand rather than by
        // this crate's own encoder.
        let opaque = hand_written(2, 2, 8, &[&[0, 255, 0, 0, 0, 255], &[255, 0, 0, 0, 0, 255]]);
        let pixels = read(&opaque).expect("truecolour reads");
        assert_eq!((pixels.width, pixels.height), (2, 2));
        assert_eq!(pixel(&pixels, 0, 0), 0xff00_ff00);
        assert_eq!(pixel(&pixels, 1, 1), 0xff00_00ff, "and it is opaque");

        // One-bit greyscale: a bit per pixel, and white has to come out white
        // rather than as the darkest grey a one-bit sample could be read as.
        let bilevel = hand_written(2, 0, 1, &[&[0b1000_0000], &[0b0100_0000]]);
        let pixels = read(&bilevel).expect("one-bit greyscale reads");
        assert_eq!(pixel(&pixels, 0, 0), 0xffff_ffff);
        assert_eq!(pixel(&pixels, 1, 0), 0xff00_0000);
        assert_eq!(pixel(&pixels, 1, 1), 0xffff_ffff);

        // Sixteen-bit greyscale with alpha, which is four bytes a pixel.
        let deep = hand_written(1, 4, 16, &[&[0xff, 0xff, 0x80, 0x00]]);
        let pixels = read(&deep).expect("sixteen-bit greyscale reads");
        assert_eq!(pixel(&pixels, 0, 0), 0x80ff_ffff);
    }

    #[test]
    fn a_paletted_picture_is_read_with_its_own_transparency() {
        let mut file = Vec::from(SIGNATURE);
        let mut header = Vec::new();
        header.extend_from_slice(&2u32.to_be_bytes());
        header.extend_from_slice(&1u32.to_be_bytes());
        header.extend_from_slice(&[8, 3, 0, 0, 0]);
        write_chunk(&mut file, b"IHDR", &header).expect("a header");
        write_chunk(&mut file, b"PLTE", &[255, 0, 0, 0, 0, 255]).expect("a palette");
        write_chunk(&mut file, b"tRNS", &[255, 64]).expect("its transparency");
        write_chunk(&mut file, b"IDAT", &zlib_stream(&[0, 0, 1])).expect("one row");
        write_chunk(&mut file, b"IEND", &[]).expect("an end");
        let pixels = read(&file).expect("a paletted picture reads");
        assert_eq!(pixel(&pixels, 0, 0), 0xffff_0000);
        assert_eq!(pixel(&pixels, 1, 0), 0x4000_00ff);
    }

    fn indexed_checksum_fixture() -> Vec<u8> {
        let mut file = Vec::from(SIGNATURE);
        let mut header = Vec::new();
        header.extend_from_slice(&1u32.to_be_bytes());
        header.extend_from_slice(&1u32.to_be_bytes());
        header.extend_from_slice(&[8, 3, 0, 0, 0]);
        write_chunk(&mut file, b"IHDR", &header).unwrap();
        write_chunk(&mut file, b"PLTE", &[255, 20, 30]).unwrap();
        write_chunk(&mut file, b"tRNS", &[128]).unwrap();
        write_chunk(&mut file, b"tEXt", b"Comment\0fixture").unwrap();
        write_chunk(&mut file, b"IDAT", &zlib_stream(&[0, 0])).unwrap();
        write_chunk(&mut file, b"IEND", &[]).unwrap();
        file
    }

    fn chunk_bounds(file: &[u8], wanted: &[u8; 4]) -> (usize, usize) {
        let data = chunk(file, wanted).unwrap();
        let start = data.as_ptr() as usize - file.as_ptr() as usize;
        (start, start + data.len())
    }

    #[test]
    fn pixel_metadata_requires_its_checksum_in_every_reader() {
        use crate::picture::{decode as shown, Unreadable};
        for (kind, byte, value) in [(b"PLTE", 0, 10), (b"tRNS", 0, 64), (b"IHDR", 8, 4)] {
            let mut file = indexed_checksum_fixture();
            let (start, end) = chunk_bounds(&file, kind);
            file[start + byte] = value;
            assert!(decode(&file, LIMITS).unwrap_err().contains("checksum"));
            let result = shown(&file, LIMITS);
            assert!(
                matches!(result, Err(Unreadable::Damaged(reason)) if reason.contains("checksum"))
            );
            let mut checksum = Crc32::new();
            checksum.update(kind);
            checksum.update(&file[start..end]);
            file[end..end + 4].copy_from_slice(&checksum.finish().to_be_bytes());
            let pixels = decode(&file, LIMITS).unwrap();
            let expected = match kind {
                b"PLTE" => [10, 20, 30, 128],
                b"tRNS" => [255, 20, 30, 64],
                _ => [255, 20, 30, 128],
            };
            assert_eq!(pixels.rgba, expected);
            assert!(shown(&file, LIMITS).is_ok());
            assert!(shown(&file, LIMITS).is_ok());
        }
    }

    #[test]
    fn intact_raster_and_ignored_metadata_survive_a_bad_crc_field() {
        let original = indexed_checksum_fixture();
        let expected = decode(&original, LIMITS).unwrap();
        for kind in [b"IDAT", b"tEXt", b"IEND"] {
            let mut file = original.clone();
            let (_, end) = chunk_bounds(&file, kind);
            file[end] ^= 1;
            assert_eq!(decode(&file, LIMITS).unwrap(), expected);
        }
    }

    #[test]
    fn a_truncated_crc_is_refused_without_slicing_past_the_file() {
        let file = indexed_checksum_fixture();
        for kind in [b"IHDR", b"PLTE", b"tRNS", b"IDAT"] {
            let (_, end) = chunk_bounds(&file, kind);
            for kept in 0..4 {
                assert!(decode(&file[..end + kept], LIMITS).is_err());
            }
        }
    }

    #[test]
    fn the_size_a_reader_holds_is_the_readers_own() {
        let file = written(&filled(300, 10, 0xff12_3456));
        let narrow = Limits {
            max_edge: 256,
            max_pixels: 1_000_000,
        };
        let error = decode(&file, narrow).expect_err("past its edge");
        assert!(error.contains("larger than this app can hold"), "{error}");
        let few = Limits {
            max_edge: 1_000,
            max_pixels: 2_999,
        };
        assert!(decode(&file, few).is_err(), "past its pixel count");
        assert!(decode(&file, LIMITS).is_ok(), "and within both");
    }

    fn hand_written(width: u32, colour_type: u8, depth: u8, rows: &[&[u8]]) -> Vec<u8> {
        let mut file = Vec::from(SIGNATURE);
        let mut header = Vec::new();
        header.extend_from_slice(&width.to_be_bytes());
        header.extend_from_slice(&(rows.len() as u32).to_be_bytes());
        header.extend_from_slice(&[depth, colour_type, 0, 0, 0]);
        write_chunk(&mut file, b"IHDR", &header).expect("a header");
        let mut raw = Vec::new();
        for row in rows {
            raw.push(0);
            raw.extend_from_slice(row);
        }
        write_chunk(&mut file, b"IDAT", &zlib_stream(&raw)).expect("the rows");
        write_chunk(&mut file, b"IEND", &[]).expect("an end");
        file
    }

    #[test]
    fn what_is_not_a_picture_is_refused_rather_than_guessed_at() {
        assert!(read(&[]).is_err());
        assert!(read(b"GIF89a and then some").is_err());
        let file = written(&drawn());
        assert!(read(&file[..file.len() / 2]).is_err(), "cut short");
        // One flipped byte inside the compressed picture fails its checksum
        // rather than becoming a picture nobody drew.
        let mut damaged = file.clone();
        let middle = damaged.len() / 2;
        damaged[middle] ^= 0xff;
        assert!(read(&damaged).is_err());
        // A header naming a size no memory could hold is refused before any
        // of it is allocated.
        let mut huge = Vec::from(SIGNATURE);
        let mut header = Vec::new();
        header.extend_from_slice(&100_000u32.to_be_bytes());
        header.extend_from_slice(&100_000u32.to_be_bytes());
        header.extend_from_slice(&[8, 6, 0, 0, 0]);
        write_chunk(&mut huge, b"IHDR", &header).expect("a header");
        assert!(read(&huge).is_err());
    }

    /// `pixels` written as an Adam7-interlaced eight-bit PNG with alpha: each
    /// pass a reduced picture of its own, filtered as the writer filters a
    /// whole one.
    fn interlaced(pixels: &Pixels) -> Vec<u8> {
        let mut raw = Vec::new();
        for &(left, top, across, down) in &ADAM7 {
            let width = pixels.width.saturating_sub(left).div_ceil(across);
            let height = pixels.height.saturating_sub(top).div_ceil(down);
            if width == 0 || height == 0 {
                continue;
            }
            let mut pass = Vec::new();
            for row in 0..height {
                for column in 0..width {
                    let x = left + column * across;
                    let y = top + row * down;
                    let at = ((y * pixels.width + x) * 4) as usize;
                    pass.extend_from_slice(&pixels.rgba[at..at + 4]);
                }
            }
            raw.extend(
                filter_rows(width as usize, pass.as_chunks::<4>().0, |pixel| pixel, None).unwrap(),
            );
        }
        let mut file = Vec::from(SIGNATURE);
        let mut header = Vec::new();
        header.extend_from_slice(&pixels.width.to_be_bytes());
        header.extend_from_slice(&pixels.height.to_be_bytes());
        header.extend_from_slice(&[8, 6, 0, 0, 1]);
        write_chunk(&mut file, b"IHDR", &header).expect("a header");
        write_chunk(&mut file, b"IDAT", &zlib_stream(&raw)).expect("the passes");
        write_chunk(&mut file, b"IEND", &[]).expect("an end");
        file
    }

    #[test]
    fn an_interlaced_picture_reads_as_the_picture_its_passes_make() {
        // Sizes that leave some passes empty and cut others short, so every
        // pass's own size and every position it scatters to is exercised.
        for (width, height) in [(37, 23), (1, 1), (3, 9), (8, 8), (9, 2)] {
            let mut pixels = filled(width, height, 0xffff_ffff);
            for y in 0..height {
                for x in 0..width {
                    let colour = 0x8000_0000 | ((x * 7) << 16) | ((y * 11) << 8) | (x ^ y);
                    set(&mut pixels, x, y, colour);
                }
            }
            let file = interlaced(&pixels);
            assert_eq!(read(&file).expect("an interlaced picture reads"), pixels);
            let (shown_width, shown_height, shown) =
                decode_shown(&file, LIMITS).expect("and reads to be shown");
            assert_eq!((shown_width, shown_height), (width, height));
            assert_eq!(
                shown[(width * height - 1) as usize],
                pixel(&pixels, width - 1, height - 1)
            );
        }
        // A picture cut short in its last pass is not a picture.
        let mut whole = filled(16, 16, 0xff00_ff00);
        set(&mut whole, 3, 3, 0xff12_3456);
        let file = interlaced(&whole);
        assert!(read(&file[..file.len() - 20]).is_err());
    }

    #[test]
    fn a_colour_key_becomes_alpha_in_every_reader_before_sample_quantization() {
        // Two grey sixteen-bit pixels, the second the key; and two truecolour
        // eight-bit pixels, the first the key.
        let mut grey = hand_written(2, 0, 16, &[&[0xab, 0xcc, 0xab, 0xcd]]);
        let mut colour = hand_written(2, 2, 8, &[&[10, 20, 30, 40, 50, 60]]);
        let with_key = |file: &mut Vec<u8>, key: &[u8]| {
            let header_end = SIGNATURE.len() + 8 + 13 + 4;
            let mut chunk = Vec::new();
            write_chunk(&mut chunk, b"tRNS", key).expect("a key");
            file.splice(header_end..header_end, chunk);
        };
        with_key(&mut grey, &[0xab, 0xcd]);
        with_key(&mut colour, &[0, 10, 0, 20, 0, 30]);
        let edited = read(&grey).expect("the editor's reading");
        assert_eq!(pixel(&edited, 0, 0) >> 24, 0xff);
        assert_eq!(pixel(&edited, 1, 0) >> 24, 0);
        assert_eq!(
            pixel(&edited, 0, 0) & 0x00ffffff,
            pixel(&edited, 1, 0) & 0x00ffffff
        );
        let (_, _, shown) = decode_shown(&grey, LIMITS).expect("the viewer's reading");
        assert_eq!(shown[0] >> 24, 0xff);
        assert_eq!(shown[1] >> 24, 0);
        let (_, _, shown) = decode_shown(&colour, LIMITS).expect("the viewer's reading");
        assert_eq!(shown, vec![0x000a_141e, 0xff28_323c]);
        assert_eq!(
            pixel(&read(&colour).expect("the editor's"), 0, 0),
            0x000a_141e
        );
    }

    #[test]
    fn the_deflate_stream_is_one_a_reader_of_the_format_accepts() {
        // The tables are derived rather than transcribed, so the codes the
        // specification lists are worth checking against.
        let codes = canonical_codes(&fixed_literal_lengths());
        assert_eq!(codes[0].bits, 8);
        assert_eq!(codes[0].reversed, reverse_bits(0b0011_0000, 8));
        assert_eq!(codes[256].bits, 7);
        assert_eq!(codes[256].reversed, 0);
        assert_eq!(codes[280].bits, 8);
        assert_eq!(codes[280].reversed, reverse_bits(0b1100_0000, 8));
        let data: Vec<u8> = (0..WINDOW_SIZE * 3 + MAX_MATCH)
            .map(|byte| (byte % 37) as u8)
            .collect();
        let stream = zlib_stream(&data);
        assert_eq!(zlib(&stream, data.len()).expect("it inflates"), data);
        assert!(
            zlib(&stream, data.len() - 1).is_err(),
            "and refuses to expand past what it was told"
        );
    }

    #[test]
    fn a_stream_written_with_dynamic_tables_is_read_too() {
        // Nothing this crate writes uses dynamic Huffman tables, but almost
        // every other encoder does, so a pasted picture arrives in one.
        let mut stream = vec![0x78, 0x01];
        let mut writer = BitWriter::new(64, None).unwrap();
        writer.write_bits(1, 1).unwrap();
        writer.write_bits(2, 2).unwrap();
        // 257 literal codes, one distance code, and all nineteen code-length
        // lengths, each written as its own count less its base.
        writer.write_bits(0, 5).unwrap();
        writer.write_bits(0, 5).unwrap();
        writer.write_bits(15, 4).unwrap();
        // Code lengths for the code-length alphabet, in its own odd order.
        const ORDER: [usize; 19] = [
            16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
        ];
        let mut code_lengths = [0u8; 19];
        // Three symbols are used — 0, 1, and 2 — so a two-bit code each.
        code_lengths[0] = 2;
        code_lengths[1] = 2;
        code_lengths[2] = 2;
        for index in ORDER {
            writer
                .write_bits(u32::from(code_lengths[index]), 3)
                .unwrap();
        }
        let code = canonical_codes(&code_lengths);
        // 257 literal lengths and one distance length: everything zero except
        // the two letters and the end marker.
        let mut lengths = vec![0u8; 258];
        lengths[usize::from(b'h')] = 2;
        lengths[usize::from(b'i')] = 2;
        lengths[256] = 1;
        for length in &lengths {
            writer.write_code(code[usize::from(*length)]).unwrap();
        }
        let literals = canonical_codes(&lengths[..257]);
        writer.write_code(literals[usize::from(b'h')]).unwrap();
        writer.write_code(literals[usize::from(b'i')]).unwrap();
        writer.write_code(literals[256]).unwrap();
        writer.flush().unwrap();
        stream.extend_from_slice(&writer.bytes);
        stream.extend_from_slice(&adler32(b"hi").to_be_bytes());
        assert_eq!(zlib(&stream, 2).expect("it inflates"), b"hi");
    }
}

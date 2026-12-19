//! Pictures used by SeedDesk interfaces, turned into pixels they can draw.
//!
//! A status icon reaches the desktop in one of two forms. A program that has
//! the picture in memory sends it: raw pixels, at every size it holds. A
//! program that has it on disk names it instead, and leaves the shell to find
//! the file — which is a PNG, in an icon directory the program either states or
//! leaves to the system's own.
//!
//! So this module decodes PNG, walks those directories, and scales whatever it
//! finds down to the square the bar sets aside. The decoder is written here for
//! the same reason the broker's encoder is: one compressed format and one
//! filter table, kept under this repository's tests, against no new dependency.
//!
//! Nothing here is a fallback for anything else. A picture this decoder cannot
//! read is a picture the program chose a form for that the shell does not
//! render — a vector drawing, an interlaced file — and the shell says so by
//! standing the item on the bar under its own initial instead. What it never
//! does is drop the item: a program offering a tray icon is on the bar whether
//! or not its picture arrived.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};

/// The largest picture this decoder will hold. Every icon a tray shows is a
/// small square; a file claiming to be far larger is one the shell reads the
/// header of and puts down.
const MAX_IMAGE_EDGE: u32 = 1024;

/// Bounds theme/size/category directories listed per lookup (files are probed by name, never
/// listed). Far above ~2,000 dirs on a full machine while keeping script-populated directories out
/// of frame time.
const MAX_SEARCHED_ENTRIES: usize = 20_000;

/// Max depth (theme / size / category, either order for the last two); deeper icons are ignored.
/// Stopping before listing leaf picture files avoids reading hundreds of thousands of entries.
const MAX_SEARCH_DEPTH: usize = 3;

const ICON_ROOTS: &[&str] = &[
    "/usr/share/icons",
    "/usr/local/share/icons",
    "/usr/share/pixmaps",
];

/// One picture, as straight — not premultiplied — RGBA rows from the top left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 4]>,
}

impl Bitmap {
    fn empty(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![[0; 4]; (width as usize) * (height as usize)],
        }
    }

    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        self.pixels[(y as usize) * (self.width as usize) + (x as usize)]
    }

    /// Returns true if every pixel has zero alpha so the shell shows its fallback mark instead of
    /// an empty square. Checks arriving pixels only, independent of later rendering coverage.
    pub fn is_blank(&self) -> bool {
        self.pixels.iter().all(|pixel| pixel[3] == 0)
    }

    /// Fits into a `size`x`size` square by area-averaging down (point sampling drops strokes, e.g.
    /// 128px to 20px) and centering smaller icons unscaled (upscaling e.g. 16px to 20px unevenly
    /// doubles rows).
    pub fn fitted(&self, size: u32) -> Bitmap {
        if self.width == 0 || self.height == 0 || size == 0 {
            return Bitmap::empty(size, size);
        }
        let longest = self.width.max(self.height);
        let scale = if longest <= size {
            1.0
        } else {
            f64::from(size) / f64::from(longest)
        };
        let width = ((f64::from(self.width) * scale).round() as u32).clamp(1, size);
        let height = ((f64::from(self.height) * scale).round() as u32).clamp(1, size);
        let mut fitted = Bitmap::empty(size, size);
        let left = (size - width) / 2;
        let top = (size - height) / 2;
        for y in 0..height {
            for x in 0..width {
                let pixel = self.area_average(
                    f64::from(x) / f64::from(width),
                    f64::from(y) / f64::from(height),
                    f64::from(x + 1) / f64::from(width),
                    f64::from(y + 1) / f64::from(height),
                );
                let index = ((top + y) as usize) * (size as usize) + (left + x) as usize;
                fitted.pixels[index] = pixel;
            }
        }
        fitted
    }

    /// Averages RGB weighted by alpha coverage over the fractional box so transparent black margins
    /// do not darken scaled edges.
    fn area_average(&self, left: f64, top: f64, right: f64, bottom: f64) -> [u8; 4] {
        let first_x = ((left * f64::from(self.width)) as u32).min(self.width - 1);
        let first_y = ((top * f64::from(self.height)) as u32).min(self.height - 1);
        let last_x =
            (((right * f64::from(self.width)).ceil() as u32).max(first_x + 1)).min(self.width);
        let last_y =
            (((bottom * f64::from(self.height)).ceil() as u32).max(first_y + 1)).min(self.height);
        let mut alpha = 0.0;
        let mut colour = [0.0; 3];
        let mut count = 0.0;
        for y in first_y..last_y {
            for x in first_x..last_x {
                let pixel = self.at(x, y);
                let weight = f64::from(pixel[3]) / 255.0;
                for (channel, sum) in colour.iter_mut().enumerate() {
                    *sum += f64::from(pixel[channel]) * weight;
                }
                alpha += f64::from(pixel[3]);
                count += 1.0;
            }
        }
        if count == 0.0 {
            return [0; 4];
        }
        let coverage = alpha / 255.0;
        let mut averaged = [0u8; 4];
        for (channel, value) in colour.iter().enumerate() {
            averaged[channel] = if coverage > 0.0 {
                (value / coverage).round().clamp(0.0, 255.0) as u8
            } else {
                0
            };
        }
        averaged[3] = (alpha / count).round().clamp(0.0, 255.0) as u8;
        averaged
    }
}

/// One icon a program sent as pixels, in the form the tray protocol carries:
/// width, height, and rows of ARGB with the most significant byte first.
pub fn from_argb32(width: i32, height: i32, bytes: &[u8]) -> Result<Bitmap> {
    let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
        bail!("a tray icon of {width}x{height} has no picture in it");
    };
    if width == 0 || height == 0 || width > MAX_IMAGE_EDGE || height > MAX_IMAGE_EDGE {
        bail!("a tray icon of {width}x{height} is outside the sizes this shell draws");
    }
    let expected = (width as usize) * (height as usize) * 4;
    if bytes.len() != expected {
        bail!(
            "a {width}x{height} tray icon carries {} bytes, not the {expected} its size states",
            bytes.len()
        );
    }
    Ok(Bitmap {
        width,
        height,
        pixels: bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| [pixel[1], pixel[2], pixel[3], pixel[0]])
            .collect(),
    })
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// Decodes non-interlaced PNGs (all colour types and bit depths) into straight RGBA; interlacing is
/// intentionally unsupported as no icon theme uses it and no fixture tests it.
pub fn decode_png(bytes: &[u8]) -> Result<Bitmap> {
    decode_png_with_limits(
        bytes,
        u64::from(MAX_IMAGE_EDGE) * u64::from(MAX_IMAGE_EDGE),
        Some(MAX_IMAGE_EDGE),
    )
}

/// Decode a PNG for a surface which states its own pixel budget. Unlike tray
/// icons, clipboard pictures may be larger than 1024 pixels along one edge.
pub fn decode_png_with_max_pixels(bytes: &[u8], max_pixels: u64) -> Result<Bitmap> {
    decode_png_with_limits(bytes, max_pixels, None)
}

/// Bounds PNG edge and pixel count; checked from the header before any row or pixel allocation so
/// small files cannot trigger oversized reservations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PngLimits {
    pub max_edge: u32,
    pub max_pixels: u64,
}

pub fn decode_png_within(bytes: &[u8], limits: PngLimits) -> Result<Bitmap> {
    decode_png_with_limits(bytes, limits.max_pixels, Some(limits.max_edge))
}

fn decode_png_with_limits(bytes: &[u8], max_pixels: u64, max_edge: Option<u32>) -> Result<Bitmap> {
    let image = Png::parse(bytes, max_pixels, max_edge)?;
    let capacity = (image.header.width as usize)
        .checked_mul(image.header.height as usize)
        .context("the PNG has too many pixels to address")?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(capacity)
        .context("there is not enough memory to hold the decoded PNG")?;
    image.rows(|_, _, _, row| {
        pixels.extend_from_slice(row);
        Ok(())
    })?;
    Ok(Bitmap {
        width: image.header.width,
        height: image.header.height,
        pixels,
    })
}

/// Rows passed to sink are provisional until the final checksum succeeds.
pub fn decode_png_rows(
    bytes: &[u8],
    limits: PngLimits,
    sink: impl FnMut(u32, u32, u32, &[[u8; 4]]) -> Result<()>,
) -> Result<(u32, u32)> {
    let image = Png::parse(bytes, limits.max_pixels, Some(limits.max_edge))?;
    image.rows(sink)?;
    Ok((image.header.width, image.header.height))
}

struct Png<'a> {
    header: Header,
    palette: Vec<[u8; 4]>,
    chunks: &'a [u8],
}

impl<'a> Png<'a> {
    fn parse(bytes: &'a [u8], max_pixels: u64, max_edge: Option<u32>) -> Result<Self> {
        let chunks = bytes
            .strip_prefix(&PNG_SIGNATURE)
            .context("the file does not begin with the PNG signature")?;
        let mut reader = PngChunks { bytes: chunks };
        let mut header = None;
        let mut palette = Vec::new();
        let mut has_data = false;
        while let Some((kind, data)) = reader.next()? {
            match kind {
                b"IHDR" => header = Some(Header::parse(data, max_pixels, max_edge)?),
                b"PLTE" => {
                    if data.is_empty() || data.len() % 3 != 0 || data.len() > 256 * 3 {
                        bail!("the PNG palette must hold between one and 256 colours");
                    }
                    palette = data
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .map(|colour| [colour[0], colour[1], colour[2], 255])
                        .collect();
                }
                b"tRNS" => {
                    let header = header.as_ref().context("a PNG states transparency first")?;
                    apply_transparency(header, &mut palette, data);
                }
                b"IDAT" => has_data |= !data.is_empty(),
                _ => {}
            }
        }
        let header = header.context("the PNG carries no header chunk")?;
        if !has_data {
            bail!("the PNG carries no image data");
        }
        Ok(Self {
            header,
            palette,
            chunks,
        })
    }

    fn rows(&self, mut sink: impl FnMut(u32, u32, u32, &[[u8; 4]]) -> Result<()>) -> Result<()> {
        let header = &self.header;
        let stride = header.row_bytes()?;
        let mut previous = Vec::new();
        let mut current = Vec::new();
        for row in [&mut previous, &mut current] {
            row.try_reserve_exact(stride)
                .context("there is not enough memory to decode a PNG row")?;
            row.resize(stride, 0u8);
        }
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(header.width as usize)
            .context("there is not enough memory to decode a PNG row")?;
        let mut filter = None;
        let mut filled = 0;
        let mut y = 0;
        let mut input = IdatReader {
            chunks: PngChunks { bytes: self.chunks },
            current: &[],
        };
        inflate(&mut input, header.filtered_bytes()?, |mut bytes| {
            while !bytes.is_empty() {
                let method = *filter.get_or_insert_with(|| {
                    let method = bytes[0];
                    bytes = &bytes[1..];
                    method
                });
                let count = bytes.len().min(stride - filled);
                current[filled..filled + count].copy_from_slice(&bytes[..count]);
                filled += count;
                bytes = &bytes[count..];
                if filled != stride {
                    continue;
                }
                unfilter_row(method, &previous, &mut current, header.filter_unit())?;
                pixels.clear();
                for x in 0..header.width as usize {
                    let mut samples = [0; 4];
                    for (channel, value) in samples.iter_mut().take(header.channels()).enumerate() {
                        *value = sample(&current, x * header.channels() + channel, header.depth);
                    }
                    pixels.push(header.pixel(samples, &self.palette)?);
                }
                sink(header.width, header.height, y, &pixels)?;
                y += 1;
                filled = 0;
                filter = None;
                std::mem::swap(&mut previous, &mut current);
            }
            Ok(())
        })
        .context("decompress the PNG image data")
    }
}

/// Walk the original file twice: validate metadata first, then borrow IDAT
/// payloads as the inflater needs them, even when a symbol crosses chunks.
struct PngChunks<'a> {
    bytes: &'a [u8],
}

impl<'a> PngChunks<'a> {
    fn next(&mut self) -> Result<Option<(&'a [u8], &'a [u8])>> {
        if self.bytes.len() < 8 {
            return Ok(None);
        }
        let length = u32::from_be_bytes(self.bytes[..4].try_into().expect("four")) as usize;
        let kind = &self.bytes[4..8];
        let end = 8usize
            .checked_add(length)
            .and_then(|end| end.checked_add(4))
            .filter(|end| *end <= self.bytes.len())
            .context("a PNG chunk reaches past the end of the file")?;
        let data = &self.bytes[8..end - 4];
        self.bytes = if kind == b"IEND" {
            &[]
        } else {
            &self.bytes[end..]
        };
        Ok(Some((kind, data)))
    }
}

struct IdatReader<'a> {
    chunks: PngChunks<'a>,
    current: &'a [u8],
}

impl Read for IdatReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.current.is_empty() {
            match self.chunks.next().map_err(std::io::Error::other)? {
                Some((b"IDAT", data)) => self.current = data,
                Some(_) => continue,
                None => return Ok(0),
            }
        }
        self.current.read(buffer)
    }
}

struct Header {
    width: u32,
    height: u32,
    depth: u8,
    colour_type: u8,
}

impl Header {
    fn parse(data: &[u8], max_pixels: u64, max_edge: Option<u32>) -> Result<Self> {
        if data.len() != 13 {
            bail!("a PNG header chunk is {} bytes, not thirteen", data.len());
        }
        let header = Header {
            width: u32::from_be_bytes(data[0..4].try_into().expect("four")),
            height: u32::from_be_bytes(data[4..8].try_into().expect("four")),
            depth: data[8],
            colour_type: data[9],
        };
        let pixels = u64::from(header.width) * u64::from(header.height);
        if header.width == 0
            || header.height == 0
            || pixels > max_pixels
            || max_edge.is_some_and(|edge| header.width > edge || header.height > edge)
        {
            bail!(
                "a {}x{} PNG is outside the sizes this shell draws",
                header.width,
                header.height
            );
        }
        if data[10] != 0 || data[11] != 0 {
            bail!("the PNG names a compression or filter method that does not exist");
        }
        if data[12] != 0 {
            bail!("the PNG is interlaced, which this shell does not read");
        }
        let allowed: &[u8] = match header.colour_type {
            0 => &[1, 2, 4, 8, 16],
            3 => &[1, 2, 4, 8],
            2 | 4 | 6 => &[8, 16],
            other => bail!("the PNG names colour type {other}, which does not exist"),
        };
        if !allowed.contains(&header.depth) {
            bail!(
                "the PNG states {} bits for colour type {}",
                header.depth,
                header.colour_type
            );
        }
        Ok(header)
    }

    fn channels(&self) -> usize {
        match self.colour_type {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            _ => 4,
        }
    }

    fn row_bytes(&self) -> Result<usize> {
        // Bits need not fit an address even when the packed bytes do. The
        // largest u32 PNG width, with four 16-bit samples, fits this u64 product.
        let bits = u64::from(self.width) * self.channels() as u64 * u64::from(self.depth);
        usize::try_from(bits.div_ceil(8)).context("the PNG has too many row bytes to address")
    }

    fn filtered_bytes(&self) -> Result<u128> {
        // Only a row must be addressable. The stream can be larger than the
        // address space without ever being held in it at once.
        Ok((self.row_bytes()? as u128 + 1) * u128::from(self.height))
    }

    /// The filter unit, in whole bytes and never below one: how far back the
    /// byte a filter calls "left" stands.
    fn filter_unit(&self) -> usize {
        ((self.channels() * (self.depth as usize)) / 8).max(1)
    }

    fn pixel(&self, samples: [u16; 4], palette: &[[u8; 4]]) -> Result<[u8; 4]> {
        // A sample of fewer than eight bits is spread across the whole range
        // rather than shifted into its low end, which is what keeps white white
        // in a one-bit image instead of turning it into the darkest grey.
        let maximum = f64::from((1u32 << self.depth.min(16)) - 1);
        let eight = |value: u16| (f64::from(value) * 255.0 / maximum).round() as u8;
        Ok(match self.colour_type {
            0 => {
                let grey = eight(samples[0]);
                [grey, grey, grey, 255]
            }
            2 => [eight(samples[0]), eight(samples[1]), eight(samples[2]), 255],
            3 => *palette
                .get(samples[0] as usize)
                .context("the PNG names a palette entry the palette does not hold")?,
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

/// The transparency chunk, folded into the palette or into the colour a
/// greyscale or truecolour image calls transparent.
fn apply_transparency(header: &Header, palette: &mut [[u8; 4]], data: &[u8]) {
    if header.colour_type == 3 {
        for (entry, alpha) in palette.iter_mut().zip(data) {
            entry[3] = *alpha;
        }
    }
    // Non-palette tRNS colour-key transparency is intentionally ignored (drawn opaque).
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

/// Reverse a row's filter in place; bytes to its left are already restored.
fn unfilter_row(filter: u8, previous: &[u8], current: &mut [u8], unit: usize) -> Result<()> {
    if filter > 4 {
        bail!("the PNG filters a row with method {filter}");
    }
    for x in 0..current.len() {
        let left = if x >= unit { current[x - unit] } else { 0 };
        let above = previous.get(x).copied().unwrap_or(0);
        let above_left = x
            .checked_sub(unit)
            .and_then(|x| previous.get(x))
            .copied()
            .unwrap_or(0);
        let predicted = match filter {
            0 => 0,
            1 => left,
            2 => above,
            3 => ((u16::from(left) + u16::from(above)) / 2) as u8,
            _ => paeth(left, above, above_left),
        };
        current[x] = current[x].wrapping_add(predicted);
    }
    Ok(())
}

fn paeth(left: u8, above: u8, above_left: u8) -> u8 {
    let estimate = i16::from(left) + i16::from(above) - i16::from(above_left);
    let left_distance = (estimate - i16::from(left)).abs();
    let above_distance = (estimate - i16::from(above)).abs();
    let corner_distance = (estimate - i16::from(above_left)).abs();
    if left_distance <= above_distance && left_distance <= corner_distance {
        left
    } else if above_distance <= corner_distance {
        above
    } else {
        above_left
    }
}

/// Bounds encoded files named by another program, including tiny icons with
/// huge suffixes. Decoded rows instead use the exact validated header size.
const MAX_NAMED_ICON_BYTES: usize = 64 * 1024 * 1024;

/// Decompress one zlib stream into bounded batches. Back-references need only
/// the format's 32 KiB history, including overlapping copies and block changes.
fn inflate(
    stream: &mut dyn Read,
    limit: u128,
    mut sink: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut header = [0; 2];
    stream
        .read_exact(&mut header)
        .context("the compressed stream is too short to carry a header")?;
    if header[0] & 0x0f != 8 || header[0] >> 4 > 7 {
        bail!("the compressed stream names a method other than deflate");
    }
    if u16::from_be_bytes(header) % 31 != 0 {
        bail!("the compressed stream's header fails its own check");
    }
    if header[1] & 0x20 != 0 {
        bail!("the compressed stream was written against a preset dictionary");
    }
    let mut reader = BitReader {
        bytes: stream,
        byte: 0,
        remaining: 0,
    };
    let mut out = InflateOutput {
        window: [0; 32_768],
        position: 0,
        pending: [0; 8192],
        pending_len: 0,
        produced: 0,
        limit,
        low: 1,
        high: 0,
        sink: &mut sink,
    };
    loop {
        let last = reader.read_bits(1)? == 1;
        match reader.read_bits(2)? {
            0 => {
                reader.align();
                let length = reader.read_bits(16)? as usize;
                let complement = reader.read_bits(16)? as usize;
                if length ^ 0xffff != complement {
                    bail!("an uncompressed block's length disagrees with its own complement");
                }
                if out.produced + length as u128 > limit {
                    bail!("the compressed stream expands past what the PNG header states");
                }
                let mut buffer = [0; 8192];
                let mut remaining = length;
                while remaining > 0 {
                    let count = remaining.min(buffer.len());
                    reader.take(&mut buffer[..count])?;
                    for byte in &buffer[..count] {
                        out.push(*byte)?;
                    }
                    remaining -= count;
                }
            }
            1 => inflate_block(&mut reader, &fixed_literals(), &fixed_distances(), &mut out)?,
            2 => {
                let (literals, distances) = dynamic_tables(&mut reader)?;
                inflate_block(&mut reader, &literals, &distances, &mut out)?;
            }
            _ => bail!("the compressed stream names a block type that does not exist"),
        }
        if last {
            break;
        }
    }
    reader.align();
    let mut checksum = [0; 4];
    reader.take(&mut checksum)?;
    let stated = u32::from_be_bytes(checksum);
    let computed = (out.high << 16) | out.low;
    if stated != computed {
        bail!("the compressed stream's checksum is {stated:#x}, not the {computed:#x} it holds");
    }
    if out.produced != limit {
        bail!(
            "the compressed stream expands to {} bytes, not the {limit} the PNG header states",
            out.produced
        );
    }
    out.flush()
}

/// The checksum for small owned test fixtures; decoding keeps it incrementally.
#[cfg(test)]
fn adler32(data: &[u8]) -> u32 {
    let mut low: u32 = 1;
    let mut high: u32 = 0;
    for byte in data {
        low = (low + u32::from(*byte)) % 65_521;
        high = (high + low) % 65_521;
    }
    (high << 16) | low
}

struct InflateOutput<'a> {
    window: [u8; 32_768],
    position: usize,
    pending: [u8; 8192],
    pending_len: usize,
    produced: u128,
    limit: u128,
    low: u32,
    high: u32,
    sink: &'a mut dyn FnMut(&[u8]) -> Result<()>,
}

impl InflateOutput<'_> {
    fn push(&mut self, byte: u8) -> Result<()> {
        if self.produced == self.limit {
            bail!("the compressed stream expands past what the PNG header states");
        }
        self.window[self.position] = byte;
        self.position = (self.position + 1) & (self.window.len() - 1);
        self.produced += 1;
        self.low += u32::from(byte);
        if self.low >= 65_521 {
            self.low -= 65_521;
        }
        self.high += self.low;
        if self.high >= 65_521 {
            self.high -= 65_521;
        }
        self.pending[self.pending_len] = byte;
        self.pending_len += 1;
        if self.pending_len == self.pending.len() {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if self.pending_len > 0 {
            (self.sink)(&self.pending[..self.pending_len])?;
            self.pending_len = 0;
        }
        Ok(())
    }

    fn copy(&mut self, distance: usize, length: usize) -> Result<()> {
        if distance > self.window.len() || distance as u128 > self.produced {
            bail!("a compressed stream copies from before the start of its own output");
        }
        if self.produced + length as u128 > self.limit {
            bail!("the compressed stream expands past what the PNG header states");
        }
        for _ in 0..length {
            let index = (self.position + self.window.len() - distance) & (self.window.len() - 1);
            self.push(self.window[index])?;
        }
        Ok(())
    }
}

fn inflate_block(
    reader: &mut BitReader<'_>,
    literals: &Huffman,
    distances: &Huffman,
    out: &mut InflateOutput<'_>,
) -> Result<()> {
    /// The extra bits and base value of every length symbol from 257 upward.
    const LENGTHS: [(u32, u16); 29] = [
        (0, 3),
        (0, 4),
        (0, 5),
        (0, 6),
        (0, 7),
        (0, 8),
        (0, 9),
        (0, 10),
        (1, 11),
        (1, 13),
        (1, 15),
        (1, 17),
        (2, 19),
        (2, 23),
        (2, 27),
        (2, 31),
        (3, 35),
        (3, 43),
        (3, 51),
        (3, 59),
        (4, 67),
        (4, 83),
        (4, 99),
        (4, 115),
        (5, 131),
        (5, 163),
        (5, 195),
        (5, 227),
        (0, 258),
    ];
    /// The extra bits and base value of every distance symbol.
    const DISTANCES: [(u32, u16); 30] = [
        (0, 1),
        (0, 2),
        (0, 3),
        (0, 4),
        (1, 5),
        (1, 7),
        (2, 9),
        (2, 13),
        (3, 17),
        (3, 25),
        (4, 33),
        (4, 49),
        (5, 65),
        (5, 97),
        (6, 129),
        (6, 193),
        (7, 257),
        (7, 385),
        (8, 513),
        (8, 769),
        (9, 1025),
        (9, 1537),
        (10, 2049),
        (10, 3073),
        (11, 4097),
        (11, 6145),
        (12, 8193),
        (12, 12_289),
        (13, 16_385),
        (13, 24_577),
    ];

    loop {
        let symbol = literals.decode(reader)?;
        match symbol {
            0..=255 => {
                out.push(symbol as u8)?;
            }
            256 => return Ok(()),
            257..=285 => {
                let (extra, base) = LENGTHS[symbol as usize - 257];
                let length = usize::from(base) + reader.read_bits(extra)? as usize;
                let distance_symbol = distances.decode(reader)?;
                let (extra, base) = *DISTANCES
                    .get(distance_symbol as usize)
                    .context("a compressed stream names a distance that does not exist")?;
                let distance = usize::from(base) + reader.read_bits(extra)? as usize;
                out.copy(distance, length)?;
            }
            other => bail!("a compressed stream names literal {other}, which does not exist"),
        }
    }
}

/// Reads bits least significant first, which is the order deflate is written
/// in.
struct BitReader<'a> {
    bytes: &'a mut dyn Read,
    byte: u8,
    remaining: u32,
}

impl BitReader<'_> {
    fn read_bits(&mut self, count: u32) -> Result<u32> {
        let mut value = 0;
        for index in 0..count {
            if self.remaining == 0 {
                let mut byte = [0];
                self.bytes
                    .read_exact(&mut byte)
                    .context("a compressed stream ends inside a symbol")?;
                self.byte = byte[0];
                self.remaining = 8;
            }
            value |= u32::from(self.byte & 1) << index;
            self.byte >>= 1;
            self.remaining -= 1;
        }
        Ok(value)
    }

    fn align(&mut self) {
        self.remaining = 0;
    }

    fn take(&mut self, buffer: &mut [u8]) -> Result<()> {
        self.bytes
            .read_exact(buffer)
            .context("an uncompressed block reaches past the end of its stream")
    }
}

/// One canonical Huffman code, held as the shape deflate defines it by: how
/// many codes there are of each length, and the symbols in code order.
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    /// The code a list of per-symbol code lengths describes. A length of zero
    /// means the symbol has no code.
    fn from_lengths(lengths: &[u8]) -> Result<Self> {
        let mut counts = [0u16; 16];
        for length in lengths {
            let count = counts
                .get_mut(usize::from(*length))
                .context("a Huffman code is longer than deflate permits")?;
            *count += 1;
        }
        counts[0] = 0;
        let mut available = 1i32;
        for count in &counts[1..] {
            available = available * 2 - i32::from(*count);
            if available < 0 {
                bail!("a compressed stream defines overlapping Huffman codes");
            }
        }
        let mut offsets = [0u16; 16];
        for length in 1..16 {
            offsets[length] = offsets[length - 1] + counts[length - 1];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (symbol, length) in lengths.iter().enumerate() {
            if *length != 0 {
                symbols[usize::from(offsets[usize::from(*length)])] =
                    u16::try_from(symbol).context("a Huffman code names too many symbols")?;
                offsets[usize::from(*length)] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    /// Decodes one symbol shortest-length-first by counting contiguous canonical code spans rather
    /// than using a lookup table.
    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for length in 1..16 {
            code |= reader.read_bits(1)? as i32;
            let count = i32::from(self.counts[length]);
            if code - first < count {
                return Ok(self.symbols[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        bail!("a compressed stream holds a code no Huffman table defines")
    }
}

/// The literal code every fixed-Huffman block uses, which deflate states rather
/// than transmits.
fn fixed_literals() -> Huffman {
    let mut lengths = [8u8; 288];
    lengths[144..256].fill(9);
    lengths[256..280].fill(7);
    Huffman::from_lengths(&lengths).expect("the fixed literal code is well formed")
}

fn fixed_distances() -> Huffman {
    Huffman::from_lengths(&[5u8; 30]).expect("the fixed distance code is well formed")
}

fn dynamic_tables(reader: &mut BitReader<'_>) -> Result<(Huffman, Huffman)> {
    /// The order the code-length code's own lengths are written in.
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let literals = reader.read_bits(5)? as usize + 257;
    let distances = reader.read_bits(5)? as usize + 1;
    let code_lengths = reader.read_bits(4)? as usize + 4;
    if literals > 286 || distances > 30 {
        bail!("a compressed block names more codes than deflate defines");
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
                    .context("a compressed block repeats a code length before stating one")?;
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
            other => bail!("a compressed block names code length symbol {other}"),
        }
    }
    if all.len() != literals + distances {
        bail!("a compressed block's code lengths overrun the count it declared");
    }
    Ok((
        Huffman::from_lengths(&all[..literals])?,
        Huffman::from_lengths(&all[literals..])?,
    ))
}

/// Resolves an icon name (absolute path for app-generated files, or plain theme PNG under
/// `theme_path` then system roots), preferring the smallest size >= `size` so downscaling keeps
/// detail.
pub fn find_icon(name: &str, theme_path: Option<&str>, size: u32) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let named = Path::new(name);
    if named.is_absolute() {
        return named.is_file().then(|| named.to_path_buf());
    }
    // Reject non-plain filenames to prevent path traversal (e.g. `../../..`) out of the icon search
    // roots when joined onto each directory.
    if !is_plain_file_name(named) {
        return None;
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(theme) = theme_path.filter(|theme| !theme.is_empty()) {
        // A program's own directory may hold several, separated the way a
        // search path is.
        roots.extend(
            theme
                .split(':')
                .filter(|part| !part.is_empty())
                .map(PathBuf::from),
        );
    }
    roots.extend(ICON_ROOTS.iter().map(PathBuf::from));

    let mut best: Option<(u32, PathBuf)> = None;
    let mut budget = MAX_SEARCHED_ENTRIES;
    for root in roots {
        search_root(&root, name, size, 0, &mut budget, &mut best);
        // A directory the program named outranks the system's, so a match there
        // ends the search rather than being weighed against one further down.
        if best.is_some() {
            break;
        }
    }
    best.map(|(_, path)| path)
}

/// Whether a path is exactly one ordinary name: no separator, no `.` or `..`,
/// and no root.
fn is_plain_file_name(path: &Path) -> bool {
    let mut components = path.components();
    let named = matches!(components.next(), Some(std::path::Component::Normal(_)));
    named && components.next().is_none()
}

/// Probes `name.png` directly in each directory and lists only subdirectories, avoiding reading
/// ~250k picture files across installed themes.
fn search_root(
    directory: &Path,
    name: &str,
    size: u32,
    depth: usize,
    budget: &mut usize,
    best: &mut Option<(u32, PathBuf)>,
) {
    if *budget == 0 {
        return;
    }
    let candidate = directory.join(format!("{name}.png"));
    if candidate.is_file() {
        let rank = size_rank(stated_size(&candidate).unwrap_or(size), size);
        if best.as_ref().is_none_or(|(current, _)| rank < *current) {
            *best = Some((rank, candidate));
        }
    }
    if depth >= MAX_SEARCH_DEPTH {
        return;
    }
    let Ok(listing) = fs::read_dir(directory) else {
        return;
    };
    let mut directories = Vec::new();
    for entry in listing.flatten() {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            directories.push(entry.path());
        }
    }
    for directory in directories {
        search_root(&directory, name, size, depth + 1, budget, best);
    }
}

/// Walks ancestors upward to find the first size-named directory (`hicolor/48x48/apps` vs
/// `Adwaita/apps/48`), returning `None` for flat directories.
fn stated_size(path: &Path) -> Option<u32> {
    path.ancestors().skip(1).find_map(directory_size)
}

/// The pixel size one directory's name states, as themes name them: `48x48`,
/// `48`, or `48x48@2x`. A `scalable` directory holds drawings rather than
/// pictures and names no size.
fn directory_size(directory: &Path) -> Option<u32> {
    let name = directory.file_name()?.to_str()?;
    let leading = name.split(['x', '@']).next()?;
    leading.parse().ok()
}

/// How far a found size is from the wanted one, ordered so that the nearest
/// size at least as large wins, and a smaller one only if nothing larger
/// exists.
fn size_rank(found: u32, wanted: u32) -> u32 {
    if found >= wanted {
        found - wanted
    } else {
        // Every picture smaller than the box stands behind every picture that
        // is not, however close it is.
        u32::MAX / 2 + (wanted - found)
    }
}

pub fn load_named(name: &str, theme_path: Option<&str>, size: u32) -> Option<Bitmap> {
    let path = find_icon(name, theme_path, size)?;
    let file = fs::File::open(&path).ok()?;
    if file.metadata().ok()?.len() > MAX_NAMED_ICON_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_NAMED_ICON_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_NAMED_ICON_BYTES {
        return None;
    }
    match decode_png(&bytes) {
        Ok(bitmap) => Some(bitmap),
        Err(error) => {
            eprintln!(
                "tray_icon_undrawable path={} error={error:#}",
                path.display()
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No bound at all, for tests about the decoder itself rather than a
    /// caller's limit.
    const ANY: PngLimits = PngLimits {
        max_edge: u32::MAX,
        max_pixels: u64::MAX,
    };

    fn inflate_all(stream: &[u8], limit: usize) -> Result<Vec<u8>> {
        let mut output = Vec::new();
        inflate(&mut &stream[..], limit as u128, |bytes| {
            output.extend_from_slice(bytes);
            Ok(())
        })?;
        Ok(output)
    }

    /// Tiny authored streams exercise block/table shapes without storing their
    /// expanded output in the fixture, including very large declared pictures.
    #[derive(Default)]
    struct Bits {
        bytes: Vec<u8>,
        bit: u32,
    }

    impl Bits {
        fn write(&mut self, value: u32, count: u32) {
            for index in 0..count {
                if self.bit == 0 {
                    self.bytes.push(0);
                }
                *self.bytes.last_mut().unwrap() |= (((value >> index) & 1) as u8) << self.bit;
                self.bit = (self.bit + 1) % 8;
            }
        }

        fn code(&mut self, value: u32, count: u32) {
            self.write(value.reverse_bits() >> (32 - count), count);
        }

        fn fixed(&mut self, symbol: u32) {
            match symbol {
                0..=143 => self.code(0x30 + symbol, 8),
                144..=255 => self.code(0x190 + symbol - 144, 9),
                256..=279 => self.code(symbol - 256, 7),
                280..=287 => self.code(0xc0 + symbol - 280, 8),
                _ => panic!("not a fixed literal"),
            }
        }
    }

    fn zero_stream(count: usize, dynamic: bool) -> Vec<u8> {
        assert!(count > 0);
        let mut bits = Bits::default();
        bits.write(1, 1);
        bits.write(if dynamic { 2 } else { 1 }, 2);
        if dynamic {
            bits.write(29, 5); // 286 literal/length symbols.
            bits.write(0, 5); // One distance symbol.
            bits.write(14, 4); // Eighteen code-length symbols, in DEFLATE order.
            for symbol in [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1] {
                bits.write(
                    match symbol {
                        0 => 1,
                        1 | 2 => 2,
                        _ => 0,
                    },
                    3,
                );
            }
            // Literal 0 has code 0; EOB and length 258 have codes 10 and 11.
            for symbol in 0..286 {
                match symbol {
                    0 => bits.code(2, 2),         // Length 1.
                    256 | 285 => bits.code(3, 2), // Length 2.
                    _ => bits.code(0, 1),         // Unused.
                }
            }
            bits.code(2, 2); // Distance 1 has length 1.
            bits.code(0, 1); // First zero literal.
        } else {
            bits.fixed(0);
        }
        let mut remaining = count - 1;
        while remaining >= 258 {
            if dynamic {
                bits.code(3, 2);
            } else {
                bits.fixed(285);
            }
            bits.code(0, if dynamic { 1 } else { 5 });
            remaining -= 258;
        }
        for _ in 0..remaining {
            if dynamic {
                bits.code(0, 1);
            } else {
                bits.fixed(0);
            }
        }
        if dynamic {
            bits.code(2, 2);
        } else {
            bits.fixed(256);
        }
        let mut stream = vec![0x78, 0x01];
        stream.extend(bits.bytes);
        // Every zero leaves Adler's low sum at one.
        stream.extend((((count % 65_521) as u32) << 16 | 1).to_be_bytes());
        stream
    }

    fn png_with_stream(
        shape: (u32, u32),
        depth: u8,
        colour: u8,
        stream: &[u8],
        split: usize,
    ) -> Vec<u8> {
        fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            png.extend((data.len() as u32).to_be_bytes());
            png.extend(kind);
            png.extend(data);
            let mut crc = u32::MAX;
            for byte in kind.iter().chain(data) {
                crc ^= u32::from(*byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ if crc & 1 != 0 { 0xedb8_8320 } else { 0 };
                }
            }
            png.extend((!crc).to_be_bytes());
        }
        let mut png = Vec::from(PNG_SIGNATURE);
        let mut header = Vec::from(shape.0.to_be_bytes());
        header.extend(shape.1.to_be_bytes());
        header.extend([depth, colour, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &header);
        chunk(&mut png, b"IDAT", &[]);
        for data in stream.chunks(split) {
            chunk(&mut png, b"IDAT", data);
        }
        chunk(&mut png, b"IDAT", &[]);
        chunk(&mut png, b"IEND", &[]);
        png
    }

    #[test]
    fn compact_pngs_stream_across_windows_and_single_byte_idat_chunks() {
        let (width, height) = (257u32, 4097u32);
        for dynamic in [false, true] {
            let stream = zero_stream((width as usize + 1) * height as usize, dynamic);
            assert!(stream.len() < 8000);
            let png = png_with_stream((width, height), 8, 0, &stream, 1);
            let mut seen = 0;
            let mut pointer = None;
            let mut thumbnail = [[0u64; 2]; 7];
            assert_eq!(
                decode_png_rows(&png, ANY, |w, h, y, row| {
                    assert_eq!((w, h, y), (width, height, seen));
                    assert_eq!(*pointer.get_or_insert(row.as_ptr()), row.as_ptr());
                    assert_eq!(row.len(), width as usize);
                    assert!(row.iter().all(|p| *p == [0, 0, 0, 255]));
                    let bucket = (u64::from(y) * 7 / u64::from(h)) as usize;
                    thumbnail[bucket][0] += row.iter().map(|p| u64::from(p[3])).sum::<u64>();
                    thumbnail[bucket][1] += u64::from(w);
                    seen += 1;
                    Ok(())
                })
                .unwrap(),
                (width, height)
            );
            assert_eq!(seen, height);
            assert!(thumbnail
                .iter()
                .all(|[sum, count]| *count > 0 && sum / count == 255));
        }
    }

    #[test]
    fn tall_png_reaches_the_sink_before_expanding_or_reading_the_rest() {
        // Only a prefix exists. Its declared packed picture is nearly 8 GiB;
        // the first row must reach the sink without reserving that picture.
        let png = png_with_stream((1, u32::MAX), 8, 0, &zero_stream(8192, true), 1);
        let mut seen = 0;
        let error = decode_png_rows(&png, ANY, |width, height, y, row| {
            assert_eq!((width, height, y), (1, u32::MAX, 0));
            assert_eq!(row, &[[0, 0, 0, 255]]);
            seen += 1;
            bail!("sink cancelled")
        })
        .unwrap_err();
        assert_eq!(seen, 1);
        assert!(format!("{error:#}").contains("sink cancelled"));
    }

    #[test]
    fn a_header_past_the_callers_limits_is_refused_before_any_row_is_reserved() {
        // Declares ~32 GiB per row with 1 byte of image data; refusal must come from the header
        // limit check before reserving two rows, not from OOM.
        let limits = PngLimits {
            max_edge: 16_384,
            max_pixels: 64_000_000,
        };
        for (shape, depth, colour) in [
            ((u32::MAX, 1), 16, 6),
            ((1, u32::MAX), 8, 0),
            ((16_385, 1), 8, 6),
            ((1, 16_385), 8, 6),
            ((16_000, 4_001), 8, 6),
        ] {
            let png = png_with_stream(shape, depth, colour, &[0x78], 1);
            assert!(png.len() < 100, "{shape:?}: {} bytes", png.len());
            let mut emitted = 0;
            let error = decode_png_rows(&png, limits, |_, _, _, _| {
                emitted += 1;
                Ok(())
            })
            .unwrap_err();
            assert_eq!(emitted, 0, "{shape:?}");
            let message = format!("{error:#}");
            assert!(
                message.contains(&format!("a {}x{} PNG is outside", shape.0, shape.1)),
                "{shape:?}: {message}"
            );
            assert!(!message.contains("memory"), "{shape:?}: {message}");
            let error = decode_png_within(&png, limits).unwrap_err();
            assert!(format!("{error:#}").contains("outside"), "{shape:?}");
        }
        // Each bound is inclusive: a picture exactly on it decodes, and one
        // pixel past it is refused.
        let small = PngLimits {
            max_edge: 64,
            max_pixels: 1_000,
        };
        for (shape, admitted) in [
            ((64, 1), true),
            ((1, 64), true),
            ((40, 25), true),
            ((65, 1), false),
            ((1, 65), false),
            ((40, 26), false),
        ] {
            let rows = vec![0; (shape.0 as usize + 1) * shape.1 as usize];
            let png = crate::png::test_png_rows(shape, 8, 0, &rows, &[], &[]);
            let decoded = decode_png_rows(&png, small, |_, _, _, _| Ok(()));
            assert_eq!(decoded.is_ok(), admitted, "{shape:?}");
            assert_eq!(
                decode_png_within(&png, small).is_ok(),
                admitted,
                "{shape:?}"
            );
        }
    }

    #[test]
    fn inflate_retains_the_oldest_history_byte_across_blocks_and_window_wraps() {
        let seed = (0..32_768)
            .map(|i| (i * 37 + i / 17) as u8)
            .collect::<Vec<_>>();
        let mut expected = seed.clone();
        let mut stream = vec![0x78, 0x01, 0x00]; // Non-final stored block.
        stream.extend(32_768u16.to_le_bytes());
        stream.extend((!32_768u16).to_le_bytes());
        stream.extend(&seed);
        let mut bits = Bits::default();
        bits.write(1, 1);
        bits.write(1, 2); // Final fixed block.
        for _ in 0..200 {
            bits.fixed(285); // Length 258.
            bits.code(29, 5); // Distance 24577 plus 13 extra bits.
            bits.write(8191, 13); // The oldest byte in the 32768-byte window.
            for _ in 0..258 {
                expected.push(expected[expected.len() - 32_768]);
            }
        }
        bits.fixed(256);
        stream.extend(bits.bytes);
        stream.extend(adler32(&expected).to_be_bytes());
        assert_eq!(inflate_all(&stream, expected.len()).unwrap(), expected);

        // A match with no preceding literal cannot read uninitialized history.
        let mut bits = Bits::default();
        bits.write(3, 3);
        bits.fixed(285);
        bits.code(0, 5);
        assert!(inflate_all(&[&[0x78, 0x01][..], &bits.bytes].concat(), 258).is_err());
    }

    #[test]
    fn late_validation_failure_keeps_full_decode_from_returning_partial_pixels() {
        let mut stream = zero_stream(258 * 129, true);
        *stream.last_mut().unwrap() ^= 1;
        let png = png_with_stream((257, 129), 8, 0, &stream, 1);
        let mut rows = vec![0; 258 * 129];
        rows[258 * 100] = 5;
        let bad_filter = crate::png::test_png_rows((257, 129), 8, 0, &rows, &[], &[]);
        for (png, reason) in [(png, "checksum"), (bad_filter, "filters a row")] {
            let mut emitted = 0;
            let error = decode_png_rows(&png, ANY, |_, _, _, _| {
                emitted += 1;
                Ok(())
            })
            .unwrap_err();
            assert!(emitted > 0);
            assert!(format!("{error:#}").contains(reason));
            assert!(decode_png(&png).is_err());
        }
    }

    #[test]
    fn row_decoder_refuses_corruption_and_unaddressable_full_output() {
        for (shape, rows) in [
            ((1, 1), vec![5, 0]),
            ((2, 1), vec![0, 1]),
            ((1, 1), vec![0, 1, 2]),
        ] {
            let png = crate::png::test_png_rows(shape, 8, 0, &rows, &[], &[]);
            assert!(decode_png_rows(&png, ANY, |_, _, _, _| Ok(())).is_err());
        }
        let bad_palette = crate::png::test_png_rows((1, 1), 8, 3, &[0, 1], &[1, 2, 3], &[]);
        assert!(decode_png_rows(&bad_palette, ANY, |_, _, _, _| Ok(())).is_err());
        let png = png_with_stream((u32::MAX, u32::MAX), 16, 6, &zero_stream(1, false), 1);
        assert!(decode_png_with_max_pixels(&png, u64::MAX).is_err());
        assert!(Huffman::from_lengths(&[1, 1, 1]).is_err());
        assert!(Huffman::from_lengths(&[16]).is_err());
        for stream in [&[0x78, 0x01, 0x07][..], &[0x78, 0x01, 0x00, 1, 0, 0, 0][..]] {
            assert!(inflate_all(stream, 1).is_err());
        }
        // Declared chunk length cannot overflow even at the address boundary.
        let mut png = Vec::from(PNG_SIGNATURE);
        png.extend(u32::MAX.to_be_bytes());
        png.extend(b"IDAT");
        assert!(decode_png_rows(&png, ANY, |_, _, _, _| Ok(())).is_err());
    }

    #[test]
    fn filtered_png_sizes_follow_the_header_and_callers_own_limits() {
        let header = |width: u32, height: u32, depth: u8| {
            let mut bytes = Vec::new();
            bytes.extend(width.to_be_bytes());
            bytes.extend(height.to_be_bytes());
            bytes.extend([depth, 6, 0, 0, 0]);
            bytes
        };
        for (width, height, depth, expected) in [
            (4096, 2160, 8, 35_391_600),
            (5120, 2880, 8, 58_985_280),
            (4096, 4096, 8, 67_112_960),
            (4096, 4096, 16, 134_221_824),
            (1, 16_777_216, 8, 83_886_080),
            (16_777_216, 1, 16, 134_217_729),
        ] {
            let bytes = header(width, height, depth);
            let parsed = Header::parse(&bytes, 16_777_216, None).unwrap();
            assert_eq!(parsed.filtered_bytes().unwrap(), expected);
            assert!(Header::parse(&bytes, u64::from(width) * u64::from(height) - 1, None).is_err());
            assert!(Header::parse(&bytes, u64::MAX, Some(width.max(height) - 1)).is_err());
        }
        assert!(Header::parse(&header(4096, 4097, 8), 16_777_216, None).is_err());
        assert_eq!(
            Header::parse(&header(100_000_000, 1, 16), u64::MAX, None)
                .unwrap()
                .row_bytes()
                .unwrap(),
            800_000_000
        );
        assert_eq!(
            Header::parse(&header(u32::MAX, u32::MAX, 16), u64::MAX, None)
                .unwrap()
                .filtered_bytes()
                .unwrap(),
            (u128::from(u32::MAX) * 8 + 1) * u128::from(u32::MAX)
        );
    }

    #[test]
    fn png_inflate_still_requires_exact_expansion_and_a_valid_checksum() {
        let payload = b"pixels";
        let mut stream = vec![0x78, 0x01, 0x01];
        stream.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        stream.extend_from_slice(&(!(payload.len() as u16)).to_le_bytes());
        stream.extend_from_slice(payload);
        stream.extend_from_slice(&adler32(payload).to_be_bytes());
        assert_eq!(inflate_all(&stream, payload.len()).unwrap(), payload);
        assert!(inflate_all(&stream, payload.len() - 1).is_err());
        assert!(inflate_all(&stream, payload.len() + 1).is_err());
        assert!(inflate_all(&stream[..stream.len() - 1], payload.len()).is_err());
        *stream.last_mut().unwrap() ^= 1;
        assert!(inflate_all(&stream, payload.len()).is_err());
    }

    #[test]
    fn streaming_rows_match_full_decode_for_every_sample_and_filter_form() {
        for (colour, channels, depths) in [
            (0, 1, &[1, 2, 4, 8, 16][..]),
            (2, 3, &[8, 16][..]),
            (3, 1, &[1, 2, 4, 8][..]),
            (4, 2, &[8, 16][..]),
            (6, 4, &[8, 16][..]),
        ] {
            for &depth in depths {
                for filter in 0..5 {
                    let row_bytes = (5usize * channels * depth as usize).div_ceil(8);
                    let mut rows = vec![];
                    let mut previous = vec![0; row_bytes];
                    let mut expected = Vec::new();
                    for y in 0..4 {
                        let mut current = vec![0u8; row_bytes];
                        let maximum = (1u32 << depth) - 1;
                        for x in 0..5 {
                            let mut values = [0; 4];
                            for (channel, value) in values.iter_mut().take(channels).enumerate() {
                                let sample =
                                    ((x * 37 + y * 53 + channel * 17) as u32) % (maximum + 1);
                                *value = ((sample * 255 + maximum / 2) / maximum) as u8;
                                let index = x * channels + channel;
                                match depth {
                                    16 => current[index * 2..index * 2 + 2]
                                        .copy_from_slice(&(sample as u16).to_be_bytes()),
                                    8 => current[index] = sample as u8,
                                    _ => {
                                        let per_byte = 8 / depth as usize;
                                        current[index / per_byte] |= (sample as u8)
                                            << (8 - depth as usize * (index % per_byte + 1));
                                    }
                                }
                            }
                            expected.push(match colour {
                                0 => [values[0], values[0], values[0], 255],
                                2 => [values[0], values[1], values[2], 255],
                                3 => {
                                    let index = ((x * 37 + y * 53) as u32 % (maximum + 1)) as u8;
                                    [index, 255 - index, 31, 128]
                                }
                                4 => [values[0], values[0], values[0], values[1]],
                                _ => values,
                            });
                        }
                        rows.push(filter);
                        let unit = ((channels * depth as usize) / 8).max(1);
                        for x in 0..row_bytes {
                            let left = x.checked_sub(unit).map_or(0, |i| current[i]);
                            let above = previous[x];
                            let corner = x.checked_sub(unit).map_or(0, |i| previous[i]);
                            let prediction = match filter {
                                0 => 0,
                                1 => left,
                                2 => above,
                                3 => ((u16::from(left) + u16::from(above)) / 2) as u8,
                                _ => paeth(left, above, corner),
                            };
                            rows.push(current[x].wrapping_sub(prediction));
                        }
                        previous = current;
                    }
                    let palette = (0..256)
                        .flat_map(|i| [i as u8, 255 - i as u8, 31])
                        .collect::<Vec<_>>();
                    let alpha = if colour == 3 {
                        vec![128; 256]
                    } else if colour == 0 {
                        vec![0, 7]
                    } else if colour == 2 {
                        vec![0, 7, 0, 26, 0, 45]
                    } else {
                        vec![]
                    };
                    let png =
                        crate::png::test_png_rows((5, 4), depth, colour, &rows, &palette, &alpha);
                    let decoded = decode_png(&png).unwrap();
                    assert_eq!(
                        decoded.pixels, expected,
                        "colour {colour} depth {depth} filter {filter}"
                    );
                    let mut streamed = Vec::new();
                    let mut pointer = None;
                    decode_png_rows(&png, ANY, |width, height, row, pixels| {
                        assert_eq!((width, height), (5, 4));
                        assert_eq!(row as usize, streamed.len() / 5);
                        assert_eq!(*pointer.get_or_insert(pixels.as_ptr()), pixels.as_ptr());
                        streamed.extend_from_slice(pixels);
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(
                        streamed, decoded.pixels,
                        "colour {colour} depth {depth} filter {filter}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_named_icon_with_a_sparse_suffix_past_the_limit_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mark.png");
        let bytes = crate::png::encode_rgba(2, 2, &[9u8; 16]).unwrap();
        seeddesk_atomic_file::write(&path, &bytes).unwrap();
        let link = directory.path().join("linked.png");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(load_named(path.to_str().unwrap(), None, 22).is_some());
        assert!(load_named(link.to_str().unwrap(), None, 22).is_some());

        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_NAMED_ICON_BYTES as u64 + 1)
            .unwrap();
        // The decoder accepts trailing bytes, so the file bound must reject
        // this even though the small PNG at its beginning is still valid.
        assert!(decode_png(&bytes).is_ok());
        assert!(load_named(path.to_str().unwrap(), None, 22).is_none());
        assert!(load_named(link.to_str().unwrap(), None, 22).is_none());
        assert!(load_named("mark", Some(directory.path().to_str().unwrap()), 22).is_none());
    }

    /// Cross-checks the independently written broker PNG encoder against this decoder for agreement
    /// on filters, compressed stream, and row order.
    #[test]
    fn a_png_this_repository_wrote_reads_back_the_picture_it_held() {
        let mut pixels = Vec::new();
        for y in 0..23u32 {
            for x in 0..17u32 {
                pixels.extend_from_slice(&[(x * 15) as u8, (y * 11) as u8, (x * y) as u8, 255]);
            }
        }
        let encoded = crate::png::encode_rgba(17, 23, &pixels).unwrap();
        let decoded = decode_png(&encoded).unwrap();
        assert_eq!((decoded.width, decoded.height), (17, 23));
        for (index, pixel) in decoded.pixels.iter().enumerate() {
            assert_eq!(
                pixel[..3],
                pixels[index * 4..index * 4 + 3],
                "pixel {index} came back changed"
            );
            assert_eq!(pixel[3], 255, "the encoder writes opaque pictures");
        }
    }

    /// The encoder picks a filter per row from the picture's own content, so a
    /// picture built to make it pick each of them is what exercises every
    /// branch of the unfiltering table.
    #[test]
    fn every_row_filter_survives_the_round_trip() {
        let (width, height) = (64u32, 64u32);
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let value = match y % 5 {
                    0 => 0,
                    1 => (x * 4) as u8,
                    2 => (y * 4) as u8,
                    3 => ((x + y) * 2) as u8,
                    _ => (x.wrapping_mul(y) % 251) as u8,
                };
                pixels.extend_from_slice(&[value, value.wrapping_add(60), value / 2, 255]);
            }
        }
        let encoded = crate::png::encode_rgba(width, height, &pixels).unwrap();
        let decoded = decode_png(&encoded).unwrap();
        for (index, pixel) in decoded.pixels.iter().enumerate() {
            assert_eq!(pixel[..3], pixels[index * 4..index * 4 + 3]);
        }
    }

    /// A stream of stored blocks exercises the uncompressed path, which a
    /// picture the encoder compressed never reaches.
    #[test]
    fn an_uncompressed_stream_inflates_to_what_it_stored() {
        let payload: Vec<u8> = (0..300u32).map(|value| (value % 251) as u8).collect();
        let mut stream = vec![0x78, 0x01];
        stream.push(1);
        stream.extend_from_slice(&u16::try_from(payload.len()).unwrap().to_le_bytes());
        stream.extend_from_slice(&(!u16::try_from(payload.len()).unwrap()).to_le_bytes());
        stream.extend_from_slice(&payload);
        stream.extend_from_slice(&adler32(&payload).to_be_bytes());
        assert_eq!(inflate_all(&stream, payload.len()).unwrap(), payload);

        let mut corrupted = stream.clone();
        let last = corrupted.len() - 5;
        corrupted[last] ^= 0x40;
        assert!(inflate_all(&corrupted, payload.len()).is_err());
    }

    #[test]
    fn a_file_that_is_not_a_png_is_refused_rather_than_read() {
        assert!(decode_png(b"").is_err());
        assert!(decode_png(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").is_err());
        let mut truncated = crate::png::encode_rgba(4, 4, &[200u8; 64]).unwrap();
        truncated.truncate(30);
        assert!(decode_png(&truncated).is_err());
    }

    /// The pixels a program sends over the bus are ARGB with the most
    /// significant byte first, whatever byte order the machine has.
    #[test]
    fn a_sent_pixmap_is_read_as_the_colours_it_carried() {
        let bytes = vec![0x80, 0x11, 0x22, 0x33, 0xff, 0x44, 0x55, 0x66];
        let bitmap = from_argb32(2, 1, &bytes).unwrap();
        assert_eq!(
            bitmap.pixels,
            vec![[0x11, 0x22, 0x33, 0x80], [0x44, 0x55, 0x66, 0xff]]
        );
        assert!(from_argb32(2, 1, &bytes[..7]).is_err());
        assert!(from_argb32(0, 1, &[]).is_err());
        assert!(from_argb32(-1, 1, &[]).is_err());
    }

    /// Scaling keeps the picture's proportions, centers it, and averages rather
    /// than samples: a picture of one colour stays that colour at every size,
    /// and a checkerboard becomes its mean instead of one of its two squares.
    #[test]
    fn a_picture_is_fitted_into_the_square_the_bar_offers() {
        let solid = Bitmap {
            width: 64,
            height: 32,
            pixels: vec![[10, 20, 30, 255]; 64 * 32],
        };
        let fitted = solid.fitted(20);
        assert_eq!((fitted.width, fitted.height), (20, 20));
        assert_eq!(fitted.at(10, 10), [10, 20, 30, 255]);
        assert_eq!(fitted.at(10, 0)[3], 0);
        assert_eq!(fitted.at(10, 19)[3], 0);

        let mut checker = Bitmap::empty(32, 32);
        for y in 0..32 {
            for x in 0..32 {
                let black = (x + y) % 2 == 0;
                checker.pixels[y * 32 + x] = if black {
                    [0, 0, 0, 255]
                } else {
                    [255, 255, 255, 255]
                };
            }
        }
        let fitted = checker.fitted(8);
        let middle = fitted.at(4, 4);
        assert!(
            (100..=155).contains(&middle[0]),
            "a checkerboard averages to its middle, not to one of its squares: {middle:?}"
        );
        assert_eq!(middle[3], 255);
    }

    #[test]
    fn a_picture_smaller_than_the_box_is_centered_rather_than_stretched() {
        let mut small = Bitmap::empty(16, 16);
        for (index, pixel) in small.pixels.iter_mut().enumerate() {
            *pixel = [(index % 256) as u8, 90, 40, 255];
        }
        let fitted = small.fitted(20);
        assert_eq!((fitted.width, fitted.height), (20, 20));
        for y in 0..16 {
            for x in 0..16 {
                assert_eq!(
                    fitted.at(x + 2, y + 2),
                    small.at(x, y),
                    "pixel {x},{y} of a picture that fits is the pixel the program drew"
                );
            }
        }
        assert_eq!(fitted.at(0, 0)[3], 0, "the margin around it stays empty");
        assert_eq!(fitted.at(19, 19)[3], 0);
    }

    #[test]
    fn transparent_pixels_do_not_tint_the_pixels_beside_them() {
        let mut bitmap = Bitmap::empty(4, 4);
        for (index, pixel) in bitmap.pixels.iter_mut().enumerate().take(16) {
            *pixel = if index % 2 == 0 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 0]
            };
        }
        let fitted = bitmap.fitted(2);
        for pixel in &fitted.pixels {
            assert_eq!(pixel[..3], [255, 0, 0], "only the drawn colour survives");
            assert_eq!(pixel[3], 128, "half of it was covered");
        }
    }

    #[test]
    fn a_picture_of_nothing_is_recognized_as_nothing() {
        assert!(Bitmap::empty(8, 8).is_blank());
        let mut drawn = Bitmap::empty(8, 8);
        drawn.pixels[3][3] = 1;
        assert!(!drawn.is_blank());
    }

    #[test]
    fn the_nearest_size_that_is_not_smaller_is_the_one_chosen() {
        assert!(size_rank(22, 22) < size_rank(24, 22));
        assert!(size_rank(24, 22) < size_rank(48, 22));
        assert!(size_rank(48, 22) < size_rank(16, 22));
        assert!(size_rank(16, 22) < size_rank(8, 22));
    }

    #[test]
    fn a_size_directory_is_read_from_its_name() {
        assert_eq!(directory_size(Path::new("/a/48x48")), Some(48));
        assert_eq!(directory_size(Path::new("/a/32")), Some(32));
        assert_eq!(directory_size(Path::new("/a/16x16@2x")), Some(16));
        assert_eq!(directory_size(Path::new("/a/scalable")), None);
        assert_eq!(directory_size(Path::new("/a/apps")), None);
    }

    #[test]
    fn an_icon_states_its_size_wherever_its_theme_puts_it() {
        assert_eq!(
            stated_size(Path::new("/usr/share/icons/hicolor/48x48/apps/seed.png")),
            Some(48)
        );
        assert_eq!(
            stated_size(Path::new("/usr/share/icons/Adwaita/apps/24/seed.png")),
            Some(24)
        );
        assert_eq!(stated_size(Path::new("/tmp/generated/seed.png")), None);
        assert_eq!(
            stated_size(Path::new("/usr/share/icons/hicolor/scalable/apps/seed.png")),
            None
        );
    }

    #[test]
    fn an_absolute_name_is_the_file_it_names() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mark.png");
        seeddesk_atomic_file::write(&path, crate::png::encode_rgba(2, 2, &[9u8; 16]).unwrap())
            .unwrap();
        assert_eq!(
            find_icon(path.to_str().unwrap(), None, 22),
            Some(path.clone())
        );
        assert_eq!(find_icon("/nowhere/at/all.png", None, 22), None);
        assert_eq!(find_icon("", None, 22), None);
    }

    #[test]
    fn a_named_theme_directory_is_searched_for_the_icon_by_size() {
        let directory = tempfile::tempdir().unwrap();
        let theme = directory.path();
        for size in ["16x16", "24x24", "256x256"] {
            let path = theme.join(size).join("apps");
            fs::create_dir_all(&path).unwrap();
            seeddesk_atomic_file::write(
                path.join("chatter.png"),
                crate::png::encode_rgba(2, 2, &[7u8; 16]).unwrap(),
            )
            .unwrap();
        }
        let found = find_icon("chatter", Some(theme.to_str().unwrap()), 20).unwrap();
        assert!(
            found.to_str().unwrap().contains("24x24"),
            "{} is not the nearest size at or above twenty",
            found.display()
        );
        assert_eq!(
            find_icon("nothing-here", Some(theme.to_str().unwrap()), 20),
            None
        );
    }

    /// Covers theme/size/category directory layouts up to depth 3 and verifies directories deeper
    /// than any real theme uses are not searched.
    #[test]
    fn a_picture_is_found_wherever_a_theme_lays_its_directories_out() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let picture = crate::png::encode_rgba(2, 2, &[5u8; 16]).unwrap();
        let reachable = ["mark.png", "theme/mark.png", "theme/48x48/apps/mark.png"];
        for (index, relative) in reachable.iter().enumerate() {
            let root = root.join(format!("root{index}"));
            let path = root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(&path, &picture).unwrap();
            assert_eq!(
                find_icon("mark", Some(root.to_str().unwrap()), 48),
                Some(path),
                "a picture at {relative} was not found"
            );
        }
        let deep = root.join("deep");
        let buried = deep.join("theme/48x48/apps/legacy/mark.png");
        fs::create_dir_all(buried.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&buried, &picture).unwrap();
        assert_eq!(
            find_icon("mark", Some(deep.to_str().unwrap()), 48),
            None,
            "a picture buried deeper than any theme lays one out is not read"
        );
    }

    /// The name is joined onto every directory searched, so a name that is a
    /// path rather than a name is refused outright. A program that could name
    /// one would be naming files outside the icon directories entirely.
    #[test]
    fn a_name_that_is_a_path_is_never_searched_with() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let outside = root.join("outside.png");
        seeddesk_atomic_file::write(&outside, crate::png::encode_rgba(2, 2, &[3u8; 16]).unwrap())
            .unwrap();
        let theme = root.join("theme");
        fs::create_dir_all(&theme).unwrap();
        for name in ["../outside", "theme/../outside", ".", "..", "./outside"] {
            assert_eq!(
                find_icon(name, Some(theme.to_str().unwrap()), 22),
                None,
                "{name} was searched with"
            );
        }
    }
}

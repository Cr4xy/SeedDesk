//! PNG decoding into the operation's shared disk-backed scratch storage.

use super::{apply_transparency, colour_key, paeth, sample, Header, Limits, Pass, SIGNATURE};
use crate::deflate::{zlib_to, Crc32, StreamError};
use crate::picture::scratch::{Array, Raster, Scratch};
use crate::picture::Unreadable;

const PIXELS_PER_RUN: usize = 1024;
const ROW_BUFFER_BYTES: usize = PIXELS_PER_RUN * 8;

/// Decode once without retaining IDAT, inflated data, rows or pixels in RAM.
/// The two row arrays and raster share the caller's scratch file and cache.
pub(crate) fn decode_indexed(
    bytes: &[u8],
    limits: Limits,
    scratch: &Scratch,
) -> Result<Raster, Unreadable> {
    let metadata = Metadata::parse(bytes, limits).map_err(Unreadable::Damaged)?;
    let expected = metadata
        .header
        .filtered_bytes()
        .map_err(Unreadable::Damaged)?;
    let raster = Raster::new(metadata.header.width, metadata.header.height, 0, scratch)?;
    let mut rows = Rows::new(&metadata, scratch, raster)?;
    let length = zlib_to(
        Idat::new(bytes, metadata.compressed_bytes),
        expected,
        |raw| rows.consume(raw),
    )
    .map_err(|error| match error {
        StreamError::Data(reason) => Unreadable::Damaged(reason),
        StreamError::Sink(error) => error,
    })?;
    // Preserve memory-reader error order (zlib, row length/filters, palette) even if a run failed
    // earlier.
    if length < expected {
        return Err(Unreadable::Damaged(format!(
            "this PNG's picture is {length} bytes, short of the {expected} its size states"
        )));
    }
    if let Some(reason) = rows.filter_error.or(rows.pixel_error) {
        return Err(Unreadable::Damaged(reason));
    }
    Ok(rows.raster)
}

struct Metadata {
    header: Header,
    // Cap stored palette at 256 entries; 8-bit samples cannot index beyond 255 even when PLTE has
    // more.
    palette: [[u8; 4]; 256],
    palette_len: usize,
    key: Option<[u16; 3]>,
    compressed_bytes: usize,
}

impl Metadata {
    fn parse(bytes: &[u8], limits: Limits) -> Result<Self, String> {
        if !bytes.starts_with(&SIGNATURE) {
            return Err("that is not a PNG picture".to_owned());
        }
        let mut position = SIGNATURE.len();
        let mut header = None;
        let mut palette = [[0; 4]; 256];
        let mut palette_len = 0;
        let mut key = None;
        let mut compressed_bytes = 0;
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
                b"IHDR" => header = Some(Header::parse(data, limits)?),
                b"PLTE" => {
                    palette_len = (data.len() / 3).min(palette.len());
                    for (entry, rgb) in palette.iter_mut().zip(data.as_chunks::<3>().0) {
                        *entry = [rgb[0], rgb[1], rgb[2], 255];
                    }
                }
                b"tRNS" => {
                    let header = header
                        .as_ref()
                        .ok_or("this PNG states its transparency before its size")?;
                    apply_transparency(header, &mut palette[..palette_len], data);
                    key = colour_key(header, data);
                }
                b"IDAT" => compressed_bytes += data.len(),
                b"IEND" => break,
                _ => {}
            }
            position = crc_end;
        }
        let header = header.ok_or("this PNG carries no size")?;
        if compressed_bytes == 0 {
            return Err("this PNG carries no picture".to_owned());
        }
        Ok(Self {
            header,
            palette,
            palette_len,
            key,
            compressed_bytes,
        })
    }
}

/// Walk validated chunk boundaries again rather than allocating an IDAT
/// concatenation or an array containing every chunk's location.
struct Idat<'a> {
    bytes: &'a [u8],
    position: usize,
    chunk: &'a [u8],
    remaining: usize,
}

impl<'a> Idat<'a> {
    fn new(bytes: &'a [u8], remaining: usize) -> Self {
        Self {
            bytes,
            position: SIGNATURE.len(),
            chunk: &[],
            remaining,
        }
    }
}

impl Iterator for Idat<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<u8> {
        if self.remaining == 0 {
            return None;
        }
        while self.chunk.is_empty() {
            let at = self.position;
            let length =
                u32::from_be_bytes(self.bytes[at..at + 4].try_into().expect("four")) as usize;
            let end = at + 8 + length;
            self.position = end + 4;
            if &self.bytes[at + 4..at + 8] == b"IDAT" {
                self.chunk = &self.bytes[at + 8..end];
            }
        }
        let byte = self.chunk[0];
        self.chunk = &self.chunk[1..];
        self.remaining -= 1;
        Some(byte)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for Idat<'_> {}

struct Rows<'a> {
    metadata: &'a Metadata,
    raster: Raster,
    current: Array<u8>,
    previous: Array<u8>,
    passes: Vec<Pass>,
    pass_index: usize,
    row_index: u32,
    row_offset: usize,
    filter: Option<u8>,
    filter_error: Option<String>,
    pixel_error: Option<String>,
}

impl<'a> Rows<'a> {
    fn new(metadata: &'a Metadata, scratch: &Scratch, raster: Raster) -> Result<Self, Unreadable> {
        let row_bytes = metadata.header.row_bytes(metadata.header.width);
        Ok(Self {
            metadata,
            raster,
            current: scratch.array(row_bytes, 0u8)?,
            previous: scratch.array(row_bytes, 0u8)?,
            passes: metadata.header.passes(),
            pass_index: 0,
            row_index: 0,
            row_offset: 0,
            filter: None,
            filter_error: None,
            pixel_error: None,
        })
    }

    fn consume(&mut self, mut raw: &[u8]) -> Result<(), Unreadable> {
        let mut rebuilt = [0u8; ROW_BUFFER_BYTES];
        let mut above = [0u8; ROW_BUFFER_BYTES];
        let unit = self.metadata.header.filter_unit();
        while !raw.is_empty() && self.filter_error.is_none() {
            let pass = self.passes[self.pass_index];
            let row_bytes = self.metadata.header.row_bytes(pass.width);
            let filter = match self.filter {
                Some(filter) => filter,
                None => {
                    let filter = raw[0];
                    raw = &raw[1..];
                    self.filter = Some(filter);
                    if filter > 4 {
                        self.filter_error =
                            Some(format!("this PNG filters a row with method {filter}"));
                        continue;
                    }
                    filter
                }
            };
            let count = raw
                .len()
                .min(row_bytes - self.row_offset)
                .min(rebuilt.len());
            if self.row_index != 0 {
                self.previous.read(self.row_offset, &mut above[..count])?;
            } else {
                above[..count].fill(0);
            }
            // A run can begin inside a pixel or filter unit, so retain just
            // the at-most-eight preceding bytes of each indexed row.
            let mut left = [0u8; 8];
            let mut corner = [0u8; 8];
            let preceding = self.row_offset.min(unit);
            if preceding != 0 {
                self.current.read(
                    self.row_offset - preceding,
                    &mut left[unit - preceding..unit],
                )?;
                if self.row_index != 0 {
                    self.previous.read(
                        self.row_offset - preceding,
                        &mut corner[unit - preceding..unit],
                    )?;
                }
            }
            for index in 0..count {
                let slot = index % unit;
                let prediction = match filter {
                    0 => 0,
                    1 => left[slot],
                    2 => above[index],
                    3 => ((u16::from(left[slot]) + u16::from(above[index])) / 2) as u8,
                    _ => paeth(left[slot], above[index], corner[slot]),
                };
                rebuilt[index] = raw[index].wrapping_add(prediction);
                left[slot] = rebuilt[index];
                corner[slot] = above[index];
            }
            self.current.write(self.row_offset, &rebuilt[..count])?;
            self.row_offset += count;
            raw = &raw[count..];
            if self.row_offset == row_bytes {
                self.render_row(pass)?;
                std::mem::swap(&mut self.current, &mut self.previous);
                self.filter = None;
                self.row_offset = 0;
                self.row_index += 1;
                if self.row_index == pass.height {
                    self.row_index = 0;
                    self.pass_index += 1;
                }
            }
        }
        Ok(())
    }

    fn render_row(&mut self, pass: Pass) -> Result<(), Unreadable> {
        if self.pixel_error.is_some() {
            return Ok(());
        }
        let header = &self.metadata.header;
        let channels = header.channels();
        let mut bytes = [0u8; ROW_BUFFER_BYTES];
        let mut pixels = [0u32; PIXELS_PER_RUN];
        let y = pass.top + self.row_index * pass.down;
        let mut column = 0;
        while column < pass.width {
            let count = ((pass.width - column) as usize).min(pixels.len());
            let start = column as usize * channels * usize::from(header.depth) / 8;
            let length = (count * channels * usize::from(header.depth)).div_ceil(8);
            self.current.read(start, &mut bytes[..length])?;
            for (offset, pixel) in pixels[..count].iter_mut().enumerate() {
                let mut samples = [0u16; 4];
                for (channel, value) in samples.iter_mut().take(channels).enumerate() {
                    *value = sample(&bytes[..length], offset * channels + channel, header.depth);
                }
                match header.pixel(
                    samples,
                    &self.metadata.palette[..self.metadata.palette_len],
                    self.metadata.key,
                ) {
                    Ok([red, green, blue, alpha]) => {
                        *pixel = crate::picture::argb(red, green, blue, alpha)
                    }
                    Err(reason) => {
                        self.pixel_error = Some(reason);
                        return Ok(());
                    }
                }
            }
            let x = pass.left + column * pass.across;
            if pass.across == 1 {
                self.raster.write_span(y, x, &pixels[..count])?;
            } else {
                for (offset, pixel) in pixels[..count].iter().enumerate() {
                    self.raster
                        .set_pixel(x + offset as u32 * pass.across, y, *pixel)?;
                }
            }
            column += count as u32;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::png::{decode_shown, write_chunk, zlib_stream};

    const LIMITS: Limits = Limits {
        max_edge: 10_000,
        max_pixels: 1_000_000,
    };

    fn assembled(header: &[u8], palette: &[u8], transparency: &[u8], raw: &[u8]) -> Vec<u8> {
        let mut file = Vec::from(SIGNATURE);
        write_chunk(&mut file, b"IHDR", header).unwrap();
        if !palette.is_empty() {
            write_chunk(&mut file, b"PLTE", palette).unwrap();
        }
        if !transparency.is_empty() {
            write_chunk(&mut file, b"tRNS", transparency).unwrap();
        }
        let compressed = zlib_stream(raw);
        // Split even the wrapper header and checksum, and retain empty IDAT
        // chunks and metadata between runs, as accepted by the slice reader.
        for (index, run) in compressed.chunks(3).enumerate() {
            write_chunk(&mut file, b"IDAT", &[]).unwrap();
            write_chunk(&mut file, b"IDAT", run).unwrap();
            if index % 7 == 0 {
                write_chunk(&mut file, b"tEXt", b"fixture\0png").unwrap();
            }
        }
        write_chunk(&mut file, b"IEND", &[]).unwrap();
        file
    }

    fn fixture(width: u32, height: u32, colour: u8, depth: u8, interlace: bool) -> Vec<u8> {
        let mut header_bytes = Vec::new();
        header_bytes.extend(width.to_be_bytes());
        header_bytes.extend(height.to_be_bytes());
        header_bytes.extend([depth, colour, 0, 0, u8::from(interlace)]);
        let header = Header::parse(&header_bytes, LIMITS).unwrap();
        let entries = (1usize << depth.min(4)).min(16);
        let maximum = (1u32 << depth) - 1;
        let value = |x: u32, y: u32, channel: usize| -> u16 {
            let sample = x * 7919 + y * 257 + channel as u32 * 1337;
            if colour == 3 {
                (sample % entries as u32) as u16
            } else {
                (sample & maximum) as u16
            }
        };
        let mut palette = Vec::new();
        let mut transparency = Vec::new();
        if colour == 3 {
            for index in 0..entries {
                palette.extend([(index * 17) as u8, (index * 31) as u8, (index * 53) as u8]);
                transparency.push((index * 37) as u8);
            }
        } else if colour == 0 || colour == 2 {
            for channel in 0..header.channels() {
                transparency.extend(value(1, 1, channel).to_be_bytes());
            }
        }
        let mut raw = Vec::new();
        for (pass_index, pass) in header.passes().iter().enumerate() {
            let bytes = header.row_bytes(pass.width);
            let mut above = vec![0u8; bytes];
            for row_index in 0..pass.height {
                let mut row = vec![0u8; bytes];
                for column in 0..pass.width as usize {
                    for channel in 0..header.channels() {
                        let x = pass.left + column as u32 * pass.across;
                        let y = pass.top + row_index * pass.down;
                        let sample = value(x, y, channel);
                        let index = column * header.channels() + channel;
                        match depth {
                            16 => {
                                row[index * 2..index * 2 + 2].copy_from_slice(&sample.to_be_bytes())
                            }
                            8 => row[index] = sample as u8,
                            _ => {
                                let per_byte = 8 / usize::from(depth);
                                let shift = 8 - usize::from(depth) * (index % per_byte + 1);
                                row[index / per_byte] |= (sample as u8) << shift;
                            }
                        }
                    }
                }
                let filter = ((pass_index + row_index as usize) % 5) as u8;
                raw.push(filter);
                let unit = header.filter_unit();
                for index in 0..bytes {
                    let left = if index >= unit { row[index - unit] } else { 0 };
                    let corner = if index >= unit {
                        above[index - unit]
                    } else {
                        0
                    };
                    let prediction = match filter {
                        0 => 0,
                        1 => left,
                        2 => above[index],
                        3 => ((u16::from(left) + u16::from(above[index])) / 2) as u8,
                        _ => paeth(left, above[index], corner),
                    };
                    raw.push(row[index].wrapping_sub(prediction));
                }
                above = row;
            }
        }
        assembled(&header_bytes, &palette, &transparency, &raw)
    }

    fn same(file: &[u8]) {
        let memory = decode_shown(file, LIMITS);
        let indexed = decode_indexed(file, LIMITS, &Scratch::for_test());
        match (memory, indexed) {
            (Ok((width, height, pixels)), Ok(raster)) => {
                assert_eq!((raster.width(), raster.height()), (width, height));
                let mut row = vec![0; width as usize];
                for y in 0..height {
                    raster.read_span(y, 0, &mut row).unwrap();
                    assert_eq!(
                        row,
                        pixels[y as usize * width as usize..(y as usize + 1) * width as usize]
                    );
                }
            }
            (Err(expected), Err(Unreadable::Damaged(actual))) => assert_eq!(actual, expected),
            (memory, indexed) => panic!(
                "different PNG results: memory={memory:?}, indexed={:?}",
                indexed.err()
            ),
        }
    }

    #[test]
    fn indexed_samples_filters_keys_palettes_and_adam7_match_memory() {
        for (colour, depths) in [
            (0, &[1, 2, 4, 8, 16][..]),
            (2, &[8, 16][..]),
            (3, &[1, 2, 4, 8][..]),
            (4, &[8, 16][..]),
            (6, &[8, 16][..]),
        ] {
            for depth in depths {
                for interlace in [false, true] {
                    same(&fixture(19, 11, colour, *depth, interlace));
                }
            }
        }
        for (width, height) in [(1, 1), (3, 9), (9, 2)] {
            same(&fixture(width, height, 6, 16, true));
        }
        // Cross both fixed output-run and pixel-run boundaries, including a
        // six-byte filter unit that does not divide the fixed run size.
        for (colour, depth) in [(6, 8), (2, 16), (3, 1)] {
            for interlace in [false, true] {
                same(&fixture(2053, 7, colour, depth, interlace));
            }
        }
    }

    #[test]
    fn indexed_png_preserves_source_refusals_and_validation_order() {
        let file = fixture(3, 2, 3, 2, false);
        for end in (0..file.len().min(80)).chain(file.len().saturating_sub(48)..file.len()) {
            same(&file[..end]);
        }
        // Flip every byte, including all pixel metadata CRC fields, IDAT
        // headers/data and ignored chunks; both paths must agree on errors.
        for index in 0..file.len() {
            let mut damaged = file.clone();
            damaged[index] ^= 1;
            same(&damaged);
        }
        let header = [0, 0, 0, 1, 0, 0, 0, 2, 8, 3, 0, 0, 0];
        for raw in [
            &[0, 7, 5, 0][..],
            &[5, 0][..],
            &[0, 0][..],
            &[0, 0, 0, 0, 0][..],
        ] {
            // Invalid palette followed by invalid filter, short invalid
            // filter, short valid rows, and expansion past the header.
            same(&assembled(&header, &[1, 2, 3], &[], raw));
        }
        // Extra unreachable palette entries remain compatible and do not
        // become source-sized memory in the indexed metadata parser.
        let mut palette = vec![0; 3 * 1024 + 2];
        palette[0..3].copy_from_slice(&[10, 20, 30]);
        same(&assembled(&header, &palette, &[128], &[0, 0, 0, 0]));
    }
}

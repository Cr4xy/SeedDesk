//! Inverse transforms adapted from IJG's jidctint.c and jidctred.c; this software is based in part
//! on the work of the Independent JPEG Group.

use super::scratch::{Array, Raster, Scratch, Stored};
use super::{argb, canvas, check, finished, memory, Limits, Picture, Unreadable};
use crate::png::Unwritable;

/// The zig-zag order the coefficients of one block are stored in: the
/// position in the block of each coefficient as it arrives.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// The example luminance quantization table from the standard's annex, which
/// every encoder scales by its own quality setting.
const LUMA_QUANT: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

/// The example chrominance table from the same annex. Colour is quantized
/// harder than brightness because an eye notices it less.
const CHROMA_QUANT: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// Standard annex Huffman tables (16 code-length counts then symbols). Used by the encoder and as
/// fallback when motion-JPEG frames omit tables.
const DC_LUMA_COUNTS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_SYMBOLS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const DC_CHROMA_COUNTS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_SYMBOLS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_LUMA_COUNTS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_LUMA_SYMBOLS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];
const AC_CHROMA_COUNTS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_CHROMA_SYMBOLS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

/// The most scans one picture may be written in. A progressive encoder
/// writes about ten; a file of thousands would only make the reader walk
/// every block thousands of times.
const MAX_SCANS: usize = 256;

const INDEXED_SPAN: usize = 512;

/// Reads the frame header's dimensions without decoding pixels.
/// Errors if not a JPEG, truncated before the frame header, or stating height only after the
/// picture (fax-only).
pub fn size(bytes: &[u8]) -> Result<(u32, u32), Unreadable> {
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return Err(Unreadable::NotAPicture);
    }
    let mut at = 2;
    loop {
        let marker = next_marker(bytes, &mut at).ok_or(Unreadable::Truncated)?;
        if !has_length(marker) {
            continue;
        }
        let body = segment(bytes, &mut at)?;
        if is_frame(marker) {
            let header = body.get(..5).ok_or(Unreadable::Truncated)?;
            let height = u32::from(u16::from_be_bytes([header[1], header[2]]));
            let width = u32::from(u16::from_be_bytes([header[3], header[4]]));
            if height == 0 {
                return Err(Unreadable::Unsupported(
                    "a height stated only after the picture".to_owned(),
                ));
            }
            return Ok((width, height));
        }
    }
}

pub fn decode(bytes: &[u8], limits: Limits) -> Result<Picture, Unreadable> {
    decode_reduced(bytes, limits, Reduction::Full)
}

/// Scaled decoding factor using a smaller inverse transform over low-frequency coefficients (like
/// libjpeg), reducing transform cost and memory to 1/4, 1/16, or 1/64.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Reduction {
    #[default]
    Full,
    /// Half the width and half the height, rounded up.
    Half,
    /// A quarter of each, rounded up.
    Quarter,
    /// An eighth of each, rounded up: one pixel for every block.
    Eighth,
}

impl Reduction {
    pub const ALL: [Self; 4] = [Self::Full, Self::Half, Self::Quarter, Self::Eighth];

    #[must_use]
    pub const fn divisor(self) -> u32 {
        match self {
            Self::Full => 1,
            Self::Half => 2,
            Self::Quarter => 4,
            Self::Eighth => 8,
        }
    }

    #[must_use]
    pub const fn size(self, width: u32, height: u32) -> (u32, u32) {
        let divisor = self.divisor();
        (width.div_ceil(divisor), height.div_ceil(divisor))
    }

    /// The smallest reduction of a `width` by `height` picture that is still
    /// at least `wanted` across and down, or the full picture when even that
    /// is smaller than `wanted`.
    #[must_use]
    pub fn covering(width: u32, height: u32, wanted: (u32, u32)) -> Self {
        Self::ALL
            .into_iter()
            .rev()
            .find(|reduction| {
                let (across, down) = reduction.size(width, height);
                across >= wanted.0 && down >= wanted.1
            })
            .unwrap_or(Self::Full)
    }

    const fn block(self) -> usize {
        8 / self.divisor() as usize
    }
}

/// Reads a JPEG at `reduction` scale ([`Reduction::size`]); `limits` still apply to the stated
/// pre-reduction dimensions.
pub fn decode_reduced(
    bytes: &[u8],
    limits: Limits,
    reduction: Reduction,
) -> Result<Picture, Unreadable> {
    let mut decoder = Decoder::new(bytes, limits, None, reduction)?;
    decoder.read()?;
    decoder.picture()
}

/// Decodes into scratch-backed indexed storage: retained coefficients and sample planes share the
/// raster's scratch file, keeping only single blocks and bounded spans in RAM.
pub(crate) fn decode_indexed(
    bytes: &[u8],
    limits: Limits,
    scratch: &Scratch,
) -> Result<Raster, Unreadable> {
    let mut decoder = Decoder::new(bytes, limits, Some(scratch.clone()), Reduction::Full)?;
    decoder.read()?;
    decoder.indexed_picture(scratch)
}

impl<'a> Decoder<'a> {
    fn new(
        bytes: &'a [u8],
        limits: Limits,
        scratch: Option<Scratch>,
        reduction: Reduction,
    ) -> Result<Self, Unreadable> {
        if !bytes.starts_with(&[0xff, 0xd8]) {
            return Err(Unreadable::NotAPicture);
        }
        Ok(Self {
            bytes,
            limits,
            scratch,
            reduction,
            quantizers: [None; 4],
            dc_tables: [None, None, None, None],
            ac_tables: [None, None, None, None],
            restart_interval: 0,
            adobe: None,
            jfif: false,
            frame: None,
            scans: 0,
        })
    }
}

struct Decoder<'a> {
    bytes: &'a [u8],
    limits: Limits,
    scratch: Option<Scratch>,
    reduction: Reduction,
    /// Each quantization table in zig-zag order, as the file states it.
    quantizers: [Option<[u16; 64]>; 4],
    dc_tables: [Option<Box<Huffman>>; 4],
    ac_tables: [Option<Box<Huffman>>; 4],
    restart_interval: usize,
    /// The colour transform an Adobe segment names, when there is one.
    adobe: Option<u8>,
    jfif: bool,
    frame: Option<Frame>,
    scans: usize,
}

struct Frame {
    progressive: bool,
    /// The size read, which is the stated size reduced.
    width: usize,
    height: usize,
    components: Vec<Component>,
    mcus_across: usize,
    mcus_down: usize,
    /// Whether components sampled at half the size read are spread smoothly
    /// over the pixels between their samples, which libjpeg does except
    /// when every block becomes a single pixel.
    fancy: bool,
    /// True when coefficients must be retained across scans (progressive or component-at-a-time);
    /// single-scan interleaved pictures transform block-by-block as read.
    kept: bool,
}

struct Component {
    id: u8,
    /// How many samples across and down this component has for every one of
    /// the most finely sampled component's.
    across: usize,
    down: usize,
    quantizer: usize,
    /// Its blocks, padded out to whole minimum coded units.
    blocks_across: usize,
    blocks_down: usize,
    /// How many of its blocks a scan of it alone codes, across and down:
    /// those its stated samples reach, without the padding.
    coded: (usize, usize),
    /// How many samples across and down each block becomes: eight, or fewer
    /// for a reduced read.
    block: usize,
    /// How many pixels of the size read each of its samples covers, across
    /// and down.
    expand: (usize, usize),
    /// Its samples: the size read scaled by its sampling, rounded up.
    width: usize,
    height: usize,
    coefficients: Samples<i16>,
    plane: Samples<u8>,
}

/// The decoder's source-sized arrays have one implementation of the codec
/// and two storage backends. The ordinary reader keeps its contiguous arrays;
/// the indexed reader never allocates a source-sized array in memory.
enum Samples<T: Stored> {
    Memory(Vec<T>),
    Indexed(Array<T>),
}

impl<T: Stored + Default> Samples<T> {
    const fn new() -> Self {
        Self::Memory(Vec::new())
    }

    fn allocate(&mut self, count: usize, scratch: Option<&Scratch>) -> Result<(), Unreadable> {
        if let Some(scratch) = scratch {
            *self = Self::Indexed(scratch.array(count, T::default())?);
        } else if let Self::Memory(values) = self {
            reserve(values, count)?;
        }
        Ok(())
    }

    fn len(&self) -> usize {
        match self {
            Self::Memory(values) => values.len(),
            Self::Indexed(values) => values.len(),
        }
    }

    fn read(&self, at: usize, out: &mut [T]) -> Result<(), Unreadable> {
        match self {
            Self::Memory(values) => out.copy_from_slice(&values[at..at + out.len()]),
            Self::Indexed(values) => return values.read(at, out),
        }
        Ok(())
    }
}

impl Samples<i16> {
    fn update_block(
        &mut self,
        at: usize,
        update: impl FnOnce(&mut [i16]) -> Result<(), Unreadable>,
    ) -> Result<(), Unreadable> {
        match self {
            Self::Memory(values) => update(&mut values[at..at + 64]),
            Self::Indexed(values) => {
                let mut block = [0; 64];
                // Every retained block visit reads and writes 128 bytes of
                // coefficients, including progressive refinement visits.
                values.read(at, &mut block)?;
                update(&mut block)?;
                values.write(at, &block)
            }
        }
    }
}

impl Samples<u8> {
    fn transform(
        &mut self,
        at: usize,
        stride: usize,
        size: usize,
        block: &[i16; 64],
        quantizer: &[u16; 64],
    ) -> Result<(), Unreadable> {
        match self {
            Self::Memory(values) => {
                inverse_transform(block, quantizer, &mut values[at..], stride, size);
            }
            Self::Indexed(values) => {
                let mut samples = [0; 64];
                inverse_transform(block, quantizer, &mut samples, size, size);
                for row in 0..size {
                    values.write(at + row * stride, &samples[row * size..(row + 1) * size])?;
                }
            }
        }
        Ok(())
    }

    fn memory(&self) -> &[u8] {
        match self {
            Self::Memory(values) => values,
            Self::Indexed(_) => unreachable!("the ordinary reader uses memory sample planes"),
        }
    }
}

impl Component {
    fn stride(&self) -> usize {
        self.blocks_across * self.block
    }

    fn samples(&self) -> usize {
        self.blocks_across * self.blocks_down * self.block * self.block
    }

    fn block_start(&self, x: usize, y: usize) -> usize {
        (y * self.stride() + x) * self.block
    }
}

/// One scan's header: which components, with which tables, and which part
/// of each block's coefficients.
struct Scan {
    components: Vec<(usize, usize, usize)>,
    start: usize,
    end: usize,
    high: u32,
    low: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Colours {
    Grey,
    YCbCr,
    Rgb,
    Cmyk,
    Ycck,
}

impl Decoder<'_> {
    fn read(&mut self) -> Result<(), Unreadable> {
        let mut at = 2;
        loop {
            let Some(marker) = next_marker(self.bytes, &mut at) else {
                // A file that stops after a whole scan is a picture whose
                // closing marker went missing; one that stops before any
                // scan is a picture that never arrived.
                return if self.scans > 0 {
                    Ok(())
                } else {
                    Err(Unreadable::Truncated)
                };
            };
            if marker == 0xd9 {
                return if self.scans > 0 {
                    Ok(())
                } else {
                    Err(Unreadable::Truncated)
                };
            }
            if !has_length(marker) {
                continue;
            }
            let body = segment(self.bytes, &mut at)?;
            match marker {
                0xc0..=0xc2 => self.read_frame(marker == 0xc2, body)?,
                0xc3 | 0xc5..=0xc7 => {
                    return Err(Unreadable::Unsupported(
                        "lossless or hierarchical JPEG".to_owned(),
                    ))
                }
                0xc9..=0xcf => {
                    return Err(Unreadable::Unsupported("arithmetic-coded JPEG".to_owned()))
                }
                0xc4 => self.read_huffman_tables(body)?,
                0xdb => self.read_quantizers(body)?,
                0xdd => {
                    let interval = body.get(..2).ok_or(Unreadable::Truncated)?;
                    self.restart_interval =
                        usize::from(u16::from_be_bytes([interval[0], interval[1]]));
                }
                0xe0 if body.starts_with(b"JFIF\0") => self.jfif = true,
                0xee if body.starts_with(b"Adobe") && body.len() >= 12 => {
                    self.adobe = Some(body[11]);
                }
                0xda => {
                    let scan = self.read_scan(body)?;
                    at = self.decode_scan(&scan, at)?;
                }
                _ => {}
            }
        }
    }

    fn read_frame(&mut self, progressive: bool, body: &[u8]) -> Result<(), Unreadable> {
        if self.frame.is_some() {
            return Err(Unreadable::Damaged(
                "it states the picture's size twice".to_owned(),
            ));
        }
        let header = body.get(..6).ok_or(Unreadable::Truncated)?;
        if header[0] != 8 {
            return Err(Unreadable::Unsupported(format!(
                "{}-bit samples",
                header[0]
            )));
        }
        let height = u32::from(u16::from_be_bytes([header[1], header[2]]));
        let width = u32::from(u16::from_be_bytes([header[3], header[4]]));
        if height == 0 {
            return Err(Unreadable::Unsupported(
                "a height stated only after the picture".to_owned(),
            ));
        }
        check(width, height, self.limits)?;
        let count = usize::from(header[5]);
        if !matches!(count, 1 | 3 | 4) {
            return Err(Unreadable::Unsupported(format!(
                "{count} colour components"
            )));
        }
        let listed = body.get(6..6 + count * 3).ok_or(Unreadable::Truncated)?;
        let mut components = Vec::with_capacity(count);
        for entry in listed.as_chunks::<3>().0 {
            let (across, down) = (usize::from(entry[1] >> 4), usize::from(entry[1] & 0x0f));
            if !(1..=4).contains(&across) || !(1..=4).contains(&down) || entry[2] > 3 {
                return Err(Unreadable::Damaged(
                    "a component's sampling or table is out of range".to_owned(),
                ));
            }
            components.push(Component {
                id: entry[0],
                across,
                down,
                quantizer: usize::from(entry[2]),
                blocks_across: 0,
                blocks_down: 0,
                coded: (0, 0),
                block: 0,
                expand: (1, 1),
                width: 0,
                height: 0,
                coefficients: Samples::new(),
                plane: Samples::new(),
            });
        }
        let max_across = components.iter().map(|c| c.across).max().unwrap_or(1);
        let max_down = components.iter().map(|c| c.down).max().unwrap_or(1);
        if components
            .iter()
            .any(|c| max_across % c.across != 0 || max_down % c.down != 0)
        {
            return Err(Unreadable::Unsupported(
                "colour sampled at a ratio that is not a whole number".to_owned(),
            ));
        }
        let (width, height) = (width as usize, height as usize);
        let mcus_across = width.div_ceil(8 * max_across);
        let mcus_down = height.div_ceil(8 * max_down);
        // Give subsampled components a larger IDCT block when it avoids an extra upsample pass
        // (matches libjpeg).
        let block = self.reduction.block();
        for component in &mut components {
            let ratios = (max_across / component.across, max_down / component.down);
            let mut size = block;
            while size < 8
                && (ratios.0 * block).is_multiple_of(size * 2)
                && (ratios.1 * block).is_multiple_of(size * 2)
            {
                size *= 2;
            }
            component.block = size;
            component.expand = (ratios.0 * block / size, ratios.1 * block / size);
            component.blocks_across = mcus_across * component.across;
            component.blocks_down = mcus_down * component.down;
            component.coded = (
                (width * component.across).div_ceil(max_across * 8),
                (height * component.down).div_ceil(max_down * 8),
            );
            component.width = (width * component.across * size).div_ceil(max_across * 8);
            component.height = (height * component.down * size).div_ceil(max_down * 8);
        }
        let (width, height) = ((width * block).div_ceil(8), (height * block).div_ceil(8));
        // Reduced progressive reads still buffer full 64-coefficient blocks, so estimate with 64.
        if self.scratch.is_none() {
            let samples = components.iter().map(|component| {
                (component.blocks_across as u64 * component.blocks_down as u64).saturating_mul(64)
            });
            let (across, down) = (width as u32, height as u32);
            memory::admit(Some((across, down)), memory::jpeg(across, down, samples))?;
        }
        self.frame = Some(Frame {
            progressive,
            width,
            height,
            components,
            mcus_across,
            mcus_down,
            fancy: block > 1,
            kept: false,
        });
        Ok(())
    }

    fn read_huffman_tables(&mut self, mut body: &[u8]) -> Result<(), Unreadable> {
        while !body.is_empty() {
            let header = body.get(..17).ok_or(Unreadable::Truncated)?;
            let (class, slot) = (header[0] >> 4, usize::from(header[0] & 0x0f));
            if class > 1 || slot > 3 {
                return Err(Unreadable::Damaged(
                    "it names a Huffman table that cannot exist".to_owned(),
                ));
            }
            let counts: [u8; 16] = header[1..17].try_into().expect("sixteen");
            let total: usize = counts.iter().map(|count| usize::from(*count)).sum();
            let symbols = body.get(17..17 + total).ok_or(Unreadable::Truncated)?;
            let table = Some(Box::new(Huffman::build(&counts, symbols)?));
            if class == 0 {
                self.dc_tables[slot] = table;
            } else {
                self.ac_tables[slot] = table;
            }
            body = &body[17 + total..];
        }
        Ok(())
    }

    fn read_quantizers(&mut self, mut body: &[u8]) -> Result<(), Unreadable> {
        while !body.is_empty() {
            let (precision, slot) = (body[0] >> 4, usize::from(body[0] & 0x0f));
            if precision > 1 || slot > 3 {
                return Err(Unreadable::Damaged(
                    "it names a quantization table that cannot exist".to_owned(),
                ));
            }
            let size = if precision == 0 { 64 } else { 128 };
            let values = body.get(1..1 + size).ok_or(Unreadable::Truncated)?;
            let mut table = [0u16; 64];
            for (index, entry) in table.iter_mut().enumerate() {
                *entry = if precision == 0 {
                    u16::from(values[index])
                } else {
                    u16::from_be_bytes([values[index * 2], values[index * 2 + 1]])
                };
            }
            self.quantizers[slot] = Some(table);
            body = &body[1 + size..];
        }
        Ok(())
    }

    fn read_scan(&mut self, body: &[u8]) -> Result<Scan, Unreadable> {
        let frame = self.frame.as_ref().ok_or_else(|| {
            Unreadable::Damaged("its picture data comes before its size".to_owned())
        })?;
        self.scans += 1;
        if self.scans > MAX_SCANS {
            return Err(Unreadable::Damaged(
                "it is written in more scans than any picture needs".to_owned(),
            ));
        }
        let count = usize::from(*body.first().ok_or(Unreadable::Truncated)?);
        if count == 0 || count > frame.components.len() {
            return Err(Unreadable::Damaged(format!(
                "a scan names {count} components"
            )));
        }
        let listed = body.get(1..1 + count * 2).ok_or(Unreadable::Truncated)?;
        let mut components = Vec::with_capacity(count);
        for entry in listed.as_chunks::<2>().0 {
            let index = frame
                .components
                .iter()
                .position(|component| component.id == entry[0])
                .ok_or_else(|| {
                    Unreadable::Damaged("a scan names a component the picture lacks".to_owned())
                })?;
            let (dc, ac) = (usize::from(entry[1] >> 4), usize::from(entry[1] & 0x0f));
            if dc > 3 || ac > 3 {
                return Err(Unreadable::Damaged(
                    "a scan names a Huffman table that cannot exist".to_owned(),
                ));
            }
            components.push((index, dc, ac));
        }
        let spectral = body
            .get(1 + count * 2..4 + count * 2)
            .ok_or(Unreadable::Truncated)?;
        let scan = Scan {
            components,
            start: usize::from(spectral[0]),
            end: usize::from(spectral[1]),
            high: u32::from(spectral[2] >> 4),
            low: u32::from(spectral[2] & 0x0f),
        };
        if frame.progressive {
            let dc = scan.start == 0;
            if (dc && scan.end != 0)
                || (!dc && (scan.end < scan.start || scan.end > 63 || count != 1))
                || scan.low > 13
                || scan.high > 13
            {
                return Err(Unreadable::Damaged(
                    "a progressive scan names an impossible part of its blocks".to_owned(),
                ));
            }
        }
        // Fall back to standard Huffman tables when omitted (e.g. Motion-JPEG).
        for &(_, dc, ac) in &scan.components {
            if self.dc_tables[dc].is_none() {
                self.dc_tables[dc] = Some(Box::new(if dc == 0 {
                    Huffman::build(&DC_LUMA_COUNTS, &DC_LUMA_SYMBOLS)?
                } else {
                    Huffman::build(&DC_CHROMA_COUNTS, &DC_CHROMA_SYMBOLS)?
                }));
            }
            if self.ac_tables[ac].is_none() {
                self.ac_tables[ac] = Some(Box::new(if ac == 0 {
                    Huffman::build(&AC_LUMA_COUNTS, &AC_LUMA_SYMBOLS)?
                } else {
                    Huffman::build(&AC_CHROMA_COUNTS, &AC_CHROMA_SYMBOLS)?
                }));
            }
        }
        Ok(scan)
    }

    fn decode_scan(&mut self, scan: &Scan, at: usize) -> Result<usize, Unreadable> {
        let end = entropy_end(self.bytes, at);
        let quantizers = self.quantizers;
        let restart_interval = self.restart_interval;
        let frame = self.frame.as_mut().expect("a scan follows its frame");
        let progressive = frame.progressive;
        if self.scans == 1 {
            frame.kept = frame.progressive || scan.components.len() < frame.components.len();
            for component in &mut frame.components {
                if frame.kept {
                    let coefficients = component.blocks_across * component.blocks_down * 64;
                    component
                        .coefficients
                        .allocate(coefficients, self.scratch.as_ref())?;
                } else {
                    let samples = component.samples();
                    component.plane.allocate(samples, self.scratch.as_ref())?;
                }
            }
        }
        if !frame.kept {
            for &(index, _, _) in &scan.components {
                if quantizers[frame.components[index].quantizer].is_none() {
                    return Err(Unreadable::Damaged(
                        "a component names a quantization table it never states".to_owned(),
                    ));
                }
            }
        }
        let tables: Vec<(Option<&Huffman>, Option<&Huffman>)> = scan
            .components
            .iter()
            .map(|&(_, dc, ac)| (self.dc_tables[dc].as_deref(), self.ac_tables[ac].as_deref()))
            .collect();
        let mut bits = Bits::new(&self.bytes[at..end]);
        let mut predictors = [0i32; 4];
        let mut eob_run = 0u32;
        let single = scan.components.len() == 1;
        let (units_across, units_down) = if single {
            frame.components[scan.components[0].0].coded
        } else {
            (frame.mcus_across, frame.mcus_down)
        };
        for unit in 0..units_across * units_down {
            if restart_interval > 0 && unit > 0 && unit % restart_interval == 0 {
                bits.restart();
                predictors = [0; 4];
                eob_run = 0;
            }
            let (unit_x, unit_y) = (unit % units_across, unit / units_across);
            for (slot, &(index, _, _)) in scan.components.iter().enumerate() {
                let component = &mut frame.components[index];
                let (blocks_x, blocks_y) = if single {
                    (1, 1)
                } else {
                    (component.across, component.down)
                };
                for block_y in 0..blocks_y {
                    for block_x in 0..blocks_x {
                        let (x, y) = if single {
                            (unit_x, unit_y)
                        } else {
                            (
                                unit_x * component.across + block_x,
                                unit_y * component.down + block_y,
                            )
                        };
                        let (dc, ac) = tables[slot];
                        if frame.kept {
                            let at = (y * component.blocks_across + x) * 64;
                            component.coefficients.update_block(at, |coefficients| {
                                if !progressive {
                                    sequential_block(
                                        &mut bits,
                                        dc,
                                        ac,
                                        &mut predictors[slot],
                                        coefficients,
                                    )?;
                                } else if scan.start == 0 && scan.high == 0 {
                                    let difference = dc_difference(&mut bits, dc)?;
                                    predictors[slot] = predictors[slot].wrapping_add(difference);
                                    coefficients[0] =
                                        predictors[slot].wrapping_shl(scan.low) as i16;
                                } else if scan.start == 0 {
                                    if bits.bit() {
                                        coefficients[0] |= 1 << scan.low;
                                    }
                                } else if scan.high == 0 {
                                    first_ac(&mut bits, ac, scan, &mut eob_run, coefficients)?;
                                } else {
                                    refine_ac(&mut bits, ac, scan, &mut eob_run, coefficients)?;
                                }
                                Ok(())
                            })?;
                        } else {
                            let mut block = [0i16; 64];
                            sequential_block(&mut bits, dc, ac, &mut predictors[slot], &mut block)?;
                            let quantizer = quantizers[component.quantizer].expect("checked above");
                            let (at, stride) = (component.block_start(x, y), component.stride());
                            let size = component.block;
                            component
                                .plane
                                .transform(at, stride, size, &block, &quantizer)?;
                        }
                    }
                }
            }
        }
        if bits.ran_out() && end == self.bytes.len() {
            return Err(Unreadable::Truncated);
        }
        Ok(end)
    }

    fn picture(mut self) -> Result<Picture, Unreadable> {
        let colours = self.colours();
        self.reconstruct()?;
        let frame = self.frame.take().ok_or(Unreadable::Truncated)?;
        let (width, height) = (frame.width, frame.height);
        let mut pixels = canvas(width as u32, height as u32, 0)?;
        let mut rows: Vec<Vec<u8>> = vec![Vec::new(); frame.components.len()];
        let mut sums = Vec::new();
        for y in 0..height {
            for (component, row) in frame.components.iter().zip(rows.iter_mut()) {
                upsampled_row(&frame, component, y, &mut sums, row);
            }
            let out = &mut pixels[y * width..(y + 1) * width];
            convert_row(colours, &rows, out);
        }
        finished(width as u32, height as u32, pixels)
    }

    /// Progressive and component-at-a-time pictures need one complete
    /// coefficient read and sample write after their scans. This is additional
    /// scratch traffic beyond the final raster's writes and sampling reads.
    fn reconstruct(&mut self) -> Result<(), Unreadable> {
        let frame = self.frame.as_mut().ok_or(Unreadable::Truncated)?;
        if frame.kept {
            for component in &mut frame.components {
                let quantizer = self.quantizers[component.quantizer].ok_or_else(|| {
                    Unreadable::Damaged(
                        "a component names a quantization table it never states".to_owned(),
                    )
                })?;
                let samples = component.samples();
                component.plane.allocate(samples, self.scratch.as_ref())?;
                let (stride, size) = (component.stride(), component.block);
                for index in 0..component.coefficients.len() / 64 {
                    let (x, y) = (
                        index % component.blocks_across,
                        index / component.blocks_across,
                    );
                    let mut block = [0; 64];
                    component.coefficients.read(index * 64, &mut block)?;
                    let at = component.block_start(x, y);
                    component
                        .plane
                        .transform(at, stride, size, &block, &quantizer)?;
                }
                component.coefficients = Samples::new();
            }
        }
        Ok(())
    }

    fn indexed_picture(mut self, scratch: &Scratch) -> Result<Raster, Unreadable> {
        let colours = self.colours();
        self.reconstruct()?;
        let frame = self.frame.take().ok_or(Unreadable::Truncated)?;
        let raster = Raster::new(frame.width as u32, frame.height as u32, 0, scratch)?;
        // Fixed spans, including the upsampling neighbours, bound temporary
        // memory independently of either source dimension.
        let mut rows = [[0u8; INDEXED_SPAN]; 4];
        let mut pixels = [0u32; INDEXED_SPAN];
        for y in 0..frame.height {
            for x in (0..frame.width).step_by(INDEXED_SPAN) {
                let count = INDEXED_SPAN.min(frame.width - x);
                for (component, row) in frame.components.iter().zip(&mut rows) {
                    upsampled_span(&frame, component, x, y, &mut row[..count])?;
                }
                for (index, pixel) in pixels[..count].iter_mut().enumerate() {
                    *pixel = convert_pixel(colours, |component| rows[component][index]);
                }
                raster.write_span(y as u32, x as u32, &pixels[..count])?;
            }
        }
        Ok(raster)
    }

    fn colours(&self) -> Colours {
        let Some(frame) = &self.frame else {
            return Colours::Grey;
        };
        match frame.components.len() {
            1 => Colours::Grey,
            3 => {
                let named_rgb = frame
                    .components
                    .iter()
                    .map(|component| component.id)
                    .eq(*b"RGB");
                match self.adobe {
                    Some(0) => Colours::Rgb,
                    Some(_) => Colours::YCbCr,
                    None if named_rgb && !self.jfif => Colours::Rgb,
                    None => Colours::YCbCr,
                }
            }
            _ if self.adobe == Some(2) => Colours::Ycck,
            _ => Colours::Cmyk,
        }
    }
}

fn reserve<T: Default + Clone>(store: &mut Vec<T>, count: usize) -> Result<(), Unreadable> {
    store.clear();
    memory::reserve(store, count, None)?;
    store.resize(count, T::default());
    Ok(())
}

/// The next marker at or after `at`, stepping over anything that is not one
/// and the fill bytes before one; `at` is left after it.
fn next_marker(bytes: &[u8], at: &mut usize) -> Option<u8> {
    loop {
        while *bytes.get(*at)? != 0xff {
            *at += 1;
        }
        while *bytes.get(*at)? == 0xff {
            *at += 1;
        }
        let marker = bytes[*at];
        *at += 1;
        if marker != 0 {
            return Some(marker);
        }
    }
}

const fn has_length(marker: u8) -> bool {
    !matches!(marker, 0x01 | 0xd0..=0xd9)
}

const fn is_frame(marker: u8) -> bool {
    matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc)
}

fn segment<'a>(bytes: &'a [u8], at: &mut usize) -> Result<&'a [u8], Unreadable> {
    let length = bytes.get(*at..*at + 2).ok_or(Unreadable::Truncated)?;
    let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
    if length < 2 {
        return Err(Unreadable::Damaged(
            "a segment states a length shorter than its own".to_owned(),
        ));
    }
    let body = bytes
        .get(*at + 2..*at + length)
        .ok_or(Unreadable::Truncated)?;
    *at += length;
    Ok(body)
}

/// Where the entropy-coded data starting at `at` ends: at the first marker
/// that is neither a stuffed byte nor a restart, or at the end of the file.
fn entropy_end(bytes: &[u8], at: usize) -> usize {
    let mut index = at;
    while index + 1 < bytes.len() {
        if bytes[index] == 0xff {
            let next = bytes[index + 1];
            if next != 0 && !(0xd0..=0xd7).contains(&next) {
                return index;
            }
            index += 2;
        } else {
            index += 1;
        }
    }
    bytes.len()
}

/// One Huffman table as a decoder uses it: the symbol of every code of nine
/// bits or fewer looked up at once, and the standard's own procedure for the
/// longer ones.
struct Huffman {
    /// For each nine-bit prefix, the length of the code it starts with in
    /// the high byte and its symbol in the low one, or zero for a longer code.
    fast: [u16; 512],
    /// The largest code of each length, or -1 for a length with none.
    largest: [i32; 17],
    /// Where each length's symbols start, less that length's first code.
    offset: [i32; 17],
    symbols: [u8; 256],
}

impl Huffman {
    fn build(counts: &[u8; 16], symbols: &[u8]) -> Result<Self, Unreadable> {
        let mut table = Self {
            fast: [0; 512],
            largest: [-1; 17],
            offset: [0; 17],
            symbols: [0; 256],
        };
        let total: usize = counts.iter().map(|count| usize::from(*count)).sum();
        if total > 256 || symbols.len() < total {
            return Err(Unreadable::Damaged(
                "a Huffman table states more symbols than it holds".to_owned(),
            ));
        }
        table.symbols[..total].copy_from_slice(&symbols[..total]);
        let mut code = 0u32;
        let mut index = 0usize;
        for length in 1..=16usize {
            let count = u32::from(counts[length - 1]);
            if code + count > 1 << length {
                return Err(Unreadable::Damaged(
                    "a Huffman table has more codes than its lengths allow".to_owned(),
                ));
            }
            if count > 0 {
                table.offset[length] = index as i32 - code as i32;
                table.largest[length] = (code + count - 1) as i32;
            }
            for _ in 0..count {
                if length <= 9 {
                    let shift = 9 - length;
                    let first = (code as usize) << shift;
                    let entry = ((length as u16) << 8) | u16::from(symbols[index]);
                    table.fast[first..first + (1 << shift)].fill(entry);
                }
                code += 1;
                index += 1;
            }
            code <<= 1;
        }
        Ok(table)
    }
}

/// The bits of one scan's entropy-coded data, with the two things that make
/// it not a plain stream of bits: a `0xff` byte is written as `0xff 0x00`,
/// and a restart marker ends a run of it.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    /// Unread bits, from the most significant end.
    buffer: u64,
    count: u32,
    /// Zero bits supplied past the end of the data or a marker, so that a
    /// stream that stopped short can be told from one that did not.
    padding: u32,
    stopped: bool,
    starved: bool,
}

impl<'a> Bits<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            at: 0,
            buffer: 0,
            count: 0,
            padding: 0,
            stopped: false,
            starved: false,
        }
    }

    fn fill(&mut self) {
        while self.count <= 56 {
            let byte = self.next_byte();
            self.buffer |= u64::from(byte) << (56 - self.count);
            self.count += 8;
        }
    }

    fn next_byte(&mut self) -> u8 {
        if !self.stopped {
            match (self.data.get(self.at), self.data.get(self.at + 1)) {
                (Some(&0xff), Some(&0)) => {
                    self.at += 2;
                    return 0xff;
                }
                (Some(&byte), _) if byte != 0xff => {
                    self.at += 1;
                    return byte;
                }
                _ => self.stopped = true,
            }
        }
        self.padding += 8;
        0
    }

    fn consume(&mut self, count: u32) {
        if count > self.count.saturating_sub(self.padding) {
            self.starved = true;
        }
        self.buffer <<= count;
        self.count -= count;
        self.padding = self.padding.min(self.count);
    }

    /// `count` bits, sixteen at most, as a number.
    fn bits(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        self.fill();
        let value = (self.buffer >> (64 - count)) as u32;
        self.consume(count);
        value
    }

    fn bit(&mut self) -> bool {
        self.bits(1) == 1
    }

    fn symbol(&mut self, table: &Huffman) -> Result<u8, Unreadable> {
        self.fill();
        let entry = table.fast[(self.buffer >> 55) as usize];
        if entry != 0 {
            self.consume(u32::from(entry >> 8));
            return Ok(entry as u8);
        }
        let prefix = (self.buffer >> 48) as i32;
        for length in 10..=16 {
            let code = prefix >> (16 - length);
            if code <= table.largest[length] {
                self.consume(length as u32);
                let index = (table.offset[length] + code) as usize;
                return table.symbols.get(index).copied().ok_or_else(|| {
                    Unreadable::Damaged("its picture data uses a code no table defines".to_owned())
                });
            }
        }
        Err(Unreadable::Damaged(
            "its picture data uses a code no table defines".to_owned(),
        ))
    }

    /// Steps over the restart marker that ends one run of the data, wherever
    /// it really is, and starts reading afresh after it.
    fn restart(&mut self) {
        self.buffer = 0;
        self.count = 0;
        self.padding = 0;
        let mut index = self.at;
        while index + 1 < self.data.len() {
            if self.data[index] == 0xff && (0xd0..=0xd7).contains(&self.data[index + 1]) {
                self.at = index + 2;
                self.stopped = false;
                return;
            }
            index += 1;
        }
        self.at = self.data.len();
        self.stopped = true;
    }

    const fn ran_out(&self) -> bool {
        self.starved
    }
}

/// A difference of `size` bits as the signed number it stands for.
const fn extend(value: u32, size: u32) -> i32 {
    if size == 0 {
        0
    } else if value < (1 << (size - 1)) {
        value as i32 - (1 << size) + 1
    } else {
        value as i32
    }
}

fn table(table: Option<&Huffman>) -> Result<&Huffman, Unreadable> {
    table.ok_or_else(|| {
        Unreadable::Damaged("a scan uses a Huffman table it never states".to_owned())
    })
}

fn dc_difference(bits: &mut Bits, dc: Option<&Huffman>) -> Result<i32, Unreadable> {
    let size = u32::from(bits.symbol(table(dc)?)?);
    if size > 16 {
        return Err(Unreadable::Damaged(
            "a coefficient is longer than any can be".to_owned(),
        ));
    }
    Ok(extend(bits.bits(size), size))
}

fn sequential_block(
    bits: &mut Bits,
    dc: Option<&Huffman>,
    ac: Option<&Huffman>,
    predictor: &mut i32,
    block: &mut [i16],
) -> Result<(), Unreadable> {
    *predictor = predictor.wrapping_add(dc_difference(bits, dc)?);
    block[0] = (*predictor).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let ac = table(ac)?;
    let mut index = 1;
    while index < 64 {
        let symbol = bits.symbol(ac)?;
        let (run, size) = (usize::from(symbol >> 4), u32::from(symbol & 0x0f));
        if size == 0 {
            if run != 15 {
                break;
            }
            index += 16;
            continue;
        }
        index += run;
        let value = extend(bits.bits(size), size);
        if let Some(&position) = ZIGZAG.get(index) {
            block[position] = value as i16;
        }
        index += 1;
    }
    Ok(())
}

/// The first pass over a band of one block's AC coefficients in a
/// progressive scan, with the runs of empty blocks the format sends as one
/// symbol.
fn first_ac(
    bits: &mut Bits,
    ac: Option<&Huffman>,
    scan: &Scan,
    eob_run: &mut u32,
    block: &mut [i16],
) -> Result<(), Unreadable> {
    if *eob_run > 0 {
        *eob_run -= 1;
        return Ok(());
    }
    let ac = table(ac)?;
    let mut index = scan.start;
    while index <= scan.end {
        let symbol = bits.symbol(ac)?;
        let (run, size) = (u32::from(symbol >> 4), u32::from(symbol & 0x0f));
        if size == 0 {
            if run == 15 {
                index += 16;
                continue;
            }
            *eob_run = (1 << run) + bits.bits(run) - 1;
            break;
        }
        index += run as usize;
        let value = extend(bits.bits(size), size).wrapping_shl(scan.low);
        if index <= scan.end {
            block[ZIGZAG[index]] = value as i16;
        }
        index += 1;
    }
    Ok(())
}

/// A later pass over a band of one block's AC coefficients: one more bit of
/// every coefficient already known, and the coefficients that become known
/// at this precision.
fn refine_ac(
    bits: &mut Bits,
    ac: Option<&Huffman>,
    scan: &Scan,
    eob_run: &mut u32,
    block: &mut [i16],
) -> Result<(), Unreadable> {
    let plus = (1i32 << scan.low) as i16;
    let minus = (-1i32 << scan.low) as i16;
    let refine = |bits: &mut Bits, coefficient: &mut i16| {
        if bits.bit() && *coefficient & plus == 0 {
            *coefficient = coefficient.wrapping_add(if *coefficient >= 0 { plus } else { minus });
        }
    };
    let mut index = scan.start;
    if *eob_run == 0 {
        let ac = table(ac)?;
        while index <= scan.end {
            let symbol = bits.symbol(ac)?;
            let (mut run, size) = (u32::from(symbol >> 4), symbol & 0x0f);
            let mut value = 0i16;
            if size != 0 {
                value = if bits.bit() { plus } else { minus };
            } else if run != 15 {
                *eob_run = (1 << run) + bits.bits(run);
                break;
            }
            // Step over the coefficients already known, refining each, and
            // over `run` still-empty ones, to where the new one goes.
            while index <= scan.end {
                let coefficient = &mut block[ZIGZAG[index]];
                if *coefficient != 0 {
                    refine(bits, coefficient);
                } else {
                    if run == 0 {
                        break;
                    }
                    run -= 1;
                }
                index += 1;
            }
            if value != 0 && index <= scan.end {
                block[ZIGZAG[index]] = value;
            }
            index += 1;
        }
    }
    if *eob_run > 0 {
        while index <= scan.end {
            let coefficient = &mut block[ZIGZAG[index]];
            if *coefficient != 0 {
                refine(bits, coefficient);
            }
            index += 1;
        }
        *eob_run -= 1;
    }
    Ok(())
}

/// Uses i64 to prevent overflow on corrupt streams while matching libjpeg's 32-bit results.
fn inverse_transform(
    block: &[i16; 64],
    quantizer: &[u16; 64],
    plane: &mut [u8],
    stride: usize,
    size: usize,
) {
    let mut coefficients = [0i64; 64];
    for (index, position) in ZIGZAG.iter().enumerate() {
        coefficients[*position] = i64::from(block[*position]) * i64::from(quantizer[index]);
    }
    match size {
        8 => transform_8x8(&coefficients, plane, stride),
        4 => transform_4x4(&coefficients, plane, stride),
        2 => transform_2x2(&coefficients, plane, stride),
        _ => plane[0] = sample(descale(coefficients[0], 3)),
    }
}

const CONST_BITS: u32 = 13;
const PASS1_BITS: u32 = 2;

/// Divides by a power of two, rounding half up, as libjpeg's `DESCALE` does.
const fn descale(value: i64, shift: u32) -> i64 {
    (value + (1 << (shift - 1))) >> shift
}

/// A transform's output, which is centred on zero, as a sample.
fn sample(value: i64) -> u8 {
    (value + 128).clamp(0, 255) as u8
}

/// libjpeg's accurate integer transform: two one-dimensional passes, columns
/// then rows, in fixed point with thirteen fractional bits.
fn transform_8x8(coefficients: &[i64; 64], plane: &mut [u8], stride: usize) {
    const FIX_0_298631336: i64 = 2446;
    const FIX_0_390180644: i64 = 3196;
    const FIX_0_541196100: i64 = 4433;
    const FIX_1_175875602: i64 = 9633;
    const FIX_1_501321110: i64 = 12299;
    const FIX_1_961570560: i64 = 16069;
    const FIX_2_053119869: i64 = 16819;
    const FIX_3_072711026: i64 = 25172;

    let pass = |input: [i64; 8]| -> [i64; 8] {
        let z2 = input[2];
        let z3 = input[6];
        let z1 = (z2 + z3) * FIX_0_541196100;
        let tmp2 = z1 + z3 * -FIX_1_847759065;
        let tmp3 = z1 + z2 * FIX_0_765366865;
        let tmp0 = (input[0] + input[4]) << CONST_BITS;
        let tmp1 = (input[0] - input[4]) << CONST_BITS;
        let (tmp10, tmp13, tmp11, tmp12) = (tmp0 + tmp3, tmp0 - tmp3, tmp1 + tmp2, tmp1 - tmp2);

        let (mut tmp0, mut tmp1, mut tmp2, mut tmp3) = (input[7], input[5], input[3], input[1]);
        let z1 = tmp0 + tmp3;
        let z2 = tmp1 + tmp2;
        let z3 = tmp0 + tmp2;
        let z4 = tmp1 + tmp3;
        let z5 = (z3 + z4) * FIX_1_175875602;
        tmp0 *= FIX_0_298631336;
        tmp1 *= FIX_2_053119869;
        tmp2 *= FIX_3_072711026;
        tmp3 *= FIX_1_501321110;
        let z1 = z1 * -FIX_0_899976223;
        let z2 = z2 * -FIX_2_562915447;
        let z3 = z3 * -FIX_1_961570560 + z5;
        let z4 = z4 * -FIX_0_390180644 + z5;
        tmp0 += z1 + z3;
        tmp1 += z2 + z4;
        tmp2 += z2 + z3;
        tmp3 += z1 + z4;
        [
            tmp10 + tmp3,
            tmp11 + tmp2,
            tmp12 + tmp1,
            tmp13 + tmp0,
            tmp13 - tmp0,
            tmp12 - tmp1,
            tmp11 - tmp2,
            tmp10 - tmp3,
        ]
    };

    let mut work = [0i64; 64];
    for column in 0..8 {
        let input: [i64; 8] = std::array::from_fn(|row| coefficients[row * 8 + column]);
        let output = if input[1..].iter().all(|value| *value == 0) {
            // A column with only its first coefficient is flat.
            [input[0] << PASS1_BITS; 8]
        } else {
            pass(input).map(|value| descale(value, CONST_BITS - PASS1_BITS))
        };
        for (row, value) in output.into_iter().enumerate() {
            work[row * 8 + column] = value;
        }
    }
    for row in 0..8 {
        let input: [i64; 8] = work[row * 8..row * 8 + 8].try_into().expect("eight");
        let output = if input[1..].iter().all(|value| *value == 0) {
            [descale(input[0], PASS1_BITS + 3); 8]
        } else {
            pass(input).map(|value| descale(value, CONST_BITS + PASS1_BITS + 3))
        };
        let samples = &mut plane[row * stride..row * stride + 8];
        for (into, value) in samples.iter_mut().zip(output) {
            *into = sample(value);
        }
    }
}

const FIX_0_211164243: i64 = 1730;
const FIX_0_509795579: i64 = 4176;
const FIX_0_601344887: i64 = 4926;
const FIX_0_720959822: i64 = 5906;
const FIX_0_765366865: i64 = 6270;
const FIX_0_850430095: i64 = 6967;
const FIX_0_899976223: i64 = 7373;
const FIX_1_061594337: i64 = 8697;
const FIX_1_272758580: i64 = 10426;
const FIX_1_451774981: i64 = 11893;
const FIX_1_847759065: i64 = 15137;
const FIX_2_172734803: i64 = 17799;
const FIX_2_562915447: i64 = 20995;
const FIX_3_624509785: i64 = 29692;

/// libjpeg's `jpeg_idct_4x4` reduced transform: keeps the even part's first two outputs and folds
/// the odd part onto them, leaving the 4th row and column unused.
fn transform_4x4(coefficients: &[i64; 64], plane: &mut [u8], stride: usize) {
    // Answers the four outputs of one pass over eight values, each still
    // scaled up by `CONST_BITS + 1` bits.
    let pass = |input: [i64; 8]| -> [i64; 4] {
        let tmp0 = input[0] << (CONST_BITS + 1);
        let tmp2 = input[2] * FIX_1_847759065 + input[6] * -FIX_0_765366865;
        let (tmp10, tmp12) = (tmp0 + tmp2, tmp0 - tmp2);
        let (z1, z2, z3, z4) = (input[7], input[5], input[3], input[1]);
        let tmp0 = z1 * -FIX_0_211164243
            + z2 * FIX_1_451774981
            + z3 * -FIX_2_172734803
            + z4 * FIX_1_061594337;
        let tmp2 = z1 * -FIX_0_509795579
            + z2 * -FIX_0_601344887
            + z3 * FIX_0_899976223
            + z4 * FIX_2_562915447;
        [tmp10 + tmp2, tmp12 + tmp0, tmp12 - tmp0, tmp10 - tmp2]
    };
    let flat = |input: &[i64; 8]| [1, 2, 3, 5, 6, 7].iter().all(|&at| input[at] == 0);
    let mut work = [0i64; 32];
    for column in [0, 1, 2, 3, 5, 6, 7] {
        let input: [i64; 8] = std::array::from_fn(|row| coefficients[row * 8 + column]);
        let output = if flat(&input) {
            [input[0] << PASS1_BITS; 4]
        } else {
            pass(input).map(|value| descale(value, CONST_BITS - PASS1_BITS + 1))
        };
        for (row, value) in output.into_iter().enumerate() {
            work[row * 8 + column] = value;
        }
    }
    for row in 0..4 {
        let input: [i64; 8] = work[row * 8..row * 8 + 8].try_into().expect("eight");
        let output = if flat(&input) {
            [descale(input[0], PASS1_BITS + 3); 4]
        } else {
            pass(input).map(|value| descale(value, CONST_BITS + PASS1_BITS + 3 + 1))
        };
        for (into, value) in plane[row * stride..row * stride + 4].iter_mut().zip(output) {
            *into = sample(value);
        }
    }
}

/// libjpeg's reduced transform to two by two samples (`jpeg_idct_2x2`),
/// which reads only the first row and column's even coefficient and its odd
/// ones.
fn transform_2x2(coefficients: &[i64; 64], plane: &mut [u8], stride: usize) {
    let odd = |input: &[i64; 8]| {
        input[7] * -FIX_0_720959822
            + input[5] * FIX_0_850430095
            + input[3] * -FIX_1_272758580
            + input[1] * FIX_3_624509785
    };
    let flat = |input: &[i64; 8]| (1..8).step_by(2).all(|at| input[at] == 0);
    let mut work = [0i64; 16];
    for column in [0, 1, 3, 5, 7] {
        let input: [i64; 8] = std::array::from_fn(|row| coefficients[row * 8 + column]);
        let output = if flat(&input) {
            [input[0] << PASS1_BITS; 2]
        } else {
            let (even, odd) = (input[0] << (CONST_BITS + 2), odd(&input));
            [even + odd, even - odd].map(|value| descale(value, CONST_BITS - PASS1_BITS + 2))
        };
        for (row, value) in output.into_iter().enumerate() {
            work[row * 8 + column] = value;
        }
    }
    for row in 0..2 {
        let input: [i64; 8] = work[row * 8..row * 8 + 8].try_into().expect("eight");
        let output = if flat(&input) {
            [descale(input[0], PASS1_BITS + 3); 2]
        } else {
            let (even, odd) = (input[0] << (CONST_BITS + 2), odd(&input));
            [even + odd, even - odd].map(|value| descale(value, CONST_BITS + PASS1_BITS + 3 + 2))
        };
        for (into, value) in plane[row * stride..row * stride + 2].iter_mut().zip(output) {
            *into = sample(value);
        }
    }
}

/// Produces one full-size component row using libjpeg's 3:1/1:3 upsampling with repeated edges (or
/// pure repetition when a 2x-subsampled component is 1 or 2 samples wide).
fn upsampled_row(
    frame: &Frame,
    component: &Component,
    y: usize,
    sums: &mut Vec<u16>,
    out: &mut Vec<u8>,
) {
    let (ratio_x, ratio_y) = component.expand;
    let width = component.width;
    let stride = component.stride();
    let row = |index: usize| &component.plane.memory()[index * stride..index * stride + width];
    out.clear();
    let spread_across = frame.fancy && ratio_x == 2 && width > 2;
    if frame.fancy && ratio_y == 2 && (ratio_x == 1 || spread_across) {
        let index = y / 2;
        let near = if y.is_multiple_of(2) {
            index.saturating_sub(1)
        } else {
            (index + 1).min(component.height - 1)
        };
        sums.clear();
        sums.extend(
            row(index)
                .iter()
                .zip(row(near))
                .map(|(this, near)| u16::from(*this) * 3 + u16::from(*near)),
        );
        if ratio_x == 1 {
            let bias = if y.is_multiple_of(2) { 1 } else { 2 };
            out.extend(sums.iter().map(|sum| ((sum + bias) >> 2) as u8));
        } else {
            doubled(sums, 4, (8, 7), (8, 7), out);
        }
    } else if ratio_y == 1 && spread_across {
        sums.clear();
        sums.extend(row(y).iter().map(|sample| u16::from(*sample)));
        doubled(sums, 2, (1, 2), (0, 0), out);
    } else if ratio_x == 1 && ratio_y == 1 {
        out.extend_from_slice(row(y));
    } else {
        let source = row((y / ratio_y).min(component.height - 1));
        out.extend((0..frame.width).map(|x| source[(x / ratio_x).min(width - 1)]));
    }
}

/// Include both interpolation neighbours in source span so rounding never varies at span
/// boundaries.
fn upsampled_span(
    frame: &Frame,
    component: &Component,
    x: usize,
    y: usize,
    out: &mut [u8],
) -> Result<(), Unreadable> {
    debug_assert!(!out.is_empty() && out.len() <= INDEXED_SPAN);
    let (ratio_x, ratio_y) = component.expand;
    let width = component.width;
    let spread_across = frame.fancy && ratio_x == 2 && width > 2;
    let spread_down = frame.fancy && ratio_y == 2 && (ratio_x == 1 || spread_across);
    let doubled_across = spread_across && (spread_down || ratio_y == 1);
    let first = if doubled_across {
        (x / ratio_x).saturating_sub(1)
    } else {
        x / ratio_x
    };
    let last = ((x + out.len() - 1) / ratio_x + usize::from(doubled_across)).min(width - 1);
    let count = last - first + 1;
    let source_y = (y / ratio_y).min(component.height - 1);
    let mut this = [0u8; INDEXED_SPAN + 2];
    component
        .plane
        .read(source_y * component.stride() + first, &mut this[..count])?;
    let mut near = [0u8; INDEXED_SPAN + 2];
    if spread_down {
        let near_y = if y.is_multiple_of(2) {
            source_y.saturating_sub(1)
        } else {
            (source_y + 1).min(component.height - 1)
        };
        component
            .plane
            .read(near_y * component.stride() + first, &mut near[..count])?;
    }
    let value = |index: usize| {
        let sample = u16::from(this[index - first]);
        if spread_down {
            sample * 3 + u16::from(near[index - first])
        } else {
            sample
        }
    };
    for (offset, sample) in out.iter_mut().enumerate() {
        let full_x = x + offset;
        let index = (full_x / ratio_x).min(width - 1);
        *sample = if doubled_across {
            let (shift, inner, edge) = if spread_down {
                (4, (8, 7), (8, 7))
            } else {
                (2, (1, 2), (0, 0))
            };
            doubled_sample(
                value,
                index,
                !full_x.is_multiple_of(2),
                width - 1,
                shift,
                inner,
                edge,
            )
        } else if spread_down {
            let bias = if y.is_multiple_of(2) { 1 } else { 2 };
            ((value(index) + bias) >> 2) as u8
        } else {
            this[index - first]
        };
    }
    Ok(())
}

/// Alternates rounding bias via inner/edge (matching libjpeg) to prevent chroma drift.
fn doubled(values: &[u16], shift: u32, inner: (u16, u16), edge: (u16, u16), out: &mut Vec<u8>) {
    let last = values.len() - 1;
    for index in 0..values.len() {
        out.push(doubled_sample(
            |index| values[index],
            index,
            false,
            last,
            shift,
            inner,
            edge,
        ));
        out.push(doubled_sample(
            |index| values[index],
            index,
            true,
            last,
            shift,
            inner,
            edge,
        ));
    }
}

fn doubled_sample(
    value: impl Fn(usize) -> u16,
    index: usize,
    right: bool,
    last: usize,
    shift: u32,
    inner: (u16, u16),
    edge: (u16, u16),
) -> u8 {
    let sample = value(index);
    let sum = if right {
        if index == last {
            sample * 4 + edge.1
        } else {
            sample * 3 + value(index + 1) + inner.1
        }
    } else if index == 0 {
        sample * 4 + edge.0
    } else {
        sample * 3 + value(index - 1) + inner.0
    };
    (sum >> shift) as u8
}

/// Multiplies two eight-bit values as fractions of 255, rounded.
const fn scaled(value: u8, by: u8) -> u8 {
    let product = value as i32 * by as i32 + 128;
    ((product + (product >> 8)) >> 8) as u8
}

/// The red, green and blue libjpeg makes of one `YCbCr` sample, in its own
/// fixed point.
fn from_ycbcr(luma: u8, blue: u8, red: u8) -> (u8, u8, u8) {
    let (luma, blue, red) = (i32::from(luma), i32::from(blue) - 128, i32::from(red) - 128);
    let channel = |value: i32| value.clamp(0, 255) as u8;
    (
        channel(luma + ((91_881 * red + 32_768) >> 16)),
        channel(luma + ((-22_554 * blue - 46_802 * red + 32_768) >> 16)),
        channel(luma + ((116_130 * blue + 32_768) >> 16)),
    )
}

fn convert_row(colours: Colours, rows: &[Vec<u8>], out: &mut [u32]) {
    for (x, pixel) in out.iter_mut().enumerate() {
        *pixel = convert_pixel(colours, |component| rows[component][x]);
    }
}

fn convert_pixel(colours: Colours, sample: impl Fn(usize) -> u8) -> u32 {
    match colours {
        Colours::Grey => {
            let grey = sample(0);
            argb(grey, grey, grey, 0xff)
        }
        Colours::Rgb => argb(sample(0), sample(1), sample(2), 0xff),
        Colours::YCbCr => {
            let (red, green, blue) = from_ycbcr(sample(0), sample(1), sample(2));
            argb(red, green, blue, 0xff)
        }
        // Adobe CMYK stores inverted ink (255 = no ink), so channels scale directly by K.
        Colours::Cmyk => {
            let black = sample(3);
            argb(
                scaled(sample(0), black),
                scaled(sample(1), black),
                scaled(sample(2), black),
                0xff,
            )
        }
        Colours::Ycck => {
            let (red, green, blue) = from_ycbcr(sample(0), sample(1), sample(2));
            let black = sample(3);
            argb(
                scaled(255 - red, black),
                scaled(255 - green, black),
                scaled(255 - blue, black),
                0xff,
            )
        }
    }
}

/// The quality an export uses when nothing says otherwise: visually clean, and
/// small enough that a minute of film is a file somebody can move about.
pub const DEFAULT_QUALITY: u8 = 85;

/// From this quality up, colour keeps the picture's full resolution. Below it colour is halved in
/// each direction, which photographs hide but which smears thin red or blue marks and text.
const FULL_COLOUR_QUALITY: u8 = 90;

/// Encodes ARGB pixels over black (JPEG has no alpha) as baseline JPEG with quality 1..=100.
/// Errors if pixel count mismatches, dimensions exceed JPEG's limit, or memory is insufficient.
pub fn encode(width: u32, height: u32, argb: &[u32], quality: u8) -> Result<Vec<u8>, String> {
    encode_with_background(width, height, argb, quality, [0; 3])
}

/// Like [`encode`], over an opaque RGB matte instead of black.
pub fn encode_with_background(
    width: u32,
    height: u32,
    argb: &[u32],
    quality: u8,
    background: [u8; 3],
) -> Result<Vec<u8>, String> {
    write_with_background(width, height, argb, quality, background)
        .map_err(|unwritable| unwritable.to_string())
}

/// Like [`encode_with_background`], returning [`Unwritable::NeedsMemory`] when the memory is not
/// there. Pixels are converted one coded unit at a time, so the file being written is the only
/// thing held that grows with the picture; each growth is checked against the free memory first.
pub fn write_with_background(
    width: u32,
    height: u32,
    argb: &[u32],
    quality: u8,
    background: [u8; 3],
) -> Result<Vec<u8>, Unwritable> {
    let (Ok(across), Ok(down)) = (u16::try_from(width), u16::try_from(height)) else {
        return Err(format!("a {width} by {height} picture is larger than a JPEG can name").into());
    };
    if across == 0 || down == 0 || argb.len() != usize::from(across) * usize::from(down) {
        return Err(format!("a {width} by {height} picture is not {} pixels", argb.len()).into());
    }
    let halved = quality < FULL_COLOUR_QUALITY;
    let luma_quant = scaled_table(&LUMA_QUANT, quality);
    let chroma_quant = scaled_table(&CHROMA_QUANT, quality);

    let mut file = Vec::new();
    memory::reserve(&mut file, HEADERS_BYTES, Some((width, height)))?;
    file.extend_from_slice(&[0xff, 0xd8]);
    write_segment(&mut file, 0xdb, &quantization_segment(0, &luma_quant));
    write_segment(&mut file, 0xdb, &quantization_segment(1, &chroma_quant));
    let mut header = vec![8];
    header.extend_from_slice(&down.to_be_bytes());
    header.extend_from_slice(&across.to_be_bytes());
    header.push(3);
    // Luminance sampled twice as finely as colour in each direction, or the same, and the two
    // quantization tables written above.
    let luma_sampling = if halved { 0x22 } else { 0x11 };
    header.extend_from_slice(&[1, luma_sampling, 0, 2, 0x11, 1, 3, 0x11, 1]);
    write_segment(&mut file, 0xc0, &header);
    write_segment(
        &mut file,
        0xc4,
        &huffman_segment(0x00, &DC_LUMA_COUNTS, &DC_LUMA_SYMBOLS),
    );
    write_segment(
        &mut file,
        0xc4,
        &huffman_segment(0x10, &AC_LUMA_COUNTS, &AC_LUMA_SYMBOLS),
    );
    write_segment(
        &mut file,
        0xc4,
        &huffman_segment(0x01, &DC_CHROMA_COUNTS, &DC_CHROMA_SYMBOLS),
    );
    write_segment(
        &mut file,
        0xc4,
        &huffman_segment(0x11, &AC_CHROMA_COUNTS, &AC_CHROMA_SYMBOLS),
    );
    // The scan: three components, each naming its DC and AC table, and the
    // three spectral bytes a baseline scan always writes.
    write_segment(&mut file, 0xda, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let source = Source {
        width: usize::from(across),
        height: usize::from(down),
        argb,
        background: background.map(f32::from),
    };
    let cosines = cosine_table();
    let luma_steps = quantizer_steps(&luma_quant);
    let chroma_steps = quantizer_steps(&chroma_quant);
    let mut writer = BitWriter::new(file, Some((width, height)));
    let dc_luma = code_table(&DC_LUMA_COUNTS, &DC_LUMA_SYMBOLS);
    let ac_luma = code_table(&AC_LUMA_COUNTS, &AC_LUMA_SYMBOLS);
    let dc_chroma = code_table(&DC_CHROMA_COUNTS, &DC_CHROMA_SYMBOLS);
    let ac_chroma = code_table(&AC_CHROMA_COUNTS, &AC_CHROMA_SYMBOLS);
    let mut predictors = [0i32; 3];
    let side = if halved { 16 } else { 8 };
    let luma_blocks = if halved { 4 } else { 1 };
    for top in (0..source.height).step_by(side) {
        for left in (0..source.width).step_by(side) {
            let unit = source.unit(left, top, halved);
            writer.make_room()?;
            for block in &unit.luma[..luma_blocks] {
                write_block(
                    &mut writer,
                    &quantize(block, &cosines, &luma_steps),
                    &mut predictors[0],
                    (&dc_luma, &ac_luma),
                );
            }
            for (block, predictor) in [&unit.blue, &unit.red]
                .into_iter()
                .zip(&mut predictors[1..])
            {
                write_block(
                    &mut writer,
                    &quantize(block, &cosines, &chroma_steps),
                    predictor,
                    (&dc_chroma, &ac_chroma),
                );
            }
        }
    }
    let mut file = writer.finish();
    file.extend_from_slice(&[0xff, 0xd9]);
    Ok(file)
}

/// One quantization table scaled to a quality, exactly as the reference
/// encoder every other one copied does it.
fn scaled_table(base: &[u16; 64], quality: u8) -> [u16; 64] {
    let quality = i32::from(quality.clamp(1, 100));
    let scale = if quality < 50 {
        5_000 / quality
    } else {
        200 - quality * 2
    };
    let mut table = [0u16; 64];
    for (index, value) in base.iter().enumerate() {
        let scaled = (i32::from(*value) * scale + 50) / 100;
        table[index] = scaled.clamp(1, 255) as u16;
    }
    table
}

fn quantization_segment(index: u8, table: &[u16; 64]) -> Vec<u8> {
    let mut segment = Vec::with_capacity(65);
    segment.push(index);
    for position in ZIGZAG {
        segment.push(table[position] as u8);
    }
    segment
}

fn huffman_segment(identity: u8, counts: &[u8; 16], symbols: &[u8]) -> Vec<u8> {
    let mut segment = Vec::with_capacity(17 + symbols.len());
    segment.push(identity);
    segment.extend_from_slice(counts);
    segment.extend_from_slice(symbols);
    segment
}

fn write_segment(file: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    file.push(0xff);
    file.push(marker);
    let length = (payload.len() + 2) as u16;
    file.extend_from_slice(&length.to_be_bytes());
    file.extend_from_slice(payload);
}

/// Eight samples side by side. The loops below run over one of these at a time, innermost and
/// without branches, so that the compiler turns them into vector instructions.
type Lane = [f32; 8];
type Block = [Lane; 8];

/// The blocks coded together, each sample already centred on zero: one or four of brightness, and
/// one of each colour difference.
struct Unit {
    luma: [Block; 4],
    blue: Block,
    red: Block,
}

struct Source<'a> {
    width: usize,
    height: usize,
    argb: &'a [u32],
    background: [f32; 3],
}

impl Source<'_> {
    /// The unit whose top left pixel is at `left`, `top`; past the picture's right and bottom
    /// edges the last pixel is repeated. With `halved` colour the unit is sixteen pixels a side
    /// and each colour sample averages two by two of them, otherwise it is eight.
    fn unit(&self, left: usize, top: usize, halved: bool) -> Unit {
        let blocks = if halved { 2 } else { 1 };
        let mut unit = Unit {
            luma: [[[0.0; 8]; 8]; 4],
            blue: [[0.0; 8]; 8],
            red: [[0.0; 8]; 8],
        };
        for y in 0..blocks * 8 {
            let row = (top + y).min(self.height - 1) * self.width;
            let row = &self.argb[row..row + self.width];
            for block in 0..blocks {
                let start = left + block * 8;
                let pixels = match row.get(start..start + 8) {
                    Some(pixels) => std::array::from_fn(|x| pixels[x]),
                    None => std::array::from_fn(|x| row[(start + x).min(self.width - 1)]),
                };
                let [luma, blue, red] = self.ycbcr(pixels);
                unit.luma[y / 8 * 2 + block][y % 8] = luma;
                if halved {
                    for (colour, plane) in [(blue, &mut unit.blue), (red, &mut unit.red)] {
                        for (sum, pair) in plane[y / 2][block * 4..]
                            .iter_mut()
                            .zip(colour.as_chunks::<2>().0)
                        {
                            *sum += (pair[0] + pair[1]) * 0.25;
                        }
                    }
                } else {
                    unit.blue[y] = blue;
                    unit.red[y] = red;
                }
            }
        }
        unit
    }

    /// Eight pixels over the background as brightness and two colour differences, around zero.
    fn ycbcr(&self, pixels: [u32; 8]) -> [Lane; 3] {
        let mut channels = [16, 8, 0].map(|shift| levels(&pixels, shift));
        if pixels.iter().any(|pixel| pixel >> 24 != 0xff) {
            let alpha = levels(&pixels, 24);
            for (channel, background) in channels.iter_mut().zip(self.background) {
                for (value, alpha) in channel.iter_mut().zip(alpha) {
                    let alpha = alpha / 255.0;
                    *value = *value * alpha + background * (1.0 - alpha);
                }
            }
        }
        let [red, green, blue] = channels;
        let mut out = [[0.0; 8]; 3];
        for x in 0..8 {
            let luma = red[x] * 0.299 + green[x] * 0.587 + blue[x] * 0.114;
            out[0][x] = luma - 128.0;
            out[1][x] = (blue[x] - luma) * 0.564_334_1;
            out[2][x] = (red[x] - luma) * 0.713_267_2;
        }
        out
    }
}

/// One channel of eight pixels.
fn levels(pixels: &[u32; 8], shift: u32) -> Lane {
    // By way of a signed number, which processors convert to a float directly.
    pixels.map(|pixel| ((pixel >> shift) & 0xff) as i32 as f32)
}

/// `c(u) * cos((2x+1) u pi / 16)` by `u` and then `x`, which the forward transform is made of.
/// The second half of each row mirrors the first, negated where `u` is odd, so only four of its
/// eight are held.
fn cosine_table() -> [[f32; 4]; 8] {
    std::array::from_fn(|u| {
        std::array::from_fn(|x| {
            let scale = if u == 0 {
                std::f64::consts::FRAC_1_SQRT_2
            } else {
                1.0
            };
            let angle = ((2 * x + 1) * u) as f64 * std::f64::consts::PI / 16.0;
            (scale * angle.cos()) as f32
        })
    })
}

/// What each transformed coefficient is multiplied by: the transform's own quarter over the
/// table's divisor.
fn quantizer_steps(table: &[u16; 64]) -> [f32; 64] {
    table.map(|divisor| 0.25 / f32::from(divisor))
}

/// Transforms every column of a block and turns the block on its side, so that doing it twice
/// transforms both directions and leaves the block upright.
fn transform_columns(block: &Block, cosines: &[[f32; 4]; 8]) -> Block {
    let mut sums = [[0.0; 8]; 4];
    let mut differences = [[0.0; 8]; 4];
    for y in 0..4 {
        for x in 0..8 {
            sums[y][x] = block[y][x] + block[7 - y][x];
            differences[y][x] = block[y][x] - block[7 - y][x];
        }
    }
    let mut turned: Block = [[0.0; 8]; 8];
    for (v, cosines) in cosines.iter().enumerate() {
        let [a, b, c, d] = if v % 2 == 0 { &sums } else { &differences };
        let [p, q, r, s] = *cosines;
        let lane: Lane = std::array::from_fn(|x| a[x] * p + b[x] * q + c[x] * r + d[x] * s);
        for (row, value) in turned.iter_mut().zip(lane) {
            row[v] = value;
        }
    }
    turned
}

/// One block transformed and divided by its table, in zig-zag order.
fn quantize(block: &Block, cosines: &[[f32; 4]; 8], steps: &[f32; 64]) -> [i32; 64] {
    let transformed = transform_columns(&transform_columns(block, cosines), cosines);
    let mut coefficients = [0i32; 64];
    for ((out, value), step) in coefficients
        .iter_mut()
        .zip(transformed.as_flattened())
        .zip(steps)
    {
        let value = value * step;
        // To the nearest whole number, halves away from zero.
        *out = (value + 0.5f32.copysign(value)) as i32;
    }
    ZIGZAG.map(|position| coefficients[position])
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Code {
    bits: u32,
    length: u32,
}

/// The canonical codes those counts and symbols stand for, by symbol.
fn code_table(counts: &[u8; 16], symbols: &[u8]) -> [Code; 256] {
    let mut table = [Code::default(); 256];
    let mut code = 0u32;
    let mut index = 0usize;
    for length in 1..=16u32 {
        for _ in 0..counts[(length - 1) as usize] {
            if let Some(symbol) = symbols.get(index) {
                table[usize::from(*symbol)] = Code { bits: code, length };
            }
            index += 1;
            code += 1;
        }
        code <<= 1;
    }
    table
}

/// Room for everything written before the entropy-coded bytes.
const HEADERS_BYTES: usize = 1024;

/// More than one coded unit can take: six blocks of 64 coefficients, each at most a 16-bit code
/// and 11 bits of value, with every byte stuffed. What is left over holds the file's last bytes.
const UNIT_BYTES: usize = 4096;

/// The file with the entropy-coded bytes of its scan being added, with the
/// `0xff` stuffing the format requires.
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    held: u64,
    bits: u32,
    size: Option<(u32, u32)>,
}

impl BitWriter {
    const fn new(bytes: Vec<u8>, size: Option<(u32, u32)>) -> Self {
        Self {
            bytes,
            held: 0,
            bits: 0,
            size,
        }
    }

    /// Makes sure the next unit fits, doubling the file when it does not.
    fn make_room(&mut self) -> Result<(), memory::Shortfall> {
        if self.bytes.capacity() - self.bytes.len() < UNIT_BYTES {
            let more = self.bytes.capacity().max(UNIT_BYTES);
            memory::reserve(&mut self.bytes, more, self.size)?;
        }
        Ok(())
    }

    fn write(&mut self, code: Code) {
        self.held = (self.held << code.length) | u64::from(code.bits);
        self.bits += code.length;
        while self.bits >= 8 {
            self.bits -= 8;
            let byte = (self.held >> self.bits) as u8;
            self.bytes.push(byte);
            if byte == 0xff {
                self.bytes.push(0);
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits != 0 {
            // The padding is ones, which is what the format says an incomplete
            // last byte is filled with.
            let length = 8 - self.bits;
            self.write(Code {
                bits: (1 << length) - 1,
                length,
            });
        }
        self.bytes
    }
}

fn magnitude(value: i32) -> Code {
    let length = u32::BITS - value.unsigned_abs().leading_zeros();
    let bits = if value < 0 {
        // A negative value is written as its own complement inside the length
        // it needs, which is what [`extend`] reads back.
        ((value - 1) & ((1 << length) - 1)) as u32
    } else {
        value as u32
    };
    Code { bits, length }
}

fn write_block(
    writer: &mut BitWriter,
    block: &[i32; 64],
    predictor: &mut i32,
    tables: (&[Code; 256], &[Code; 256]),
) {
    let (dc_table, ac_table) = tables;
    let difference = block[0] - *predictor;
    *predictor = block[0];
    let value = magnitude(difference);
    writer.write(dc_table[value.length as usize]);
    if value.length > 0 {
        writer.write(value);
    }
    let mut run = 0u32;
    for coefficient in &block[1..] {
        if *coefficient == 0 {
            run += 1;
            continue;
        }
        while run > 15 {
            // Sixteen zeroes in a row have a symbol of their own.
            writer.write(ac_table[0xf0]);
            run -= 16;
        }
        let value = magnitude(*coefficient);
        writer.write(ac_table[((run << 4) | value.length) as usize]);
        writer.write(value);
        run = 0;
    }
    if run > 0 {
        // The rest of the block is zeroes.
        writer.write(ac_table[0x00]);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        convert_row, decode, decode_reduced, encode, extend, magnitude, size, transform_8x8,
        upsampled_row, Colours, Component, Frame, Reduction, Unreadable, DEFAULT_QUALITY,
    };
    use crate::picture::{Limits, Picture};

    const LIMITS: Limits = Limits {
        max_edge: 8_192,
        max_pixels: 16_000_000,
    };

    const ART_420: &[u8] = include_bytes!("../../fixtures/jpeg-art-420.jpg");
    const ART_444: &[u8] = include_bytes!("../../fixtures/jpeg-art-444.jpg");
    const ART_GREY: &[u8] = include_bytes!("../../fixtures/jpeg-art-grey.jpg");
    const ART_RESTART: &[u8] = include_bytes!("../../fixtures/jpeg-art-restart.jpg");
    const ART_PROGRESSIVE: &[u8] = include_bytes!("../../fixtures/jpeg-art-progressive.jpg");
    const GRADIENT_420: &[u8] = include_bytes!("../../fixtures/jpeg-gradient-420.jpg");
    const GRADIENT_422: &[u8] = include_bytes!("../../fixtures/jpeg-gradient-422.jpg");
    const PATTERN_PROGRESSIVE: &[u8] =
        include_bytes!("../../fixtures/jpeg-pattern-progressive.jpg");
    const PATTERN_PROGRESSIVE_RESTART: &[u8] =
        include_bytes!("../../fixtures/jpeg-pattern-progressive-restart.jpg");
    const GREY_PROGRESSIVE: &[u8] = include_bytes!("../../fixtures/jpeg-grey-progressive.jpg");
    const CMYK: &[u8] = include_bytes!("../../fixtures/jpeg-cmyk.jpg");
    const RGB: &[u8] = include_bytes!("../../fixtures/jpeg-rgb.jpg");
    const ONE_PIXEL: &[u8] = include_bytes!("../../fixtures/jpeg-one-pixel.jpg");
    const NARROW_420: &[u8] = include_bytes!("../../fixtures/jpeg-narrow-420.jpg");

    type FixtureReading = (&'static str, &'static [u8], (i32, i32), u64);

    /// Every fixture, its size, and the FNV-1a hash of every pixel's red,
    /// green and blue as libjpeg decodes it, which `fixtures/jpeg.py` prints.
    const READINGS: [FixtureReading; 14] = [
        ("art-420", ART_420, (96, 64), 0x1a8e_fde7_484c_e012),
        ("art-444", ART_444, (96, 64), 0x6425_9add_3b67_5669),
        ("art-grey", ART_GREY, (96, 64), 0x8c51_b6bb_d278_4e29),
        ("art-restart", ART_RESTART, (96, 64), 0x1a8e_fde7_484c_e012),
        (
            "art-progressive",
            ART_PROGRESSIVE,
            (96, 64),
            0x1a8e_fde7_484c_e012,
        ),
        (
            "gradient-420",
            GRADIENT_420,
            (132, 196),
            0xaf7b_dedc_9928_0564,
        ),
        (
            "gradient-422",
            GRADIENT_422,
            (132, 196),
            0x289c_0c8a_1254_07e0,
        ),
        (
            "pattern-progressive",
            PATTERN_PROGRESSIVE,
            (75, 53),
            0xac4a_5668_8a63_e3fe,
        ),
        (
            "pattern-progressive-restart",
            PATTERN_PROGRESSIVE_RESTART,
            (75, 53),
            0xac4a_5668_8a63_e3fe,
        ),
        (
            "grey-progressive",
            GREY_PROGRESSIVE,
            (37, 29),
            0xb9f3_cac6_d579_c395,
        ),
        ("cmyk", CMYK, (24, 16), 0x39c9_f456_aed2_2c9b),
        ("rgb", RGB, (24, 16), 0x9324_4696_7732_a89b),
        ("one-pixel", ONE_PIXEL, (1, 1), 0x0969_8a17_f64f_4faf),
        ("narrow-420", NARROW_420, (3, 17), 0xc5b1_af26_deee_08ef),
    ];

    fn assert_indexed_matches(bytes: &[u8], limits: Limits) {
        let expected = decode(bytes, limits);
        let scratch = crate::picture::scratch::Scratch::for_test();
        match (expected, super::decode_indexed(bytes, limits, &scratch)) {
            (Ok(expected), Ok(actual)) => {
                assert_eq!(actual.width(), expected.width() as u32);
                assert_eq!(actual.height(), expected.height() as u32);
                let mut row = vec![0; actual.width() as usize];
                for y in 0..actual.height() {
                    actual.read_span(y, 0, &mut row).expect("indexed row");
                    assert_eq!(row, expected.span(y as i32, 0, expected.width()), "row {y}");
                }
                scratch.flush().expect("all indexed writes complete");
            }
            (Err(expected), Err(actual)) => assert_eq!(actual, expected),
            (expected, actual) => panic!(
                "indexed and contiguous decoding disagree: contiguous={:?}, indexed={:?}",
                expected
                    .as_ref()
                    .map(|picture| (picture.width(), picture.height())),
                actual
                    .as_ref()
                    .map(|raster| (raster.width(), raster.height()))
            ),
        }
    }

    #[test]
    fn indexed_jpegs_preserve_every_existing_fixture_pixel() {
        for (_, bytes, _, _) in READINGS {
            assert_indexed_matches(bytes, LIMITS);
        }
        // Cross both fixed-span boundaries with nonuniform samples, including
        // a partial final MCU and a vertically subsampled bottom edge.
        let pixels: Vec<u32> = (0..1029 * 19)
            .map(|index| {
                let x = index % 1029;
                let y = index / 1029;
                0xff00_0000
                    | (((x * 19 + y * 31) as u32 & 255) << 16)
                    | (((x * 47 + y * 13) as u32 & 255) << 8)
                    | ((x * 29 + y * 53) as u32 & 255)
            })
            .collect();
        assert_indexed_matches(
            &encode(1029, 19, &pixels, 90).expect("wide fixture"),
            LIMITS,
        );
    }

    #[test]
    fn indexed_jpegs_preserve_malformed_and_missing_data_results() {
        for bytes in [ART_420, PATTERN_PROGRESSIVE_RESTART, CMYK] {
            for end in [
                0,
                1,
                2,
                3,
                40,
                bytes.len() / 2,
                bytes.len() - 200,
                bytes.len() - 2,
            ] {
                assert_indexed_matches(&bytes[..end], LIMITS);
            }
            // Deterministic mutations cover headers, tables and entropy data;
            // retained JPEG limits prevent damaged dimensions from growing a
            // test's scratch without bound.
            let mut state = 0x2545_f491_u32;
            for _ in 0..24 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let mut damaged = bytes.to_vec();
                let at = state as usize % damaged.len();
                damaged[at] ^= (state >> 24) as u8 | 1;
                assert_indexed_matches(
                    &damaged,
                    Limits {
                        max_edge: 256,
                        max_pixels: 65_536,
                    },
                );
            }
        }
    }

    /// One small coefficient field written either as MCUs or as three scans.
    /// Both use the existing encoder's tables and bit writer, without a new
    /// fixture or an external encoder.
    fn component_scan_picture(interleaved: bool) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8];
        super::write_segment(&mut bytes, 0xdb, &super::quantization_segment(0, &[1; 64]));
        super::write_segment(
            &mut bytes,
            0xc0,
            &[8, 0, 17, 0, 19, 3, 1, 0x22, 0, 2, 0x11, 0, 3, 0x11, 0],
        );
        let dc = super::code_table(&super::DC_LUMA_COUNTS, &super::DC_LUMA_SYMBOLS);
        let ac = super::code_table(&super::AC_LUMA_COUNTS, &super::AC_LUMA_SYMBOLS);
        let block = |component: usize, x: usize, y: usize| {
            let mut values = [0; 64];
            values[0] = (component * 32 + x * 4 + y * 12) as i32 - 50;
            values[1] = (x % 3) as i32 - 1;
            values[8] = (y % 3) as i32 - 1;
            values
        };
        if interleaved {
            super::write_segment(&mut bytes, 0xda, &[3, 1, 0, 2, 0, 3, 0, 0, 63, 0]);
            let mut writer = super::BitWriter::default();
            let mut predictors = [0; 3];
            for unit_y in 0..2 {
                for unit_x in 0..2 {
                    for (component, predictor) in predictors.iter_mut().enumerate() {
                        let count = if component == 0 { 2 } else { 1 };
                        for y in 0..count {
                            for x in 0..count {
                                super::write_block(
                                    &mut writer,
                                    &block(component, unit_x * count + x, unit_y * count + y),
                                    predictor,
                                    (&dc, &ac),
                                );
                            }
                        }
                    }
                }
            }
            bytes.extend_from_slice(&writer.finish());
        } else {
            for component in 0..3 {
                super::write_segment(&mut bytes, 0xda, &[1, component as u8 + 1, 0, 0, 63, 0]);
                let mut writer = super::BitWriter::default();
                let mut predictor = 0;
                let count = if component == 0 { 3 } else { 2 };
                for y in 0..count {
                    for x in 0..count {
                        super::write_block(
                            &mut writer,
                            &block(component, x, y),
                            &mut predictor,
                            (&dc, &ac),
                        );
                    }
                }
                bytes.extend_from_slice(&writer.finish());
            }
        }
        bytes.extend_from_slice(&[0xff, 0xd9]);
        bytes
    }

    #[test]
    fn indexed_component_at_a_time_scans_preserve_the_interleaved_picture() {
        let interleaved = component_scan_picture(true);
        let separate = component_scan_picture(false);
        assert_eq!(decode(&interleaved, LIMITS), decode(&separate, LIMITS));
        assert_indexed_matches(&interleaved, LIMITS);
        assert_indexed_matches(&separate, LIMITS);
    }

    #[test]
    fn bounded_jpeg_spans_preserve_all_whole_sampling_ratios_and_rounding() {
        for ratio_x in 1..=4 {
            for ratio_y in 1..=4 {
                for width in [1usize, 2, 3, 257, 515] {
                    let stride = width.div_ceil(8) * 8;
                    let component = Component {
                        id: 1,
                        across: 1,
                        down: 1,
                        quantizer: 0,
                        blocks_across: stride / 8,
                        blocks_down: 1,
                        coded: (stride / 8, 1),
                        block: 8,
                        expand: (ratio_x, ratio_y),
                        width,
                        height: 3,
                        coefficients: super::Samples::new(),
                        plane: super::Samples::Memory(
                            (0..stride * 8)
                                .map(|index| ((index * 37 + index / stride * 29) % 256) as u8)
                                .collect(),
                        ),
                    };
                    let frame = Frame {
                        progressive: false,
                        width: width * ratio_x,
                        height: 3 * ratio_y,
                        components: Vec::new(),
                        mcus_across: 1,
                        mcus_down: 1,
                        fancy: true,
                        kept: false,
                    };
                    let (mut sums, mut expected) = (Vec::new(), Vec::new());
                    for y in 0..frame.height {
                        upsampled_row(&frame, &component, y, &mut sums, &mut expected);
                        for span in [1usize, 7, super::INDEXED_SPAN] {
                            for x in (0..frame.width).step_by(span) {
                                let count = span.min(frame.width - x);
                                let mut actual = [0; super::INDEXED_SPAN];
                                super::upsampled_span(
                                    &frame,
                                    &component,
                                    x,
                                    y,
                                    &mut actual[..count],
                                )
                                .expect("bounded component span");
                                assert_eq!(
                                    &actual[..count],
                                    &expected[x..x + count],
                                    "ratio {ratio_x}x{ratio_y}, width {width}, x {x}, y {y}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn hash(picture: &Picture) -> u64 {
        let mut value = 0xcbf2_9ce4_8422_2325_u64;
        for pixel in picture.pixels() {
            for shift in [16, 8, 0] {
                value = (value ^ u64::from((pixel >> shift) & 0xff)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        value
    }

    /// The 8 by 8 grid of block-average colours `fixtures/jpeg.py` prints,
    /// which says where a picture went wrong when its hash does not match.
    fn cells(picture: &Picture) -> Vec<[u32; 3]> {
        let (width, height) = (picture.width(), picture.height());
        let mut grid = Vec::new();
        for row in 0..8 {
            for column in 0..8 {
                let (mut sum, mut counted) = ([0u32; 3], 0u32);
                for y in row * height / 8..(row + 1) * height / 8 {
                    for x in column * width / 8..(column + 1) * width / 8 {
                        let pixel = picture.pixel(x, y);
                        for (channel, shift) in [16, 8, 0].into_iter().enumerate() {
                            sum[channel] += (pixel >> shift) & 0xff;
                        }
                        counted += 1;
                    }
                }
                if counted > 0 {
                    grid.push(sum.map(|total| total / counted));
                }
            }
        }
        grid
    }

    #[test]
    fn every_fixture_reads_pixel_for_pixel_as_libjpeg_reads_it() {
        // Bit-exact match against libjpeg (integer transform, chroma spreading, fixed-point colour
        // conversion) across sequential, progressive, restarts, grey, RGB, CMYK, subsampling, and
        // 1px.
        for (name, bytes, (width, height), expected) in READINGS {
            let picture =
                decode(bytes, LIMITS).unwrap_or_else(|refusal| panic!("{name}: {refusal}"));
            assert_eq!(
                (picture.width(), picture.height()),
                (width, height),
                "{name}"
            );
            assert_eq!(
                size(bytes),
                Ok((width as u32, height as u32)),
                "{name}'s size is read from its header"
            );
            assert!(
                picture.pixels().iter().all(|pixel| pixel >> 24 == 0xff),
                "{name} is opaque everywhere"
            );
            assert_eq!(
                hash(&picture),
                expected,
                "{name} reads differently from libjpeg; its cells are {:?}",
                cells(&picture)
            );
        }
    }

    #[test]
    fn a_progressive_picture_reads_as_the_same_picture_written_in_one_pass() {
        let once = decode(ART_420, LIMITS).expect("sequential");
        assert_eq!(decode(ART_RESTART, LIMITS).expect("restarts"), once);
        assert_eq!(decode(ART_PROGRESSIVE, LIMITS).expect("progressive"), once);
        assert_eq!(
            decode(PATTERN_PROGRESSIVE_RESTART, LIMITS).expect("progressive with restarts"),
            decode(PATTERN_PROGRESSIVE, LIMITS).expect("progressive")
        );
    }

    #[test]
    fn a_grey_picture_is_grey() {
        for bytes in [ART_GREY, GREY_PROGRESSIVE] {
            let picture = decode(bytes, LIMITS).expect("a grey JPEG");
            for pixel in picture.pixels() {
                let (red, green, blue) = ((pixel >> 16) & 0xff, (pixel >> 8) & 0xff, pixel & 0xff);
                assert!(red == green && green == blue, "{pixel:#010x}");
            }
        }
    }

    #[test]
    fn something_that_is_not_a_jpeg_is_not_read_as_one() {
        for bytes in [
            b"".as_slice(),
            b"<html><body>404</body></html>",
            b"\x89PNG\r\n\x1a\n",
            &[0xff],
        ] {
            assert_eq!(decode(bytes, LIMITS), Err(Unreadable::NotAPicture));
            assert_eq!(size(bytes), Err(Unreadable::NotAPicture));
        }
    }

    #[test]
    fn a_truncated_download_is_refused_rather_than_half_drawn() {
        // Cut inside a segment's own body, well past the signature.
        assert_eq!(
            decode(&GRADIENT_420[..40], LIMITS),
            Err(Unreadable::Truncated)
        );
        assert_eq!(
            decode(&GRADIENT_420[..3], LIMITS),
            Err(Unreadable::Truncated)
        );
        // Cut inside the picture data itself: a poster cut off half way is
        // one to fetch again, not one to keep.
        for bytes in [GRADIENT_420, PATTERN_PROGRESSIVE, ART_RESTART] {
            let cut = &bytes[..bytes.len() - 200];
            assert_eq!(decode(cut, LIMITS), Err(Unreadable::Truncated));
        }
        // Without only its closing marker, a picture is all there.
        let unclosed = &GRADIENT_420[..GRADIENT_420.len() - 2];
        assert_eq!(
            decode(unclosed, LIMITS).expect("a picture missing only its end"),
            decode(GRADIENT_420, LIMITS).expect("the whole picture")
        );
        // And no cut anywhere makes the reader do anything but answer.
        for bytes in [ART_420, PATTERN_PROGRESSIVE_RESTART, CMYK] {
            for end in 0..bytes.len() {
                let _ = decode(&bytes[..end], LIMITS);
            }
        }
    }

    #[test]
    fn a_scan_that_never_arrives_is_not_a_picture() {
        let scan = GRADIENT_420
            .windows(2)
            .position(|pair| pair == [0xff, 0xda])
            .expect("the fixture has a scan");
        let mut bytes = GRADIENT_420[..scan].to_vec();
        bytes.extend_from_slice(&[0xff, 0xd9]);
        assert_eq!(decode(&bytes, LIMITS), Err(Unreadable::Truncated));
    }

    #[test]
    fn a_frame_larger_than_the_reader_holds_is_refused_before_it_is_allocated() {
        // A frame header claiming the largest dimensions the field can hold.
        // The refusal has to come from reading the header, not from failing
        // to allocate four gigabytes.
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08];
        bytes.extend_from_slice(&[0xff, 0xff, 0xff, 0xff]);
        bytes.push(3);
        for id in 1..=3_u8 {
            bytes.extend_from_slice(&[id, 0x11, 0]);
        }
        assert_eq!(size(&bytes), Ok((65_535, 65_535)));
        assert_eq!(
            decode(&bytes, LIMITS),
            Err(Unreadable::TooLarge {
                width: 65_535,
                height: 65_535
            })
        );
    }

    fn headed(marker: u8, precision: u8) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8];
        super::write_segment(&mut bytes, marker, &[precision, 0, 8, 0, 8, 1, 1, 0x11, 0]);
        bytes
    }

    #[test]
    fn what_no_camera_or_browser_writes_is_refused_by_name() {
        let refusal = |bytes: &[u8]| match decode(bytes, LIMITS) {
            Err(Unreadable::Unsupported(what)) => what,
            other => panic!("not refused by name: {other:?}"),
        };
        assert!(refusal(&headed(0xc9, 8)).contains("arithmetic"));
        assert!(refusal(&headed(0xc3, 8)).contains("lossless"));
        assert!(refusal(&headed(0xc1, 12)).contains("12-bit"));
        let mut later = headed(0xc0, 8);
        later[8] = 0;
        assert!(refusal(&later).contains("height"));
    }

    /// The segments of a JPEG, as marker and body, up to its first scan,
    /// and everything from that scan on.
    fn segments(bytes: &[u8]) -> (Vec<(u8, Vec<u8>)>, Vec<u8>) {
        let mut at = 2;
        let mut found = Vec::new();
        loop {
            let marker = bytes[at + 1];
            if marker == 0xda {
                return (found, bytes[at..].to_vec());
            }
            let length = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
            found.push((marker, bytes[at + 4..at + 2 + length].to_vec()));
            at += 2 + length;
        }
    }

    fn joined(segments: &[(u8, Vec<u8>)], rest: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8];
        for (marker, body) in segments {
            super::write_segment(&mut bytes, *marker, body);
        }
        bytes.extend_from_slice(rest);
        bytes
    }

    fn drawn() -> Vec<u32> {
        // Flat areas, an edge, and a gradient, which is what makes every part
        // of the coder do something.
        let mut pixels = vec![0xff20_3040; 48 * 32];
        for y in 0..32 {
            for x in 0..48 {
                pixels[y * 48 + x] = if x < 24 {
                    0xffd0_2020
                } else {
                    let value = ((x - 24) * 10) as u32;
                    0xff00_0000 | (value << 8) | (255 - value.min(255))
                };
            }
        }
        pixels
    }

    #[test]
    fn a_motion_jpeg_frame_without_its_tables_reads_with_the_standard_ones() {
        // A motion-JPEG frame leaves its Huffman tables out because the
        // format says which ones it means, and they are the standard's own,
        // which are also the ones this encoder writes with.
        let file = encode(48, 32, &drawn(), 80).expect("it encodes");
        let (found, rest) = segments(&file);
        let without: Vec<_> = found
            .into_iter()
            .filter(|(marker, _)| *marker != 0xc4)
            .collect();
        assert_eq!(
            decode(&joined(&without, &rest), LIMITS).expect("a frame without its tables"),
            decode(&file, LIMITS).expect("the frame with them")
        );
    }

    #[test]
    fn sixteen_bit_quantizers_in_an_extended_frame_read_as_eight_bit_ones() {
        let file = encode(48, 32, &drawn(), 80).expect("it encodes");
        let (found, rest) = segments(&file);
        let widened: Vec<_> = found
            .into_iter()
            .map(|(marker, body)| match marker {
                0xdb => {
                    let mut wide = vec![0x10 | body[0]];
                    for value in &body[1..] {
                        wide.extend_from_slice(&[0, *value]);
                    }
                    (marker, wide)
                }
                0xc0 => (0xc1, body),
                _ => (marker, body),
            })
            .collect();
        assert_eq!(
            decode(&joined(&widened, &rest), LIMITS).expect("an extended frame"),
            decode(&file, LIMITS).expect("the baseline frame")
        );
    }

    #[test]
    fn damaged_files_are_refused_or_read_and_never_panic() {
        let mut state = 0x2545_f491_u32;
        for bytes in [
            ART_420,
            PATTERN_PROGRESSIVE,
            PATTERN_PROGRESSIVE_RESTART,
            CMYK,
            GRADIENT_422,
        ] {
            for _ in 0..300 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let mut damaged = bytes.to_vec();
                let at = state as usize % damaged.len();
                damaged[at] ^= (state >> 24) as u8 | 1;
                let _ = decode(&damaged, LIMITS);
            }
        }
    }

    #[test]
    fn a_component_halved_only_downwards_is_spread_as_libjpeg_spreads_it() {
        // Four-by-two samples of a component at half the height: each output
        // row is three parts its own sample row and one part the next nearest,
        // rounded down on the upper row and up on the lower.
        let component = Component {
            id: 1,
            across: 1,
            down: 1,
            quantizer: 0,
            blocks_across: 1,
            blocks_down: 1,
            coded: (1, 1),
            block: 8,
            expand: (1, 2),
            width: 4,
            height: 2,
            coefficients: super::Samples::new(),
            plane: super::Samples::Memory({
                let mut plane = vec![0; 64];
                plane[..4].copy_from_slice(&[0, 40, 80, 120]);
                plane[8..12].copy_from_slice(&[100, 100, 100, 100]);
                plane
            }),
        };
        let frame = Frame {
            progressive: false,
            width: 4,
            height: 4,
            components: Vec::new(),
            mcus_across: 1,
            mcus_down: 1,
            fancy: true,
            kept: false,
        };
        let (mut sums, mut row) = (Vec::new(), Vec::new());
        let rows: Vec<Vec<u8>> = (0..4)
            .map(|y| {
                upsampled_row(&frame, &component, y, &mut sums, &mut row);
                row.clone()
            })
            .collect();
        assert_eq!(
            rows[0],
            vec![0, 40, 80, 120],
            "the top row has itself above it"
        );
        assert_eq!(rows[1], vec![25, 55, 85, 115]);
        assert_eq!(rows[2], vec![75, 85, 95, 105]);
        assert_eq!(
            rows[3],
            vec![100, 100, 100, 100],
            "and the bottom itself below"
        );
    }

    #[test]
    fn ycck_is_its_colour_with_the_black_taken_out() {
        let rows = vec![
            vec![200, 76],
            vec![128, 128],
            vec![128, 128],
            vec![255, 128],
        ];
        let mut out = [0u32; 2];
        convert_row(Colours::Ycck, &rows, &mut out);
        // Neutral chroma: red, green and blue are the luma, inverted, scaled
        // by what the black leaves.
        assert_eq!(out[0], 0xff37_3737);
        assert_eq!(out[1], 0xff5a_5a5a);
    }

    fn worst_difference(left: &[u32], right: &Picture) -> i32 {
        worst_difference_in(left, right, |_| true)
    }

    fn worst_difference_in(left: &[u32], right: &Picture, counted: impl Fn(usize) -> bool) -> i32 {
        left.iter()
            .zip(right.pixels())
            .enumerate()
            .filter(|(index, _)| counted(*index))
            .flat_map(|(_, (a, b))| {
                [16, 8, 0].map(|shift| {
                    (((a >> shift) & 0xff) as i32 - ((b >> shift) & 0xff) as i32).abs()
                })
            })
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn jpeg_background_preserves_default_black_and_changes_only_transparency() {
        let transparent_blue = vec![0x0000_00ff; 16];
        let default = encode(4, 4, &transparent_blue, 100).unwrap();
        assert_eq!(
            default,
            super::encode_with_background(4, 4, &transparent_blue, 100, [0; 3]).unwrap()
        );
        assert_eq!(decode(&default, LIMITS).unwrap().pixel(0, 0), 0xff00_0000);
        let white = super::encode_with_background(4, 4, &transparent_blue, 100, [255; 3]).unwrap();
        assert_eq!(decode(&white, LIMITS).unwrap().pixel(0, 0), 0xffff_ffff);
        let opaque = vec![0xff40_4040; 16];
        assert_eq!(
            encode(4, 4, &opaque, 85).unwrap(),
            super::encode_with_background(4, 4, &opaque, 85, [30, 60, 90]).unwrap()
        );
        for (pixels, background, expected) in [
            (vec![0x80ff_0000; 16], [255; 3], [255_i32, 127, 127]),
            (transparent_blue, [30, 60, 90], [30, 60, 90]),
        ] {
            let bytes = super::encode_with_background(4, 4, &pixels, 100, background).unwrap();
            let read = decode(&bytes, LIMITS).unwrap().pixel(0, 0);
            for (shift, wanted) in [16, 8, 0].into_iter().zip(expected) {
                assert!(((((read >> shift) & 255) as i32) - wanted).abs() <= 2);
            }
        }
    }

    #[test]
    fn a_picture_written_and_read_again_is_the_picture_it_was() {
        let picture = drawn();
        let file = encode(48, 32, &picture, DEFAULT_QUALITY).expect("it encodes");
        assert_eq!(&file[..2], &[0xff, 0xd8], "and starts as a JPEG does");
        assert_eq!(&file[file.len() - 2..], &[0xff, 0xd9], "and ends as one");
        let read = decode(&file, LIMITS).expect("and reads back");
        assert_eq!((read.width(), read.height()), (48, 32));
        // Away from the edge error stays low, while across the hard red/gradient edge 4:2:0 chroma
        // subsampling and libjpeg's upsampling bleed a quarter of the neighbouring colour across
        // each boundary pixel.
        let away = worst_difference_in(&picture, &read, |index| !(22..26).contains(&(index % 48)));
        assert!(away < 40, "the picture came back {away} away");
        let across = worst_difference(&picture, &read);
        assert!(across < 100, "the edge came back {across} away");
    }

    #[test]
    fn a_higher_quality_costs_more_bytes_and_loses_less() {
        let picture = drawn();
        let rough = encode(48, 32, &picture, 20).expect("it encodes");
        let fine = encode(48, 32, &picture, 95).expect("it encodes");
        assert!(
            fine.len() > rough.len(),
            "{} then {}",
            rough.len(),
            fine.len()
        );
        let rough_error = worst_difference(&picture, &decode(&rough, LIMITS).expect("it reads"));
        let fine_error = worst_difference(&picture, &decode(&fine, LIMITS).expect("it reads"));
        assert!(fine_error < rough_error, "{fine_error} then {rough_error}");
    }

    #[test]
    fn a_picture_whose_size_is_not_a_whole_number_of_blocks_still_comes_back_whole() {
        // 17 by 11 is neither a whole macroblock across nor down, which is the
        // case an encoder gets wrong by cutting the picture short.
        let mut picture = vec![0xff00_0000; 17 * 11];
        for y in 5..11 {
            for x in 10..17 {
                picture[y * 17 + x] = 0xffff_ffff;
            }
        }
        let file = encode(17, 11, &picture, 90).expect("it encodes");
        let read = decode(&file, LIMITS).expect("it reads back");
        assert_eq!((read.width(), read.height()), (17, 11));
        assert!((read.pixel(16, 10) & 0xff) > 200, "its last pixel is white");
        assert!((read.pixel(0, 0) & 0xff) < 60, "and its first is black");
    }

    #[test]
    fn one_flat_colour_survives_exactly() {
        let picture = vec![0xff40_80c0; 32 * 16];
        let file = encode(32, 16, &picture, 95).expect("it encodes");
        let read = decode(&file, LIMITS).expect("it reads");
        assert!(worst_difference(&picture, &read) <= 4);
    }

    /// A dark window with red and blue marks one and two pixels thick, as drawn on a screenshot.
    fn annotated(width: usize, height: usize) -> Vec<u32> {
        (0..width * height)
            .map(|index| match (index % width, index / width) {
                (x, _) if x % 12 == 5 => 0xffff_2020,
                (_, y) if y % 10 == 3 || y % 10 == 4 => 0xff30_60ff,
                (x, y) if x + y == width / 2 => 0xffff_2020,
                _ => 0xff20_2428,
            })
            .collect()
    }

    /// The top left corner of smooth shading with a soft round light, as in a photograph.
    fn photographed(width: usize, height: usize) -> Vec<u32> {
        (0..width * height)
            .map(|index| {
                let (x, y) = ((index % width) as f64, (index / width) as f64);
                let (across, down) = (x / 75.0, y / 53.0);
                let light = (-((across - 0.4).powi(2) + (down - 0.6).powi(2)) * 8.0).exp();
                let level = |value: f64| (value.clamp(0.0, 1.0) * 255.0) as u32;
                0xff00_0000
                    | level(0.2 + 0.7 * light) << 16
                    | level(0.3 + 0.4 * across) << 8
                    | level(0.6 - 0.4 * down)
            })
            .collect()
    }

    /// Root mean square difference over every channel.
    fn difference(left: &[u32], right: &Picture) -> f64 {
        let squares: u64 = left
            .iter()
            .zip(right.pixels())
            .flat_map(|(a, b)| {
                [16, 8, 0].map(|shift| u64::from(((a >> shift) as u8).abs_diff((b >> shift) as u8)))
            })
            .map(|difference| difference * difference)
            .sum();
        (squares as f64 / (left.len() * 3) as f64).sqrt()
    }

    #[test]
    fn every_quality_reads_back_at_every_size_with_the_colour_it_promises() {
        for (width, height) in [(1, 1), (7, 9), (8, 8), (17, 16), (75, 53)] {
            let photograph = photographed(width, height);
            for quality in [1, 60, 85, 89, 90, 95, 100] {
                let file = encode(width as u32, height as u32, &photograph, quality).unwrap();
                let (found, _) = segments(&file);
                let frame = &found.iter().find(|(marker, _)| *marker == 0xc0).unwrap().1;
                let sampling = if quality >= 90 { 0x11 } else { 0x22 };
                assert_eq!(frame[7], sampling, "quality {quality}");
                let read = decode(&file, LIMITS).unwrap();
                assert_eq!(
                    (read.width(), read.height()),
                    (width as i32, height as i32),
                    "quality {quality}"
                );
                if quality >= 60 {
                    let away = difference(&photograph, &read);
                    let most = if quality >= 90 { 2.0 } else { 6.0 };
                    assert!(away < most, "{width}x{height} at {quality}: {away}");
                }
            }
        }
    }

    #[test]
    fn thin_coloured_marks_on_a_screenshot_stay_sharp_at_high_quality() {
        let picture = annotated(75, 53);
        let away = |quality| {
            let file = encode(75, 53, &picture, quality).unwrap();
            let read = decode(&file, LIMITS).unwrap();
            (
                worst_difference(&picture, &read),
                difference(&picture, &read),
            )
        };
        let (halved, sharp) = (away(89), away(90));
        assert!(sharp.0 < 40, "{sharp:?}");
        assert!(away(95).0 < 25, "{:?}", away(95));
        // Halved colour smears these marks, however many bytes it is given.
        assert!(halved.0 > 2 * sharp.0, "{halved:?} then {sharp:?}");
        assert!(halved.1 > 2.0 * sharp.1, "{halved:?} then {sharp:?}");
    }

    #[test]
    fn transparency_takes_the_background_at_every_quality() {
        // Transparent on the left, half of a strong red in the middle, opaque on the right.
        let (width, height) = (96, 35);
        let background = [40, 90, 200];
        let picture: Vec<u32> = (0..width * height)
            .map(|index| match index % width / 32 {
                0 => 0x00ff_ffff,
                1 => 0x80ff_0000,
                _ => 0xff10_a040,
            })
            .collect();
        for quality in [60, 85, 95] {
            let file = super::encode_with_background(
                width as u32,
                height as u32,
                &picture,
                quality,
                background,
            )
            .unwrap();
            let read = decode(&file, LIMITS).unwrap();
            for (x, expected) in [
                (16, [40, 90, 200]),
                (48, [148, 45, 100]),
                (80, [16, 160, 64]),
            ] {
                let pixel = read.pixel(x, 34);
                for (shift, wanted) in [16, 8, 0].into_iter().zip(expected) {
                    let found = ((pixel >> shift) & 0xff) as i32;
                    assert!(
                        (found - wanted).abs() <= 6,
                        "{pixel:08x} at {x}, quality {quality}"
                    );
                }
            }
        }
    }

    /// Pixels that hardly compress.
    fn noise(count: usize) -> Vec<u32> {
        let mut state = 0x2545_f491_u32;
        (0..count)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state | 0xff00_0000
            })
            .collect()
    }

    #[test]
    fn a_picture_whose_file_does_not_fit_in_the_free_memory_is_refused() {
        use crate::picture::memory::{largest_attempt, with_free, Shortfall};
        use crate::png::Unwritable;
        let picture = noise(200 * 100);
        for quality in [85, 100] {
            let whole = encode(200, 100, &picture, quality).unwrap();
            assert!(whole.len() > 16 << 10, "{}", whole.len());
            with_free(Some(6 << 10), || {
                let refused =
                    super::write_with_background(200, 100, &picture, quality, [0; 3]).unwrap_err();
                let Unwritable::NeedsMemory(Shortfall { size, needed, free }) = refused else {
                    panic!("{refused:?}");
                };
                assert_eq!((size, free), (Some((200, 100)), Some(6 << 10)));
                assert!(needed > 6 << 10 && needed == largest_attempt());
            });
            let words = with_free(Some(6 << 10), || encode(200, 100, &picture, quality));
            assert!(
                words
                    .as_ref()
                    .is_err_and(|words| words.starts_with("the 200 by 100 picture needs about")),
                "{words:?}"
            );
            // Nothing at all free refuses the first bytes of the file.
            assert!(with_free(Some(0), || encode(1, 1, &picture[..1], quality)).is_err());
        }
    }

    #[test]
    fn writing_holds_no_copy_of_the_picture() {
        use crate::picture::memory::{largest_attempt, with_free};
        // Three megabytes of pixels in one colour: an encoder that kept even one byte for each
        // would ask for far more than the file it writes.
        let picture = vec![0xff40_80c0_u32; 1024 * 768];
        for quality in [85, 95] {
            with_free(Some(1 << 20), || {
                let file = encode(1024, 768, &picture, quality).unwrap();
                let largest = largest_attempt();
                assert!(largest < picture.len() as u64 / 16, "{largest}");
                assert!(file.len() < picture.len() / 16, "{}", file.len());
            });
        }
    }

    #[test]
    fn what_cannot_be_written_is_refused() {
        assert!(encode(0, 4, &[], 90).is_err());
        assert!(encode(2, 2, &[0; 3], 90).is_err());
        assert!(encode(70_000, 1, &vec![0; 70_000], 90).is_err());
    }

    #[test]
    fn a_difference_is_written_in_the_bits_it_reads_back_from() {
        for value in [-2047i32, -9, -1, 1, 5, 2047] {
            let code = magnitude(value);
            let read = extend(code.bits, code.length);
            assert_eq!(read, value, "{value} came back as {read}");
        }
        assert_eq!(magnitude(0).length, 0);
    }

    /// The average of each channel of the `divisor` by `divisor` square of
    /// `full` that one pixel of a reduced read stands for, clipped where
    /// the picture ends.
    fn box_average(full: &Picture, x: usize, y: usize, divisor: usize) -> [f64; 3] {
        let (width, height) = (full.width() as usize, full.height() as usize);
        let mut sums = [0.0; 3];
        let mut count = 0.0;
        for row in y * divisor..((y + 1) * divisor).min(height) {
            for column in x * divisor..((x + 1) * divisor).min(width) {
                let pixel = full.pixels()[row * width + column];
                for (channel, sum) in sums.iter_mut().enumerate() {
                    *sum += f64::from((pixel >> (16 - 8 * channel)) as u8);
                }
                count += 1.0;
            }
        }
        sums.map(|sum| sum / count)
    }

    #[test]
    fn every_reduction_of_every_fixture_is_the_full_reading_averaged_down() {
        for (name, bytes, _, _) in READINGS {
            let full = decode(bytes, LIMITS).unwrap();
            assert_eq!(
                decode_reduced(bytes, LIMITS, Reduction::Full).unwrap(),
                full,
                "{name} read whole is the ordinary reading"
            );
            // A picture narrower than one block has nothing to average.
            if full.width().min(full.height()) < 8 {
                continue;
            }
            for reduction in [Reduction::Half, Reduction::Quarter, Reduction::Eighth] {
                let divisor = reduction.divisor() as usize;
                let reduced = decode_reduced(bytes, LIMITS, reduction)
                    .unwrap_or_else(|refusal| panic!("{name} at {reduction:?}: {refusal}"));
                let (width, height) = (reduced.width() as usize, reduced.height() as usize);
                assert_eq!(
                    (width as u32, height as u32),
                    reduction.size(full.width() as u32, full.height() as u32),
                    "{name} at {reduction:?}"
                );
                let (mut total, mut worst) = (0.0, 0.0f64);
                for y in 0..height {
                    for x in 0..width {
                        let pixel = reduced.pixels()[y * width + x];
                        assert_eq!(pixel >> 24, 0xff, "{name} at {reduction:?} is opaque");
                        let expected = box_average(&full, x, y, divisor);
                        for (channel, wanted) in expected.into_iter().enumerate() {
                            let got = f64::from((pixel >> (16 - 8 * channel)) as u8);
                            total += (got - wanted).abs();
                            worst = worst.max((got - wanted).abs());
                        }
                    }
                }
                let mean = total / (width * height * 3) as f64;
                assert!(
                    mean <= MEAN_LIMIT && worst <= WORST_LIMIT,
                    "{name} at {reduction:?} strays from the averaged full reading by \
                     {mean:.2} on average and {worst:.1} at most"
                );
            }
        }
    }

    // Reduced-size subsampled chroma softens sharp coloured edges vs averaged full reads (~10 mean
    // error on patterned fixtures), whereas reading wrong blocks strays >100.
    const MEAN_LIMIT: f64 = 12.0;
    const WORST_LIMIT: f64 = 96.0;

    /// libjpeg's own reading of fixtures at a half, a quarter and an eighth
    /// of their size, as `fixtures/jpeg.py` prints it: every one Pillow can
    /// ask libjpeg for.
    const REDUCED_READINGS: [(&str, &[u8], Reduction, u64); 37] = [
        ("art-420", ART_420, Reduction::Half, 0xec72_37af_255c_aeba),
        (
            "art-420",
            ART_420,
            Reduction::Quarter,
            0xe1f3_2883_7954_7ff8,
        ),
        ("art-420", ART_420, Reduction::Eighth, 0x569d_0db1_885a_4bc7),
        ("art-444", ART_444, Reduction::Half, 0x4664_3b2c_2732_f0df),
        (
            "art-444",
            ART_444,
            Reduction::Quarter,
            0x552a_37db_c931_6ec6,
        ),
        ("art-444", ART_444, Reduction::Eighth, 0x2b42_6e52_1798_0cbc),
        ("art-grey", ART_GREY, Reduction::Half, 0x39fc_e1ef_ee6b_8183),
        (
            "art-grey",
            ART_GREY,
            Reduction::Quarter,
            0x1280_3bd6_a97a_bcfb,
        ),
        (
            "art-grey",
            ART_GREY,
            Reduction::Eighth,
            0xf922_a914_50f6_9d36,
        ),
        (
            "art-progressive",
            ART_PROGRESSIVE,
            Reduction::Half,
            0xec72_37af_255c_aeba,
        ),
        (
            "art-progressive",
            ART_PROGRESSIVE,
            Reduction::Quarter,
            0xe1f3_2883_7954_7ff8,
        ),
        (
            "art-progressive",
            ART_PROGRESSIVE,
            Reduction::Eighth,
            0x569d_0db1_885a_4bc7,
        ),
        (
            "art-restart",
            ART_RESTART,
            Reduction::Half,
            0xec72_37af_255c_aeba,
        ),
        (
            "art-restart",
            ART_RESTART,
            Reduction::Quarter,
            0xe1f3_2883_7954_7ff8,
        ),
        (
            "art-restart",
            ART_RESTART,
            Reduction::Eighth,
            0x569d_0db1_885a_4bc7,
        ),
        ("cmyk", CMYK, Reduction::Half, 0x5be5_c3f6_af19_25ca),
        ("cmyk", CMYK, Reduction::Quarter, 0xb7bc_768a_cb24_9b5e),
        ("cmyk", CMYK, Reduction::Eighth, 0x41ae_83b1_a018_3bc8),
        (
            "gradient-420",
            GRADIENT_420,
            Reduction::Half,
            0xbd4d_75df_eb55_b0c3,
        ),
        (
            "gradient-420",
            GRADIENT_420,
            Reduction::Quarter,
            0x13f8_0162_c82c_7606,
        ),
        (
            "gradient-420",
            GRADIENT_420,
            Reduction::Eighth,
            0x24ec_7acd_f2b0_2848,
        ),
        (
            "gradient-422",
            GRADIENT_422,
            Reduction::Half,
            0x792d_c939_9a24_8166,
        ),
        (
            "gradient-422",
            GRADIENT_422,
            Reduction::Quarter,
            0x12e1_36a1_7c20_1350,
        ),
        (
            "gradient-422",
            GRADIENT_422,
            Reduction::Eighth,
            0x3e43_1540_a3c1_0a97,
        ),
        (
            "grey-progressive",
            GREY_PROGRESSIVE,
            Reduction::Half,
            0xd27d_9aee_b68e_d919,
        ),
        (
            "grey-progressive",
            GREY_PROGRESSIVE,
            Reduction::Quarter,
            0x90fa_421f_ba8f_8dfd,
        ),
        (
            "grey-progressive",
            GREY_PROGRESSIVE,
            Reduction::Eighth,
            0x8dbe_1e1a_22c2_403a,
        ),
        (
            "narrow-420",
            NARROW_420,
            Reduction::Half,
            0xab36_229f_7db1_abb2,
        ),
        (
            "pattern-progressive",
            PATTERN_PROGRESSIVE,
            Reduction::Half,
            0xfca9_ab1b_a43e_6d1c,
        ),
        (
            "pattern-progressive",
            PATTERN_PROGRESSIVE,
            Reduction::Quarter,
            0x0a65_1839_883e_3126,
        ),
        (
            "pattern-progressive",
            PATTERN_PROGRESSIVE,
            Reduction::Eighth,
            0x00fa_87b4_72aa_7a89,
        ),
        (
            "pattern-progressive-restart",
            PATTERN_PROGRESSIVE_RESTART,
            Reduction::Half,
            0xfca9_ab1b_a43e_6d1c,
        ),
        (
            "pattern-progressive-restart",
            PATTERN_PROGRESSIVE_RESTART,
            Reduction::Quarter,
            0x0a65_1839_883e_3126,
        ),
        (
            "pattern-progressive-restart",
            PATTERN_PROGRESSIVE_RESTART,
            Reduction::Eighth,
            0x00fa_87b4_72aa_7a89,
        ),
        ("rgb", RGB, Reduction::Half, 0x1a15_92d2_093a_806c),
        ("rgb", RGB, Reduction::Quarter, 0xd711_52b7_9a5f_143e),
        ("rgb", RGB, Reduction::Eighth, 0xfe01_bf8b_084b_f334),
    ];

    #[test]
    fn every_reduced_reading_is_pixel_for_pixel_libjpegs() {
        let mut wrong = Vec::new();
        for (name, bytes, reduction, expected) in REDUCED_READINGS {
            let picture = decode_reduced(bytes, LIMITS, reduction).unwrap();
            if hash(&picture) != expected {
                wrong.push(format!("{name} at {reduction:?}"));
            }
        }
        assert!(wrong.is_empty(), "read differently from libjpeg: {wrong:?}");
    }

    #[test]
    fn each_reduced_transform_is_the_full_transform_averaged_down() {
        // Smooth and busy blocks alike, small enough that no sample clips,
        // so the averages are exact and only the rounding differs.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..400 {
            let spread = [2, 6, 12][case % 3];
            let mut coefficients = [0i64; 64];
            for (index, coefficient) in coefficients.iter_mut().enumerate() {
                let range = if index == 0 { 400 } else { spread * 2 + 1 };
                *coefficient = (next() % range) as i64 - range as i64 / 2;
            }
            let mut full = [0u8; 64];
            transform_8x8(&coefficients, &mut full, 8);
            for size in [4usize, 2, 1] {
                let mut reduced = [0u8; 16];
                match size {
                    4 => super::transform_4x4(&coefficients, &mut reduced, 4),
                    2 => super::transform_2x2(&coefficients, &mut reduced, 2),
                    _ => reduced[0] = super::sample(super::descale(coefficients[0], 3)),
                }
                let span = 8 / size;
                for y in 0..size {
                    for x in 0..size {
                        let mut sum = 0.0;
                        for row in y * span..(y + 1) * span {
                            for column in x * span..(x + 1) * span {
                                sum += f64::from(full[row * 8 + column]);
                            }
                        }
                        let average = sum / (span * span) as f64;
                        let got = f64::from(reduced[y * size + x]);
                        assert!(
                            (got - average).abs() <= 1.5,
                            "case {case}: {size}x{size} sample {x},{y} is {got}, \
                             the full transform's average {average}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_covering_reduction_is_the_smallest_still_as_large_as_wanted() {
        assert_eq!(
            Reduction::covering(2560, 1440, (300, 160)),
            Reduction::Eighth
        );
        assert_eq!(
            Reduction::covering(2560, 1440, (321, 160)),
            Reduction::Quarter
        );
        assert_eq!(
            Reduction::covering(2560, 1440, (640, 360)),
            Reduction::Quarter
        );
        assert_eq!(
            Reduction::covering(2560, 1440, (1280, 721)),
            Reduction::Full
        );
        assert_eq!(
            Reduction::covering(2560, 1440, (1280, 720)),
            Reduction::Half
        );
        assert_eq!(Reduction::covering(100, 50, (4000, 4000)), Reduction::Full);
        assert_eq!(Reduction::Eighth.size(75, 53), (10, 7));
    }
}

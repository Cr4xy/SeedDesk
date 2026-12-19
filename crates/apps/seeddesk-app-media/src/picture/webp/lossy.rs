//! Lossy WebP (VP8 intra frame, RFC 6386) decoder using bit-exact integer arithmetic and RFC
//! tables. Interpolates chroma like libwebp's default upsampler and converts with fixed-point
//! BT.601 to match browsers and Pillow.

use super::{damaged, Backing};
use crate::picture::scratch::{Raster, Scratch};
use crate::picture::Unreadable;

pub(super) fn size(data: &[u8]) -> Result<(u32, u32), Unreadable> {
    let tag = Tag::read(data)?;
    Ok((tag.width, tag.height))
}

/// One decoded frame: its three planes, each as wide as the whole
/// macroblocks that cover the picture, of which the top left
/// `width` by `height` is the picture.
pub(super) struct Frame {
    width: usize,
    height: usize,
    luma: Backing<u8>,
    blue: Backing<u8>,
    red: Backing<u8>,
    luma_stride: usize,
    chroma_stride: usize,
}

/// Decodes one lossy frame into macroblock-rounded planes; caller must already check size() against
/// limits. Errors if truncated, inconsistent, or not a key frame.
pub(super) fn decode(data: &[u8]) -> Result<Frame, Unreadable> {
    decode_with(data, None)
}

pub(super) fn decode_with(data: &[u8], scratch: Option<&Scratch>) -> Result<Frame, Unreadable> {
    let tag = Tag::read(data)?;
    let after_header = data.get(TAG_LENGTH..).unwrap_or_default();
    let first = after_header
        .get(..tag.first_partition)
        .ok_or(Unreadable::Truncated)?;
    let mut modes = BoolDecoder::new(first);
    let header = Header::read(&mut modes);
    let mut tokens = token_partitions(
        after_header.get(tag.first_partition..).unwrap_or_default(),
        header.partitions,
    )?;
    let (width, height) = (tag.width as usize, tag.height as usize);
    if width == 0 || height == 0 {
        return Err(damaged("its lossy picture has no pixels"));
    }
    let (across, down) = (width.div_ceil(16), height.div_ceil(16));
    let mut frame = Frame {
        width,
        height,
        luma: Backing::new(across * 16 * down * 16, 0, scratch)?,
        blue: Backing::new(across * 8 * down * 8, 0, scratch)?,
        red: Backing::new(across * 8 * down * 8, 0, scratch)?,
        luma_stride: across * 16,
        chroma_stride: across * 8,
    };
    let mut above_modes = Backing::new(across * 4, B_DC, scratch)?;
    let mut above_nonzero = Backing::new(across, 0_u16, scratch)?;
    let mut filters = Backing::new(across * down, 0_u32, scratch)?;
    let partition_mask = tokens.len() - 1;
    for mb_y in 0..down {
        let mut left_modes = [B_DC; 4];
        let mut left_nonzero = NonZero::default();
        let partition = tokens
            .get_mut(mb_y & partition_mask)
            .ok_or_else(|| damaged("its lossy picture lost a partition"))?;
        for mb_x in 0..across {
            let mut top_modes = [B_DC; 4];
            above_modes.read(mb_x * 4, &mut top_modes)?;
            let block = Macroblock::read(&mut modes, &header, &mut top_modes, &mut left_modes);
            above_modes.write(mb_x * 4, &top_modes)?;
            let mut top_nonzero = NonZero::unpack(above_nonzero.get(mb_x)?);
            let mut coefficients = [0_i16; 384];
            let coded = if block.skip {
                top_nonzero.clear(block.split);
                left_nonzero.clear(block.split);
                false
            } else {
                read_residuals(
                    partition,
                    &header,
                    &block,
                    &mut top_nonzero,
                    &mut left_nonzero,
                    &mut coefficients,
                )
            };
            above_nonzero.set(mb_x, top_nonzero.pack())?;
            frame.reconstruct(mb_x, mb_y, &block, &coefficients)?;
            let mut filter = header.filters[block.segment][usize::from(block.split)];
            filter.inner |= coded;
            filters.set(mb_y * across + mb_x, filter.pack())?;
            if partition.overran() {
                return Err(Unreadable::Truncated);
            }
        }
        if modes.overran() {
            return Err(Unreadable::Truncated);
        }
    }
    if header.filtered {
        frame.filter(&filters, header.simple_filter)?;
    }
    Ok(frame)
}

impl Frame {
    /// Writes opaque pixels into `out` (`width * height`). Interpolates chroma with 9/3/3/1
    /// sixteenths in two rounding steps like libwebp's default upsampler, avoiding stair-stepping
    /// on coloured edges.
    pub(super) fn write_argb(&self, out: &mut [u32]) -> Result<(), Unreadable> {
        self.argb_spans(|x, y, span| {
            let start = y * self.width + x;
            out.get_mut(start..start + span.len())
                .ok_or_else(|| damaged("its lossy output is smaller than its picture"))?
                .copy_from_slice(span);
            Ok(())
        })
    }

    pub(super) fn write_indexed(
        &self,
        out: &Raster,
        left: u32,
        top: u32,
        alpha: Option<&Backing<u8>>,
    ) -> Result<(), Unreadable> {
        self.argb_spans(|x, y, span| {
            if let Some(alpha) = alpha {
                let mut values = [0; 256];
                alpha.read(y * self.width + x, &mut values[..span.len()])?;
                for (pixel, alpha) in span.iter_mut().zip(values) {
                    *pixel = (*pixel & 0x00ff_ffff) | (u32::from(alpha) << 24);
                }
            }
            out.write_span(top + y as u32, left + x as u32, span)
        })
    }

    /// Convert a bounded span at a time, retaining the exact interpolation
    /// order while sharing each indexed plane read across neighbouring pixels.
    fn argb_spans(
        &self,
        mut write: impl FnMut(usize, usize, &mut [u32]) -> Result<(), Unreadable>,
    ) -> Result<(), Unreadable> {
        let chroma_width = self.width.div_ceil(2);
        let chroma_height = self.height.div_ceil(2);
        let mut span = [0; 256];
        let mut luma = [0; 256];
        let mut blue_near = [0; 130];
        let mut blue_far = [0; 130];
        let mut red_near = [0; 130];
        let mut red_far = [0; 130];
        for y in 0..self.height {
            let (near_row, far_row) = neighbours(y, chroma_height);
            for x in (0..self.width).step_by(span.len()) {
                let count = span.len().min(self.width - x);
                let first = (x / 2).saturating_sub(1);
                let last = ((x + count - 1) / 2 + 1).min(chroma_width - 1);
                let samples = last - first + 1;
                self.luma
                    .read(y * self.luma_stride + x, &mut luma[..count])?;
                for (plane, row, target) in [
                    (&self.blue, near_row, &mut blue_near),
                    (&self.blue, far_row, &mut blue_far),
                    (&self.red, near_row, &mut red_near),
                    (&self.red, far_row, &mut red_far),
                ] {
                    plane.read(row * self.chroma_stride + first, &mut target[..samples])?;
                }
                for (offset, pixel) in span[..count].iter_mut().enumerate() {
                    let (near, far) = neighbours(x + offset, chroma_width);
                    let sample = |near_row: &[u8], far_row: &[u8]| {
                        interpolate(
                            i32::from(near_row[near - first]),
                            i32::from(near_row[far - first]),
                            i32::from(far_row[near - first]),
                            i32::from(far_row[far - first]),
                        )
                    };
                    *pixel = colour(
                        i32::from(luma[offset]),
                        sample(&blue_near, &blue_far),
                        sample(&red_near, &red_far),
                    );
                }
                write(x, y, &mut span[..count])?;
            }
        }
        Ok(())
    }

    fn reconstruct(
        &mut self,
        mb_x: usize,
        mb_y: usize,
        block: &Macroblock,
        coefficients: &[i16; 384],
    ) -> Result<(), Unreadable> {
        let across = self.luma_stride / 16;
        let mut luma = [0_u8; LUMA_WORK * 17];
        edges(
            &self.luma,
            self.luma_stride,
            16,
            mb_x,
            mb_y,
            &mut luma,
            LUMA_WORK,
        )?;
        // Above-right context: bottom row of the above-right macroblock, the last above pixel
        // repeated 4 times at the right edge, or 127 on the top row. All right-column sub-blocks
        // reuse these 4 pixels because the macroblock to the right is not decoded yet.
        if mb_y > 0 {
            let above = (mb_y * 16 - 1) * self.luma_stride + mb_x * 16;
            let right: [u8; 4] = if mb_x + 1 < across {
                let mut right = [127; 4];
                self.luma.read(above + 16, &mut right)?;
                right
            } else {
                [self.luma.get(above + 15)?; 4]
            };
            luma[17..21].copy_from_slice(&right);
        }
        for row in [4, 8, 12] {
            luma.copy_within(17..21, row * LUMA_WORK + 17);
        }
        match block.luma {
            Luma::Whole(mode) => {
                predict_whole(&mut luma, LUMA_WORK, 16, mode, mb_x > 0, mb_y > 0);
                for (index, residual) in coefficients[..256].as_chunks::<16>().0.iter().enumerate()
                {
                    let origin = (1 + 4 * (index / 4)) * LUMA_WORK + 1 + 4 * (index % 4);
                    add_residual(&mut luma, LUMA_WORK, origin, residual);
                }
            }
            Luma::Split(modes) => {
                for (index, (residual, mode)) in coefficients[..256]
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .zip(modes)
                    .enumerate()
                {
                    let origin = (1 + 4 * (index / 4)) * LUMA_WORK + 1 + 4 * (index % 4);
                    predict_sub_block(&mut luma, LUMA_WORK, origin, mode);
                    add_residual(&mut luma, LUMA_WORK, origin, residual);
                }
            }
        }
        store(
            &mut self.luma,
            self.luma_stride,
            16,
            mb_x,
            mb_y,
            &luma,
            LUMA_WORK,
        )?;

        for (plane, residuals) in [
            (&mut self.blue, &coefficients[256..320]),
            (&mut self.red, &coefficients[320..384]),
        ] {
            let mut chroma = [0_u8; CHROMA_WORK * 9];
            edges(
                plane,
                self.chroma_stride,
                8,
                mb_x,
                mb_y,
                &mut chroma,
                CHROMA_WORK,
            )?;
            predict_whole(
                &mut chroma,
                CHROMA_WORK,
                8,
                block.chroma,
                mb_x > 0,
                mb_y > 0,
            );
            for (index, residual) in residuals.as_chunks::<16>().0.iter().enumerate() {
                let origin = (1 + 4 * (index / 2)) * CHROMA_WORK + 1 + 4 * (index % 2);
                add_residual(&mut chroma, CHROMA_WORK, origin, residual);
            }
            store(
                plane,
                self.chroma_stride,
                8,
                mb_x,
                mb_y,
                &chroma,
                CHROMA_WORK,
            )?;
        }
        Ok(())
    }

    /// Must run after the whole frame is decoded; intra prediction reads unfiltered pixels.
    fn filter(&mut self, filters: &Backing<u32>, simple: bool) -> Result<(), Unreadable> {
        let across = self.luma_stride / 16;
        for index in 0..filters.len() {
            let filter = Filter::unpack(filters.get(index)?);
            if filter.limit == 0 {
                continue;
            }
            let (mb_x, mb_y) = (index % across, index / across);
            let luma = Plane {
                stride: self.luma_stride,
                left: mb_x * 16,
                top: mb_y * 16,
                size: 16,
            };
            let chroma = Plane {
                stride: self.chroma_stride,
                left: mb_x * 8,
                top: mb_y * 8,
                size: 8,
            };
            if simple {
                if mb_x > 0 {
                    luma.edge(&mut self.luma, Edge::Left, |pixels, at, step| {
                        simple_edge(pixels, at, step, filter.limit + 4);
                    })?;
                }
                if filter.inner {
                    for offset in [4, 8, 12] {
                        luma.edge(&mut self.luma, Edge::Column(offset), |pixels, at, step| {
                            simple_edge(pixels, at, step, filter.limit);
                        })?;
                    }
                }
                if mb_y > 0 {
                    luma.edge(&mut self.luma, Edge::Top, |pixels, at, step| {
                        simple_edge(pixels, at, step, filter.limit + 4);
                    })?;
                }
                if filter.inner {
                    for offset in [4, 8, 12] {
                        luma.edge(&mut self.luma, Edge::Row(offset), |pixels, at, step| {
                            simple_edge(pixels, at, step, filter.limit);
                        })?;
                    }
                }
                continue;
            }
            let macroblock_edge = |pixels: &mut [u8], at: usize, step: usize| {
                normal_edge(pixels, at, step, &filter, true);
            };
            let inner_edge = |pixels: &mut [u8], at: usize, step: usize| {
                normal_edge(pixels, at, step, &filter, false);
            };
            if mb_x > 0 {
                luma.edge(&mut self.luma, Edge::Left, macroblock_edge)?;
                chroma.edge(&mut self.blue, Edge::Left, macroblock_edge)?;
                chroma.edge(&mut self.red, Edge::Left, macroblock_edge)?;
            }
            if filter.inner {
                for offset in [4, 8, 12] {
                    luma.edge(&mut self.luma, Edge::Column(offset), inner_edge)?;
                }
                chroma.edge(&mut self.blue, Edge::Column(4), inner_edge)?;
                chroma.edge(&mut self.red, Edge::Column(4), inner_edge)?;
            }
            if mb_y > 0 {
                luma.edge(&mut self.luma, Edge::Top, macroblock_edge)?;
                chroma.edge(&mut self.blue, Edge::Top, macroblock_edge)?;
                chroma.edge(&mut self.red, Edge::Top, macroblock_edge)?;
            }
            if filter.inner {
                for offset in [4, 8, 12] {
                    luma.edge(&mut self.luma, Edge::Row(offset), inner_edge)?;
                }
                chroma.edge(&mut self.blue, Edge::Row(4), inner_edge)?;
                chroma.edge(&mut self.red, Edge::Row(4), inner_edge)?;
            }
        }
        Ok(())
    }
}

/// Returns `(near, far)` chroma sample indices bracketing luma `at` along one axis (even pairs with
/// previous sample, odd with next, clamped inside the plane).
fn neighbours(at: usize, samples: usize) -> (usize, usize) {
    let near = at / 2;
    let far = if at.is_multiple_of(2) {
        near.saturating_sub(1)
    } else {
        (near + 1).min(samples.saturating_sub(1))
    };
    (near, far)
}

/// `(9 * near + 3 * across + 3 * down + far) / 16`, rounded in the two steps
/// libwebp's upsampler takes: the diagonal average first, then its mean with
/// the nearest sample.
const fn interpolate(near: i32, across: i32, down: i32, far: i32) -> i32 {
    let diagonal = (near + 3 * across + 3 * down + far + 8) >> 3;
    (diagonal + near) >> 1
}

/// BT.601 YUV->RGB in 14-bit fixed point (luma 16..235 scaled by 255/219; chroma 1.402, 0.344,
/// 0.714, 1.772 scaled by 255/224). Products are scaled to 1/64 and offsets fold in -16, -128, and
/// rounding so each channel is one shift and clamp.
fn colour(luma: i32, blue: i32, red: i32) -> u32 {
    let luma = (luma * 19_077) >> 8;
    let channel = |value: i32| (value >> 6).clamp(0, 255) as u32;
    let r = channel(luma + ((red * 26_149) >> 8) - 14_234);
    let g = channel(luma - ((blue * 6_419) >> 8) - ((red * 13_320) >> 8) + 8_708);
    let b = channel(luma + ((blue * 33_050) >> 8) - 17_685);
    0xff00_0000 | (r << 16) | (g << 8) | b // theme-ratchet: content
}

/// The three bytes in front of every VP8 frame, and the seven more a key
/// frame adds.
const TAG_LENGTH: usize = 10;

struct Tag {
    first_partition: usize,
    width: u32,
    height: u32,
}

impl Tag {
    fn read(data: &[u8]) -> Result<Self, Unreadable> {
        let header = data.get(..TAG_LENGTH).ok_or(Unreadable::Truncated)?;
        let bits =
            u32::from(header[0]) | (u32::from(header[1]) << 8) | (u32::from(header[2]) << 16);
        if bits & 1 != 0 {
            return Err(damaged("its lossy picture is not a key frame"));
        }
        let version = (bits >> 1) & 7;
        if version > 3 {
            return Err(Unreadable::Unsupported(format!(
                "version {version} of the lossy format"
            )));
        }
        if header[3..6] != [0x9d, 0x01, 0x2a] {
            return Err(damaged(
                "its lossy picture lacks the start code of a key frame",
            ));
        }
        // Top 2 bits of 16-bit dimensions are display-scaling flags ignored by still decoders.
        let edge = |low: u8, high: u8| u32::from(u16::from_le_bytes([low, high]) & 0x3fff);
        Ok(Self {
            first_partition: (bits >> 5) as usize,
            width: edge(header[6], header[7]),
            height: edge(header[8], header[9]),
        })
    }
}

/// The token partitions after the first: their sizes, three bytes each,
/// for every partition but the last, which takes whatever follows.
fn token_partitions(data: &[u8], count: usize) -> Result<Vec<BoolDecoder<'_>>, Unreadable> {
    let sizes_length = 3 * (count - 1);
    let sizes = data.get(..sizes_length).ok_or(Unreadable::Truncated)?;
    let mut rest = data.get(sizes_length..).unwrap_or_default();
    let mut partitions = Vec::with_capacity(count);
    for size in sizes.as_chunks::<3>().0 {
        let size =
            usize::from(size[0]) | (usize::from(size[1]) << 8) | (usize::from(size[2]) << 16);
        if size > rest.len() {
            return Err(Unreadable::Truncated);
        }
        let (partition, after) = rest.split_at(size);
        partitions.push(BoolDecoder::new(partition));
        rest = after;
    }
    if rest.is_empty() {
        return Err(Unreadable::Truncated);
    }
    partitions.push(BoolDecoder::new(rest));
    Ok(partitions)
}

/// RFC 6386 section 7 boolean entropy decoder (`value` left-aligned, top byte is split window,
/// `bits` counts loaded bits). Reads zero past EOF like the RFC, but counts overread zeros to
/// reject truncated frames.
struct BoolDecoder<'a> {
    bytes: &'a [u8],
    next: usize,
    value: u64,
    bits: i32,
    range: u32,
    invented: usize,
}

impl<'a> BoolDecoder<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        let mut decoder = Self {
            bytes,
            next: 0,
            value: 0,
            bits: -8,
            range: 255,
            invented: 0,
        };
        decoder.fill();
        decoder
    }

    fn fill(&mut self) {
        while self.bits <= 48 {
            let Some(&byte) = self.bytes.get(self.next) else {
                break;
            };
            self.value |= u64::from(byte) << (48 - self.bits);
            self.next += 1;
            self.bits += 8;
        }
        if self.bits < 0 {
            self.invented += 1;
            self.bits += 8;
        }
    }

    /// One bit that is a one with probability `(256 - probability) / 256`.
    fn bit(&mut self, probability: u8) -> bool {
        if self.bits < 0 {
            self.fill();
        }
        let split = 1 + (((self.range - 1) * u32::from(probability)) >> 8);
        let big_split = u64::from(split) << 56;
        let one = self.value >= big_split;
        if one {
            self.range -= split;
            self.value -= big_split;
        } else {
            self.range = split;
        }
        let shift = self.range.leading_zeros() - 24;
        self.range <<= shift;
        self.value <<= shift;
        self.bits -= shift as i32;
        one
    }

    fn flag(&mut self) -> bool {
        self.bit(128)
    }

    fn literal(&mut self, count: u32) -> i32 {
        (0..count).fold(0, |value, _| (value << 1) | i32::from(self.flag()))
    }

    fn optional_signed(&mut self, count: u32) -> i32 {
        if !self.flag() {
            return 0;
        }
        let magnitude = self.literal(count);
        if self.flag() {
            -magnitude
        } else {
            magnitude
        }
    }

    /// One leaf of a tree in the RFC's form: pairs of entries, a positive
    /// entry the index of the next pair and any other the negated leaf.
    fn tree(&mut self, tree: &[i8], probabilities: &[u8]) -> u8 {
        let mut index = 0;
        loop {
            let probability = probabilities.get(index / 2).copied().unwrap_or(128);
            let next = tree
                .get(index + usize::from(self.bit(probability)))
                .copied()
                .unwrap_or(0);
            if next <= 0 {
                return next.unsigned_abs();
            }
            index = next as usize;
        }
    }

    /// Check window start only; unread trailing bytes may sit in the shift register at frame end.
    fn overran(&self) -> bool {
        let loaded = 8 * (self.next + self.invented);
        let window = loaded.saturating_sub(usize::try_from(self.bits + 8).unwrap_or(0));
        window > 8 * self.bytes.len()
    }
}

/// The coefficient probabilities: by plane type, band, context, and node of
/// the token tree.
type Probabilities = [[[[u8; 11]; 3]; 8]; 4];

#[derive(Clone, Copy, Default)]
struct Quantizer {
    y_dc: i32,
    y_ac: i32,
    y2_dc: i32,
    y2_ac: i32,
    uv_dc: i32,
    uv_ac: i32,
}

/// How hard the loop filter works on one macroblock. A `limit` of nought
/// leaves the macroblock alone.
#[derive(Clone, Copy)]
struct Filter {
    /// Twice the filter level plus `interior`: how large a step across a
    /// sub-block edge may be and still be smoothed. Macroblock edges allow
    /// four more.
    limit: i32,
    /// How large a step between two pixels on one side of an edge may be.
    interior: i32,
    /// Above how large a step next to the edge it counts as a real edge,
    /// which is filtered more gently.
    variance: i32,
    inner: bool,
}

impl Filter {
    fn pack(self) -> u32 {
        self.limit as u32
            | ((self.interior as u32) << 8)
            | ((self.variance as u32) << 16)
            | (u32::from(self.inner) << 24)
    }

    fn unpack(value: u32) -> Self {
        Self {
            limit: (value & 255) as i32,
            interior: ((value >> 8) & 255) as i32,
            variance: ((value >> 16) & 255) as i32,
            inner: value >> 24 != 0,
        }
    }

    const NONE: Self = Self {
        limit: 0,
        interior: 0,
        variance: 0,
        inner: false,
    };
}

struct Header {
    /// The probabilities of the segment tree, when every macroblock names
    /// its segment.
    segment_map: Option<[u8; 3]>,
    quantizers: [Quantizer; 4],
    /// By segment, and by whether the macroblock is predicted whole or in
    /// sub-blocks.
    filters: [[Filter; 2]; 4],
    filtered: bool,
    simple_filter: bool,
    partitions: usize,
    probabilities: Probabilities,
    skip_probability: Option<u8>,
}

impl Header {
    fn read(d: &mut BoolDecoder<'_>) -> Self {
        let _colour_space = d.flag();
        let _clamping_optional = d.flag();
        let mut segment_map = None;
        let mut segmented = false;
        // Without segment data, segment values are absolute and nought,
        // as libwebp starts them.
        let mut absolute = true;
        let mut segment_quantizers = [0; 4];
        let mut segment_levels = [0; 4];
        if d.flag() {
            segmented = true;
            let update_map = d.flag();
            if d.flag() {
                absolute = d.flag();
                for quantizer in &mut segment_quantizers {
                    *quantizer = d.optional_signed(7);
                }
                for level in &mut segment_levels {
                    *level = d.optional_signed(6);
                }
            }
            if update_map {
                let mut probabilities = [255; 3];
                for probability in &mut probabilities {
                    if d.flag() {
                        *probability = d.literal(8) as u8;
                    }
                }
                segment_map = Some(probabilities);
            }
        }
        let simple_filter = d.flag();
        let frame_level = d.literal(6);
        let sharpness = d.literal(3);
        // Four deltas by reference frame and four by prediction mode, of
        // which a key frame uses the first of each: the one for intra
        // prediction, and the one for prediction in sub-blocks.
        let mut reference_deltas = [0; 4];
        let mut mode_deltas = [0; 4];
        let deltas = d.flag();
        if deltas && d.flag() {
            for delta in reference_deltas.iter_mut().chain(&mut mode_deltas) {
                *delta = d.optional_signed(6);
            }
        }
        let (intra_delta, sub_block_delta) = (reference_deltas[0], mode_deltas[0]);
        let partitions = 1 << d.literal(2);

        let base = d.literal(7);
        let y_dc = d.optional_signed(4);
        let y2_dc = d.optional_signed(4);
        let y2_ac = d.optional_signed(4);
        let uv_dc = d.optional_signed(4);
        let uv_ac = d.optional_signed(4);
        let mut quantizers = [Quantizer::default(); 4];
        for (segment, quantizer) in quantizers.iter_mut().enumerate() {
            let index = match (segmented, absolute) {
                (false, _) => base,
                (true, true) => segment_quantizers[segment],
                (true, false) => base + segment_quantizers[segment],
            };
            let dc = |delta: i32| DC_FACTORS[(index + delta).clamp(0, 127) as usize];
            let ac = |delta: i32| AC_FACTORS[(index + delta).clamp(0, 127) as usize];
            *quantizer = Quantizer {
                y_dc: dc(y_dc),
                y_ac: ac(0),
                y2_dc: dc(y2_dc) * 2,
                y2_ac: (ac(y2_ac) * 155 / 100).max(8),
                uv_dc: dc(uv_dc).min(132),
                uv_ac: ac(uv_ac),
            };
        }

        let mut filters = [[Filter::NONE; 2]; 4];
        for (segment, filters) in filters.iter_mut().enumerate() {
            let base = match (segmented, absolute) {
                (false, _) => frame_level,
                (true, true) => segment_levels[segment],
                (true, false) => frame_level + segment_levels[segment],
            };
            for (split, filter) in filters.iter_mut().enumerate() {
                let mut level = base;
                if deltas {
                    level += intra_delta;
                    if split == 1 {
                        level += sub_block_delta;
                    }
                }
                let level = level.clamp(0, 63);
                if level == 0 {
                    continue;
                }
                let mut interior = level;
                if sharpness > 0 {
                    interior >>= if sharpness > 4 { 2 } else { 1 };
                    interior = interior.min(9 - sharpness);
                }
                let interior = interior.max(1);
                *filter = Filter {
                    limit: 2 * level + interior,
                    interior,
                    variance: match level {
                        40.. => 2,
                        15..=39 => 1,
                        _ => 0,
                    },
                    inner: split == 1,
                };
            }
        }

        let _refresh_probabilities = d.flag();
        let mut probabilities = DEFAULT_PROBABILITIES;
        for (plane, updates) in probabilities.iter_mut().zip(&UPDATE_PROBABILITIES) {
            for (band, updates) in plane.iter_mut().zip(updates) {
                for (context, updates) in band.iter_mut().zip(updates) {
                    for (probability, &update) in context.iter_mut().zip(updates) {
                        if d.bit(update) {
                            *probability = d.literal(8) as u8;
                        }
                    }
                }
            }
        }
        let skip_probability = d.flag().then(|| d.literal(8) as u8);
        Self {
            segment_map,
            quantizers,
            filters,
            // frame_level == 0 disables all loop filtering regardless of segment levels (matches
            // libvpx/libwebp).
            filtered: frame_level > 0,
            simple_filter,
            partitions,
            probabilities,
            skip_probability,
        }
    }
}

#[derive(Clone, Copy)]
enum Luma {
    Whole(u8),
    Split([u8; 16]),
}

struct Macroblock {
    segment: usize,
    skip: bool,
    split: bool,
    luma: Luma,
    chroma: u8,
}

impl Macroblock {
    /// Reads one macroblock's header. `above` and `left` are the sub-block
    /// modes along its top and left edges, which the probabilities of its own
    /// sub-block modes depend on, and which it replaces with its own.
    fn read(
        d: &mut BoolDecoder<'_>,
        header: &Header,
        above: &mut [u8],
        left: &mut [u8; 4],
    ) -> Self {
        let segment = match header.segment_map {
            Some(probabilities) => usize::from(d.tree(&SEGMENT_TREE, &probabilities)),
            None => 0,
        };
        let skip = header
            .skip_probability
            .is_some_and(|probability| d.bit(probability));
        let mode = d.tree(&LUMA_TREE, &LUMA_PROBABILITIES);
        let luma = if mode == B_PRED {
            let mut modes = [B_DC; 16];
            for (index, mode) in modes.iter_mut().enumerate() {
                let (x, y) = (index % 4, index / 4);
                let above_mode = usize::from(above.get(x).copied().unwrap_or(B_DC));
                let left_mode = usize::from(left[y]);
                let probabilities = SUB_BLOCK_PROBABILITIES
                    .get(above_mode)
                    .and_then(|row| row.get(left_mode))
                    .unwrap_or(&SUB_BLOCK_PROBABILITIES[0][0]);
                *mode = d.tree(&SUB_BLOCK_TREE, probabilities);
                if let Some(above) = above.get_mut(x) {
                    *above = *mode;
                }
                left[y] = *mode;
            }
            Luma::Split(modes)
        } else {
            // A macroblock predicted whole stands, for its neighbours'
            // contexts, for sub-blocks all predicted the same way.
            let implied = match mode {
                V_PRED => B_VE,
                H_PRED => B_HE,
                TM_PRED => B_TM,
                _ => B_DC,
            };
            above.fill(implied);
            left.fill(implied);
            Luma::Whole(mode)
        };
        let chroma = d.tree(&CHROMA_TREE, &CHROMA_PROBABILITIES);
        Self {
            segment,
            skip,
            split: matches!(luma, Luma::Split(_)),
            luma,
            chroma,
        }
    }
}

/// Which of a macroblock's 4×4 blocks along one edge had coefficients:
/// the context the next blocks' first token is read in.
#[derive(Clone, Copy, Default)]
struct NonZero {
    luma: [bool; 4],
    blue: [bool; 2],
    red: [bool; 2],
    dc: bool,
}

impl NonZero {
    fn pack(self) -> u16 {
        self.luma
            .into_iter()
            .chain(self.blue)
            .chain(self.red)
            .chain([self.dc])
            .enumerate()
            .fold(0, |bits, (index, value)| bits | (u16::from(value) << index))
    }

    fn unpack(bits: u16) -> Self {
        Self {
            luma: [0, 1, 2, 3].map(|index| bits & (1 << index) != 0), // theme-ratchet: content
            blue: [4, 5].map(|index| bits & (1 << index) != 0),
            red: [6, 7].map(|index| bits & (1 << index) != 0),
            dc: bits & 256 != 0,
        }
    }

    /// A macroblock with no coefficients clears its edge, except for the
    /// DC block a macroblock of sub-blocks does not have.
    fn clear(&mut self, split: bool) {
        let dc = self.dc;
        *self = Self::default();
        if split {
            self.dc = dc;
        }
    }
}

/// Reads dequantized coefficients into `coefficients` (16 luma, 4 U, 4 V blocks of 16 in natural
/// order). Returns whether any block has a nonzero coefficient, which controls inner-edge loop
/// filtering.
fn read_residuals(
    d: &mut BoolDecoder<'_>,
    header: &Header,
    block: &Macroblock,
    above: &mut NonZero,
    left: &mut NonZero,
    coefficients: &mut [i16; 384],
) -> bool {
    let quantizer = header
        .quantizers
        .get(block.segment)
        .copied()
        .unwrap_or_default();
    let probabilities = &header.probabilities;
    let mut coded = false;
    let (first, luma_type) = if block.split {
        (0, 3)
    } else {
        let mut dc = [0_i16; 16];
        let context = usize::from(above.dc) + usize::from(left.dc);
        let end = read_block(
            d,
            &probabilities[1],
            context,
            0,
            (quantizer.y2_dc, quantizer.y2_ac),
            &mut dc,
        );
        above.dc = end > 0;
        left.dc = end > 0;
        for (luma, value) in coefficients
            .as_chunks_mut::<16>()
            .0
            .iter_mut()
            .zip(inverse_walsh(&dc))
        {
            luma[0] = value;
        }
        (1, 0)
    };
    for (index, luma) in coefficients[..256]
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .enumerate()
    {
        let (x, y) = (index % 4, index / 4);
        let context = usize::from(above.luma[x]) + usize::from(left.luma[y]);
        let end = read_block(
            d,
            &probabilities[luma_type],
            context,
            first,
            (quantizer.y_dc, quantizer.y_ac),
            luma,
        );
        above.luma[x] = end > first;
        left.luma[y] = end > first;
        coded |= end > 1 || luma[0] != 0;
    }
    for (plane, offset) in [(0, 256), (1, 320)] {
        for index in 0..4 {
            let (x, y) = (index % 2, index / 2);
            let (above, left) = if plane == 0 {
                (&mut above.blue[x], &mut left.blue[y])
            } else {
                (&mut above.red[x], &mut left.red[y])
            };
            let chroma = &mut coefficients[offset + 16 * index..offset + 16 * index + 16];
            let end = read_block(
                d,
                &probabilities[2],
                usize::from(*above) + usize::from(*left),
                0,
                (quantizer.uv_dc, quantizer.uv_ac),
                chroma,
            );
            *above = end > 0;
            *left = end > 0;
            coded |= end > 1 || chroma[0] != 0;
        }
    }
    coded
}

/// Reads one 4x4 block's tokens from `first` onward, storing dequantized `(DC, AC)` values. Returns
/// `first` if empty, else `last + 1` (up to 16), matching RFC/libwebp next-block context.
fn read_block(
    d: &mut BoolDecoder<'_>,
    bands: &[[[u8; 11]; 3]; 8],
    context: usize,
    first: usize,
    (dc, ac): (i32, i32),
    block: &mut [i16],
) -> usize {
    let probabilities = |at: usize, context: usize| &bands[usize::from(BANDS[at])][context];
    let mut at = first;
    let mut node = probabilities(at, context);
    if !d.bit(node[0]) {
        return first;
    }
    loop {
        // A run of zeros, after which the block cannot end at once.
        while !d.bit(node[1]) {
            at += 1;
            if at == 16 {
                return 16;
            }
            node = probabilities(at, 0);
        }
        let (magnitude, next) = if d.bit(node[2]) {
            (large_token(d, node), 2)
        } else {
            (1, 1)
        };
        let value = if d.flag() { -magnitude } else { magnitude };
        let factor = if at > 0 { ac } else { dc };
        if let Some(slot) = block.get_mut(usize::from(ZIGZAG[at])) {
            // Intentionally wrap to i16 on overflow in hostile streams, matching other VP8
            // decoders.
            *slot = (value * factor) as i16;
        }
        at += 1;
        if at == 16 {
            return 16;
        }
        node = probabilities(at, next);
        if !d.bit(node[0]) {
            return at;
        }
    }
}

/// A token of two or more: the rest of the token tree past "one", and the
/// extra bits of the six categories of larger values.
fn large_token(d: &mut BoolDecoder<'_>, node: &[u8; 11]) -> i32 {
    if !d.bit(node[3]) {
        if !d.bit(node[4]) {
            2
        } else {
            3 + i32::from(d.bit(node[5]))
        }
    } else if !d.bit(node[6]) {
        if !d.bit(node[7]) {
            5 + i32::from(d.bit(159))
        } else {
            let high = i32::from(d.bit(165));
            let low = i32::from(d.bit(145));
            7 + 2 * high + low
        }
    } else {
        let high = d.bit(node[8]);
        let low = d.bit(node[9 + usize::from(high)]);
        let category = 2 * usize::from(high) + usize::from(low);
        let extra = EXTRA_BITS[category].iter().fold(0, |value, &probability| {
            2 * value + i32::from(d.bit(probability))
        });
        EXTRA_BASE[category] + extra
    }
}

/// The inverse Walsh–Hadamard transform of RFC 6386 section 14.3: the DC
/// terms of the sixteen luma blocks of a macroblock predicted whole.
fn inverse_walsh(input: &[i16; 16]) -> [i16; 16] {
    let mut columns = [0_i32; 16];
    #[allow(clippy::needless_range_loop)]
    for column in 0..4 {
        let at = |row: usize| i32::from(input[row * 4 + column]);
        let (a, b) = (at(0) + at(3), at(1) + at(2));
        let (c, d) = (at(1) - at(2), at(0) - at(3));
        columns[column] = a + b;
        columns[4 + column] = c + d;
        columns[8 + column] = a - b;
        columns[12 + column] = d - c;
    }
    let mut output = [0_i16; 16];
    for (row, out) in columns
        .as_chunks::<4>()
        .0
        .iter()
        .zip(output.as_chunks_mut::<4>().0.iter_mut())
    {
        let (a, b) = (row[0] + row[3], row[1] + row[2]);
        let (c, d) = (row[1] - row[2], row[0] - row[3]);
        out[0] = ((a + b + 3) >> 3) as i16;
        out[1] = ((c + d + 3) >> 3) as i16;
        out[2] = ((a - b + 3) >> 3) as i16;
        out[3] = ((d - c + 3) >> 3) as i16;
    }
    output
}

/// The inverse transform of RFC 6386 section 14.4, columns first: the
/// residual of one 4×4 block, row by row.
fn inverse_transform(input: &[i16]) -> [[i32; 4]; 4] {
    // cos(π/8)·√2 − 1 and sin(π/8)·√2, as fractions of 65536.
    let cosine = |value: i32| value + ((i64::from(value) * 20_091) >> 16) as i32;
    let sine = |value: i32| ((i64::from(value) * 35_468) >> 16) as i32;
    let mut columns = [[0_i32; 4]; 4];
    #[allow(clippy::needless_range_loop)]
    for column in 0..4 {
        let at = |row: usize| i32::from(input.get(row * 4 + column).copied().unwrap_or(0));
        let (a, b) = (at(0) + at(2), at(0) - at(2));
        let c = sine(at(1)) - cosine(at(3));
        let d = cosine(at(1)) + sine(at(3));
        columns[0][column] = a + d;
        columns[1][column] = b + c;
        columns[2][column] = b - c;
        columns[3][column] = a - d;
    }
    columns.map(|row| {
        let (a, b) = (row[0] + row[2], row[0] - row[2]);
        let c = sine(row[1]) - cosine(row[3]);
        let d = cosine(row[1]) + sine(row[3]);
        [
            (a + d + 4) >> 3,
            (b + c + 4) >> 3,
            (b - c + 4) >> 3,
            (a - d + 4) >> 3,
        ]
    })
}

fn add_residual(work: &mut [u8], stride: usize, origin: usize, coefficients: &[i16]) {
    if coefficients.iter().all(|value| *value == 0) {
        return;
    }
    let residual = if coefficients.iter().skip(1).all(|value| *value == 0) {
        [[(i32::from(coefficients[0]) + 4) >> 3; 4]; 4]
    } else {
        inverse_transform(coefficients)
    };
    for (row, residual) in residual.iter().enumerate() {
        let start = origin + row * stride;
        if let Some(pixels) = work.get_mut(start..start + 4) {
            for (pixel, delta) in pixels.iter_mut().zip(residual) {
                *pixel = (i32::from(*pixel) + delta).clamp(0, 255) as u8;
            }
        }
    }
}

/// The width of the luma work area: the left edge, sixteen pixels, and the
/// four above and to the right of the macroblock.
const LUMA_WORK: usize = 21;
/// The width of a chroma work area: the left edge and eight pixels.
const CHROMA_WORK: usize = 9;

/// Fills a work area's top row and left column with the pixels around the
/// macroblock: 127 above the frame, 129 to the left of it, and the corner
/// 127 along the top and 129 down the left.
fn edges(
    plane: &Backing<u8>,
    stride: usize,
    size: usize,
    mb_x: usize,
    mb_y: usize,
    work: &mut [u8],
    work_stride: usize,
) -> Result<(), Unreadable> {
    let (left, top) = (mb_x * size, mb_y * size);
    if mb_y == 0 {
        work[..work_stride].fill(127);
    } else {
        let above = (top - 1) * stride + left;
        work[0] = if mb_x == 0 {
            129
        } else {
            plane.get(above - 1)?
        };
        plane.read(above, &mut work[1..=size])?;
    }
    for row in 0..size {
        work[(row + 1) * work_stride] = if mb_x == 0 {
            129
        } else {
            plane.get((top + row) * stride + left - 1)?
        };
    }
    Ok(())
}

fn store(
    plane: &mut Backing<u8>,
    stride: usize,
    size: usize,
    mb_x: usize,
    mb_y: usize,
    work: &[u8],
    work_stride: usize,
) -> Result<(), Unreadable> {
    for row in 0..size {
        let start = (mb_y * size + row) * stride + mb_x * size;
        let from = (row + 1) * work_stride + 1;
        plane.write(start, &work[from..from + size])?;
    }
    Ok(())
}

fn predict_whole(
    work: &mut [u8],
    stride: usize,
    size: usize,
    mode: u8,
    has_left: bool,
    has_above: bool,
) {
    let mut above = [0_u8; 16];
    above[..size].copy_from_slice(&work[1..=size]);
    let mut left = [0_u8; 16];
    for (row, value) in left.iter_mut().take(size).enumerate() {
        *value = work[(row + 1) * stride];
    }
    let corner = i32::from(work[0]);
    let sum = |edge: &[u8]| {
        edge[..size]
            .iter()
            .map(|value| u32::from(*value))
            .sum::<u32>()
    };
    let shift = size.trailing_zeros();
    let dc = match (has_left, has_above) {
        (true, true) => (sum(&above) + sum(&left) + size as u32) >> (shift + 1),
        (false, true) => (sum(&above) + size as u32 / 2) >> shift,
        (true, false) => (sum(&left) + size as u32 / 2) >> shift,
        (false, false) => 128,
    } as u8;
    for (row, &left_pixel) in left.iter().enumerate().take(size) {
        let start = (row + 1) * stride + 1;
        let pixels = &mut work[start..start + size];
        match mode {
            V_PRED => pixels.copy_from_slice(&above[..size]),
            H_PRED => pixels.fill(left_pixel),
            TM_PRED => {
                for (pixel, above) in pixels.iter_mut().zip(above) {
                    *pixel =
                        (i32::from(left_pixel) + i32::from(above) - corner).clamp(0, 255) as u8;
                }
            }
            _ => pixels.fill(dc),
        }
    }
}

/// Predicts one 4×4 sub-block at `origin` in the luma work area, in one of
/// the ten modes of RFC 6386 section 12.3.
fn predict_sub_block(work: &mut [u8], stride: usize, origin: usize, mode: u8) {
    // The edge as the RFC lays it out: the left column from the bottom up,
    // the corner, then the eight pixels above and above to the right.
    let mut e = [0_i32; 13];
    for (row, value) in e[..4].iter_mut().rev().enumerate() {
        *value = i32::from(work[origin + row * stride - 1]);
    }
    e[4] = i32::from(work[origin - stride - 1]);
    for (column, value) in e[5..].iter_mut().enumerate() {
        *value = i32::from(work[origin - stride + column]);
    }
    let avg2 = |a: i32, b: i32| (a + b + 1) >> 1;
    let avg3 = |a: i32, b: i32, c: i32| (a + 2 * b + c + 2) >> 2;
    let (left, above) = ([e[3], e[2], e[1], e[0]], &e[5..]);
    let block: [[i32; 4]; 4] = match mode {
        B_TM => {
            [0, 1, 2, 3] // theme-ratchet: content
                .map(|row| {
                    [0, 1, 2, 3].map(|column| (left[row] + above[column] - e[4]).clamp(0, 255))
                })
        } // theme-ratchet: content
        B_VE => {
            let row = [0, 1, 2, 3].map(|column| avg3(e[4 + column], e[5 + column], e[6 + column])); // theme-ratchet: content
            [row; 4]
        }
        B_HE => [
            [avg3(e[4], e[3], e[2]); 4],
            [avg3(e[3], e[2], e[1]); 4],
            [avg3(e[2], e[1], e[0]); 4],
            [avg3(e[1], e[0], e[0]); 4],
        ],
        B_LD => [0, 1, 2, 3].map(|row| {
            // theme-ratchet: content
            [0, 1, 2, 3].map(|column| {
                // theme-ratchet: content
                let at = row + column;
                avg3(above[at], above[at + 1], above[(at + 2).min(7)])
            })
        }),
        B_RD => [0, 1, 2, 3].map(|row| {
            // theme-ratchet: content
            [0, 1, 2, 3].map(|column| {
                // theme-ratchet: content
                let at = 3 + column - row;
                avg3(e[at], e[at + 1], e[at + 2])
            })
        }),
        B_VR => [
            [
                avg2(e[4], e[5]),
                avg2(e[5], e[6]),
                avg2(e[6], e[7]),
                avg2(e[7], e[8]),
            ],
            [
                avg3(e[3], e[4], e[5]),
                avg3(e[4], e[5], e[6]),
                avg3(e[5], e[6], e[7]),
                avg3(e[6], e[7], e[8]),
            ],
            [
                avg3(e[2], e[3], e[4]),
                avg2(e[4], e[5]),
                avg2(e[5], e[6]),
                avg2(e[6], e[7]),
            ],
            [
                avg3(e[1], e[2], e[3]),
                avg3(e[3], e[4], e[5]),
                avg3(e[4], e[5], e[6]),
                avg3(e[5], e[6], e[7]),
            ],
        ],
        B_VL => {
            let a = above;
            [
                [
                    avg2(a[0], a[1]),
                    avg2(a[1], a[2]),
                    avg2(a[2], a[3]),
                    avg2(a[3], a[4]),
                ],
                [
                    avg3(a[0], a[1], a[2]),
                    avg3(a[1], a[2], a[3]),
                    avg3(a[2], a[3], a[4]),
                    avg3(a[3], a[4], a[5]),
                ],
                [
                    avg2(a[1], a[2]),
                    avg2(a[2], a[3]),
                    avg2(a[3], a[4]),
                    avg3(a[4], a[5], a[6]),
                ],
                [
                    avg3(a[1], a[2], a[3]),
                    avg3(a[2], a[3], a[4]),
                    avg3(a[3], a[4], a[5]),
                    avg3(a[5], a[6], a[7]),
                ],
            ]
        }
        B_HD => [
            [
                avg2(e[3], e[4]),
                avg3(e[3], e[4], e[5]),
                avg3(e[4], e[5], e[6]),
                avg3(e[5], e[6], e[7]),
            ],
            [
                avg2(e[2], e[3]),
                avg3(e[2], e[3], e[4]),
                avg2(e[3], e[4]),
                avg3(e[3], e[4], e[5]),
            ],
            [
                avg2(e[1], e[2]),
                avg3(e[1], e[2], e[3]),
                avg2(e[2], e[3]),
                avg3(e[2], e[3], e[4]),
            ],
            [
                avg2(e[0], e[1]),
                avg3(e[0], e[1], e[2]),
                avg2(e[1], e[2]),
                avg3(e[1], e[2], e[3]),
            ],
        ],
        B_HU => {
            let l = left;
            [
                [
                    avg2(l[0], l[1]),
                    avg3(l[0], l[1], l[2]),
                    avg2(l[1], l[2]),
                    avg3(l[1], l[2], l[3]),
                ],
                [
                    avg2(l[1], l[2]),
                    avg3(l[1], l[2], l[3]),
                    avg2(l[2], l[3]),
                    avg3(l[2], l[3], l[3]),
                ],
                [avg2(l[2], l[3]), avg3(l[2], l[3], l[3]), l[3], l[3]],
                [l[3]; 4],
            ]
        }
        _ => {
            let dc = (above[..4].iter().sum::<i32>() + left.iter().sum::<i32>() + 4) >> 3;
            [[dc; 4]; 4]
        }
    };
    for (row, values) in block.iter().enumerate() {
        let start = origin + row * stride;
        for (pixel, value) in work[start..start + 4].iter_mut().zip(values) {
            *pixel = *value as u8;
        }
    }
}

struct Plane {
    stride: usize,
    left: usize,
    top: usize,
    size: usize,
}

/// Which edge of a macroblock the loop filter is working on: its left or
/// top edge, or the edge inside it that many pixels from its left or top.
#[derive(Clone, Copy)]
enum Edge {
    Left,
    Top,
    Column(usize),
    Row(usize),
}

impl Plane {
    /// Calls `filter` for every pixel position along one edge, with the
    /// index of the first pixel past the edge and the step across it.
    fn edge(
        &self,
        pixels: &mut Backing<u8>,
        edge: Edge,
        filter: impl Fn(&mut [u8], usize, usize),
    ) -> Result<(), Unreadable> {
        for along in 0..self.size {
            let (x, y, step) = match edge {
                Edge::Left => (self.left, self.top + along, 1),
                Edge::Column(offset) => (self.left + offset, self.top + along, 1),
                Edge::Top => (self.left + along, self.top, self.stride),
                Edge::Row(offset) => (self.left + along, self.top + offset, self.stride),
            };
            let at = y * self.stride + x;
            // Four pixels either side of the edge, which every edge filtered
            // has: inner edges are four pixels in, and outer ones are only
            // filtered where there is a macroblock beyond them.
            if at >= 4 * step && at + 3 * step < pixels.len() {
                let mut local = [0; 8];
                if step == 1 {
                    pixels.read(at - 4, &mut local)?;
                } else {
                    for (offset, pixel) in local.iter_mut().enumerate() {
                        *pixel = pixels.get(at - 4 * step + offset * step)?;
                    }
                }
                filter(&mut local, 4, 1);
                if step == 1 {
                    pixels.write(at - 4, &local)?;
                } else {
                    for (offset, pixel) in local.into_iter().enumerate() {
                        pixels.set(at - 4 * step + offset * step, pixel)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Base loop-filter adjustment (RFC 6386 section 15.2) across an edge, optionally including the
/// outer pixel pair. Moves `p0`/`q0` toward each other and returns how far `q0` moved.
fn adjust(pixels: &mut [u8], at: usize, step: usize, outer: bool) -> i32 {
    let signed = |value: i32| value.clamp(-128, 127);
    let (p1, p0) = (
        i32::from(pixels[at - 2 * step]),
        i32::from(pixels[at - step]),
    );
    let (q0, q1) = (i32::from(pixels[at]), i32::from(pixels[at + step]));
    let base = signed(if outer { signed(p1 - q1) } else { 0 } + 3 * (q0 - p0));
    let into_q = signed(base + 4) >> 3;
    let into_p = signed(base + 3) >> 3;
    pixels[at] = (q0 - into_q).clamp(0, 255) as u8;
    pixels[at - step] = (p0 + into_p).clamp(0, 255) as u8;
    into_q
}

/// The simple loop filter at one position: it only ever moves the two
/// pixels next to the edge.
fn simple_edge(pixels: &mut [u8], at: usize, step: usize, limit: i32) {
    let (p1, p0) = (
        i32::from(pixels[at - 2 * step]),
        i32::from(pixels[at - step]),
    );
    let (q0, q1) = (i32::from(pixels[at]), i32::from(pixels[at + step]));
    if 4 * (p0 - q0).abs() + (p1 - q1).abs() <= 2 * limit + 1 {
        adjust(pixels, at, step, true);
    }
}

/// The normal loop filter at one position, across a macroblock edge or an
/// edge inside one (RFC 6386 sections 15.3 and 15.4).
fn normal_edge(pixels: &mut [u8], at: usize, step: usize, filter: &Filter, macroblock: bool) {
    let get = |offset: isize| i32::from(pixels[at.wrapping_add_signed(offset * step as isize)]);
    let (p3, p2, p1, p0) = (get(-4), get(-3), get(-2), get(-1));
    let (q0, q1, q2, q3) = (get(0), get(1), get(2), get(3));
    let limit = if macroblock {
        filter.limit + 4
    } else {
        filter.limit
    };
    let interior = filter.interior;
    if 4 * (p0 - q0).abs() + (p1 - q1).abs() > 2 * limit + 1
        || [p3 - p2, p2 - p1, p1 - p0, q1 - q0, q2 - q1, q3 - q2]
            .iter()
            .any(|step| step.abs() > interior)
    {
        return;
    }
    let edge = (p1 - p0).abs() > filter.variance || (q1 - q0).abs() > filter.variance;
    if edge {
        adjust(pixels, at, step, true);
    } else if macroblock {
        let w = (p1 - q1).clamp(-128, 127) + 3 * (q0 - p0);
        let w = w.clamp(-128, 127);
        for (distance, weight) in [(0, 27), (1, 18), (2, 9)] {
            let a = (weight * w + 63) >> 7;
            let (p, q) = (at - (distance + 1) * step, at + distance * step);
            pixels[q] = (i32::from(pixels[q]) - a).clamp(0, 255) as u8;
            pixels[p] = (i32::from(pixels[p]) + a).clamp(0, 255) as u8;
        }
    } else {
        let a = (adjust(pixels, at, step, false) + 1) >> 1;
        pixels[at + step] = (q1 - a).clamp(0, 255) as u8;
        pixels[at - 2 * step] = (p1 + a).clamp(0, 255) as u8;
    }
}

// The modes of RFC 6386 section 8, in its order.
const DC_PRED: u8 = 0;
const V_PRED: u8 = 1;
const H_PRED: u8 = 2;
const TM_PRED: u8 = 3;
const B_PRED: u8 = 4;

const B_DC: u8 = 0;
const B_TM: u8 = 1;
const B_VE: u8 = 2;
const B_HE: u8 = 3;
const B_LD: u8 = 4;
const B_RD: u8 = 5;
const B_VR: u8 = 6;
const B_VL: u8 = 7;
const B_HD: u8 = 8;
const B_HU: u8 = 9;

/// RFC 6386 section 11.2: the luma mode of a key frame's macroblock.
const LUMA_TREE: [i8; 8] = [
    -(B_PRED as i8),
    2,
    4,
    6,
    -(DC_PRED as i8),
    -(V_PRED as i8),
    -(H_PRED as i8),
    -(TM_PRED as i8),
];
const LUMA_PROBABILITIES: [u8; 4] = [145, 156, 163, 128]; // theme-ratchet: content

/// RFC 6386 section 11.2: the chroma mode of a key frame's macroblock.
const CHROMA_TREE: [i8; 6] = [
    -(DC_PRED as i8),
    2,
    -(V_PRED as i8),
    4,
    -(H_PRED as i8),
    -(TM_PRED as i8),
];
const CHROMA_PROBABILITIES: [u8; 3] = [142, 114, 183];

/// RFC 6386 section 11.2: a sub-block's mode.
const SUB_BLOCK_TREE: [i8; 18] = [
    -(B_DC as i8),
    2,
    -(B_TM as i8),
    4,
    -(B_VE as i8),
    6,
    8,
    12,
    -(B_HE as i8),
    10,
    -(B_RD as i8),
    -(B_VR as i8),
    -(B_LD as i8),
    14,
    -(B_VL as i8),
    16,
    -(B_HD as i8),
    -(B_HU as i8),
];

/// RFC 6386 section 9.3: a macroblock's segment.
const SEGMENT_TREE: [i8; 6] = [2, 4, 0, -1, -2, -3];

/// RFC 6386 section 13: the band each coefficient position's
/// probabilities are kept under.
const BANDS: [u8; 16] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7];

/// RFC 6386 section 13: where each coefficient in reading order sits in
/// its block.
const ZIGZAG: [u8; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// RFC 6386 section 13.2: the probabilities of the extra bits of the
/// four largest token categories, most significant first, and the
/// smallest value of each.
const EXTRA_BITS: [&[u8]; 4] = [
    &[173, 148, 140],
    &[176, 155, 140, 135], // theme-ratchet: content
    &[180, 157, 141, 134, 130],
    &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129],
];
const EXTRA_BASE: [i32; 4] = [11, 19, 35, 67]; // theme-ratchet: content

/// RFC 6386 section 14.1: the DC dequantization factor of each quantizer
/// index.
const DC_FACTORS: [i32; 128] = [
    4, 5, 6, 7, 8, 9, 10, 10, 11, 12, 13, 14, 15, 16, 17, 17, 18, 19, 20, 20, 21, 21, 22, 22, 23,
    23, 24, 25, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 37, 38, 39, 40, 41, 42, 43, 44,
    45, 46, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67,
    68, 69, 70, 71, 72, 73, 74, 75, 76, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 91,
    93, 95, 96, 98, 100, 101, 102, 104, 106, 108, 110, 112, 114, 116, 118, 122, 124, 126, 128, 130,
    132, 134, 136, 138, 140, 143, 145, 148, 151, 154, 157,
];

/// RFC 6386 section 14.1: the AC dequantization factor of each quantizer
/// index.
const AC_FACTORS: [i32; 128] = [
    4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28,
    29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52,
    53, 54, 55, 56, 57, 58, 60, 62, 64, 66, 68, 70, 72, 74, 76, 78, 80, 82, 84, 86, 88, 90, 92, 94,
    96, 98, 100, 102, 104, 106, 108, 110, 112, 114, 116, 119, 122, 125, 128, 131, 134, 137, 140,
    143, 146, 149, 152, 155, 158, 161, 164, 167, 170, 173, 177, 181, 185, 189, 193, 197, 201, 205,
    209, 213, 217, 221, 225, 229, 234, 239, 245, 249, 254, 259, 264, 269, 274, 279, 284,
];

/// RFC 6386 section 13.4: the probability that each coefficient probability
/// is replaced in the frame header.
const UPDATE_PROBABILITIES: Probabilities = [
    [
        [
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [176, 246, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [223, 241, 252, 255, 255, 255, 255, 255, 255, 255, 255],
            [249, 253, 253, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 244, 252, 255, 255, 255, 255, 255, 255, 255, 255],
            [234, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [253, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 246, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [239, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [254, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 248, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [251, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [251, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [254, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 254, 253, 255, 254, 255, 255, 255, 255, 255, 255],
            [250, 255, 254, 255, 254, 255, 255, 255, 255, 255, 255],
            [254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
    ],
    [
        [
            [217, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [225, 252, 241, 253, 255, 255, 254, 255, 255, 255, 255],
            [234, 250, 241, 250, 253, 255, 253, 254, 255, 255, 255],
        ],
        [
            [255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [223, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [238, 253, 254, 254, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 248, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [249, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 253, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [247, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [252, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [253, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 254, 253, 255, 255, 255, 255, 255, 255, 255, 255],
            [250, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
    ],
    [
        [
            [186, 251, 250, 255, 255, 255, 255, 255, 255, 255, 255],
            [234, 251, 244, 254, 255, 255, 255, 255, 255, 255, 255],
            [251, 251, 243, 253, 254, 255, 254, 255, 255, 255, 255],
        ],
        [
            [255, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [236, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [251, 253, 253, 254, 254, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [254, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
    ],
    [
        [
            [248, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [250, 254, 252, 254, 255, 255, 255, 255, 255, 255, 255],
            [248, 254, 249, 253, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 253, 253, 255, 255, 255, 255, 255, 255, 255, 255],
            [246, 253, 253, 255, 255, 255, 255, 255, 255, 255, 255],
            [252, 254, 251, 254, 254, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 254, 252, 255, 255, 255, 255, 255, 255, 255, 255],
            [248, 254, 253, 255, 255, 255, 255, 255, 255, 255, 255],
            [253, 255, 254, 254, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 251, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [245, 251, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [253, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 251, 253, 255, 255, 255, 255, 255, 255, 255, 255],
            [252, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 252, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [249, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 255, 253, 255, 255, 255, 255, 255, 255, 255, 255],
            [250, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
        [
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
        ],
    ],
];

/// RFC 6386 section 13.5: the coefficient probabilities a key frame starts
/// from.
const DEFAULT_PROBABILITIES: Probabilities = [
    [
        [
            [128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128],
            [128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128],
            [128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128],
        ],
        [
            [253, 136, 254, 255, 228, 219, 128, 128, 128, 128, 128],
            [189, 129, 242, 255, 227, 213, 255, 219, 128, 128, 128],
            [106, 126, 227, 252, 214, 209, 255, 255, 128, 128, 128],
        ],
        [
            [1, 98, 248, 255, 236, 226, 255, 255, 128, 128, 128],
            [181, 133, 238, 254, 221, 234, 255, 154, 128, 128, 128],
            [78, 134, 202, 247, 198, 180, 255, 219, 128, 128, 128],
        ],
        [
            [1, 185, 249, 255, 243, 255, 128, 128, 128, 128, 128],
            [184, 150, 247, 255, 236, 224, 128, 128, 128, 128, 128],
            [77, 110, 216, 255, 236, 230, 128, 128, 128, 128, 128],
        ],
        [
            [1, 101, 251, 255, 241, 255, 128, 128, 128, 128, 128],
            [170, 139, 241, 252, 236, 209, 255, 255, 128, 128, 128],
            [37, 116, 196, 243, 228, 255, 255, 255, 128, 128, 128],
        ],
        [
            [1, 204, 254, 255, 245, 255, 128, 128, 128, 128, 128],
            [207, 160, 250, 255, 238, 128, 128, 128, 128, 128, 128],
            [102, 103, 231, 255, 211, 171, 128, 128, 128, 128, 128],
        ],
        [
            [1, 152, 252, 255, 240, 255, 128, 128, 128, 128, 128],
            [177, 135, 243, 255, 234, 225, 128, 128, 128, 128, 128],
            [80, 129, 211, 255, 194, 224, 128, 128, 128, 128, 128],
        ],
        [
            [1, 1, 255, 128, 128, 128, 128, 128, 128, 128, 128],
            [246, 1, 255, 128, 128, 128, 128, 128, 128, 128, 128],
            [255, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128],
        ],
    ],
    [
        [
            [198, 35, 237, 223, 193, 187, 162, 160, 145, 155, 62],
            [131, 45, 198, 221, 172, 176, 220, 157, 252, 221, 1],
            [68, 47, 146, 208, 149, 167, 221, 162, 255, 223, 128],
        ],
        [
            [1, 149, 241, 255, 221, 224, 255, 255, 128, 128, 128],
            [184, 141, 234, 253, 222, 220, 255, 199, 128, 128, 128],
            [81, 99, 181, 242, 176, 190, 249, 202, 255, 255, 128],
        ],
        [
            [1, 129, 232, 253, 214, 197, 242, 196, 255, 255, 128],
            [99, 121, 210, 250, 201, 198, 255, 202, 128, 128, 128],
            [23, 91, 163, 242, 170, 187, 247, 210, 255, 255, 128],
        ],
        [
            [1, 200, 246, 255, 234, 255, 128, 128, 128, 128, 128],
            [109, 178, 241, 255, 231, 245, 255, 255, 128, 128, 128],
            [44, 130, 201, 253, 205, 192, 255, 255, 128, 128, 128],
        ],
        [
            [1, 132, 239, 251, 219, 209, 255, 165, 128, 128, 128],
            [94, 136, 225, 251, 218, 190, 255, 255, 128, 128, 128],
            [22, 100, 174, 245, 186, 161, 255, 199, 128, 128, 128],
        ],
        [
            [1, 182, 249, 255, 232, 235, 128, 128, 128, 128, 128],
            [124, 143, 241, 255, 227, 234, 128, 128, 128, 128, 128],
            [35, 77, 181, 251, 193, 211, 255, 205, 128, 128, 128],
        ],
        [
            [1, 157, 247, 255, 236, 231, 255, 255, 128, 128, 128],
            [121, 141, 235, 255, 225, 227, 255, 255, 128, 128, 128],
            [45, 99, 188, 251, 195, 217, 255, 224, 128, 128, 128],
        ],
        [
            [1, 1, 251, 255, 213, 255, 128, 128, 128, 128, 128],
            [203, 1, 248, 255, 255, 128, 128, 128, 128, 128, 128],
            [137, 1, 177, 255, 224, 255, 128, 128, 128, 128, 128],
        ],
    ],
    [
        [
            [253, 9, 248, 251, 207, 208, 255, 192, 128, 128, 128],
            [175, 13, 224, 243, 193, 185, 249, 198, 255, 255, 128],
            [73, 17, 171, 221, 161, 179, 236, 167, 255, 234, 128],
        ],
        [
            [1, 95, 247, 253, 212, 183, 255, 255, 128, 128, 128],
            [239, 90, 244, 250, 211, 209, 255, 255, 128, 128, 128],
            [155, 77, 195, 248, 188, 195, 255, 255, 128, 128, 128],
        ],
        [
            [1, 24, 239, 251, 218, 219, 255, 205, 128, 128, 128],
            [201, 51, 219, 255, 196, 186, 128, 128, 128, 128, 128],
            [69, 46, 190, 239, 201, 218, 255, 228, 128, 128, 128],
        ],
        [
            [1, 191, 251, 255, 255, 128, 128, 128, 128, 128, 128],
            [223, 165, 249, 255, 213, 255, 128, 128, 128, 128, 128],
            [141, 124, 248, 255, 255, 128, 128, 128, 128, 128, 128],
        ],
        [
            [1, 16, 248, 255, 255, 128, 128, 128, 128, 128, 128],
            [190, 36, 230, 255, 236, 255, 128, 128, 128, 128, 128],
            [149, 1, 255, 128, 128, 128, 128, 128, 128, 128, 128],
        ],
        [
            [1, 226, 255, 128, 128, 128, 128, 128, 128, 128, 128],
            [247, 192, 255, 128, 128, 128, 128, 128, 128, 128, 128],
            [240, 128, 255, 128, 128, 128, 128, 128, 128, 128, 128],
        ],
        [
            [1, 134, 252, 255, 255, 128, 128, 128, 128, 128, 128],
            [213, 62, 250, 255, 255, 128, 128, 128, 128, 128, 128],
            [55, 93, 255, 128, 128, 128, 128, 128, 128, 128, 128],
        ],
        [
            [128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128],
            [128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128],
            [128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128],
        ],
    ],
    [
        [
            [202, 24, 213, 235, 186, 191, 220, 160, 240, 175, 255],
            [126, 38, 182, 232, 169, 184, 228, 174, 255, 187, 128],
            [61, 46, 138, 219, 151, 178, 240, 170, 255, 216, 128],
        ],
        [
            [1, 112, 230, 250, 199, 191, 247, 159, 255, 255, 128],
            [166, 109, 228, 252, 211, 215, 255, 174, 128, 128, 128],
            [39, 77, 162, 232, 172, 180, 245, 178, 255, 255, 128],
        ],
        [
            [1, 52, 220, 246, 198, 199, 249, 220, 255, 255, 128],
            [124, 74, 191, 243, 183, 193, 250, 221, 255, 255, 128],
            [24, 71, 130, 219, 154, 170, 243, 182, 255, 255, 128],
        ],
        [
            [1, 182, 225, 249, 219, 240, 255, 224, 128, 128, 128],
            [149, 150, 226, 252, 216, 205, 255, 171, 128, 128, 128],
            [28, 108, 170, 242, 183, 194, 254, 223, 255, 255, 128],
        ],
        [
            [1, 81, 230, 252, 204, 203, 255, 192, 128, 128, 128],
            [123, 102, 209, 247, 188, 196, 255, 233, 128, 128, 128],
            [20, 95, 153, 243, 164, 173, 255, 203, 128, 128, 128],
        ],
        [
            [1, 222, 248, 255, 216, 213, 128, 128, 128, 128, 128],
            [168, 175, 246, 252, 235, 205, 255, 255, 128, 128, 128],
            [47, 116, 215, 255, 211, 212, 255, 255, 128, 128, 128],
        ],
        [
            [1, 121, 236, 253, 212, 214, 255, 255, 128, 128, 128],
            [141, 84, 213, 252, 201, 202, 255, 219, 128, 128, 128],
            [42, 80, 160, 240, 162, 185, 255, 205, 128, 128, 128],
        ],
        [
            [1, 1, 255, 128, 128, 128, 128, 128, 128, 128, 128],
            [244, 1, 255, 128, 128, 128, 128, 128, 128, 128, 128],
            [238, 1, 255, 128, 128, 128, 128, 128, 128, 128, 128],
        ],
    ],
];

/// RFC 6386 section 11.5: the probabilities of a key frame's sub-block
/// modes, by the modes of the sub-blocks above and to the left.
const SUB_BLOCK_PROBABILITIES: [[[u8; 9]; 10]; 10] = [
    [
        [231, 120, 48, 89, 115, 113, 120, 152, 112],
        [152, 179, 64, 126, 170, 118, 46, 70, 95],
        [175, 69, 143, 80, 85, 82, 72, 155, 103],
        [56, 58, 10, 171, 218, 189, 17, 13, 152],
        [144, 71, 10, 38, 171, 213, 144, 34, 26],
        [114, 26, 17, 163, 44, 195, 21, 10, 173],
        [121, 24, 80, 195, 26, 62, 44, 64, 85],
        [170, 46, 55, 19, 136, 160, 33, 206, 71],
        [63, 20, 8, 114, 114, 208, 12, 9, 226],
        [81, 40, 11, 96, 182, 84, 29, 16, 36],
    ],
    [
        [134, 183, 89, 137, 98, 101, 106, 165, 148],
        [72, 187, 100, 130, 157, 111, 32, 75, 80],
        [66, 102, 167, 99, 74, 62, 40, 234, 128],
        [41, 53, 9, 178, 241, 141, 26, 8, 107],
        [104, 79, 12, 27, 217, 255, 87, 17, 7],
        [74, 43, 26, 146, 73, 166, 49, 23, 157],
        [65, 38, 105, 160, 51, 52, 31, 115, 128],
        [87, 68, 71, 44, 114, 51, 15, 186, 23],
        [47, 41, 14, 110, 182, 183, 21, 17, 194],
        [66, 45, 25, 102, 197, 189, 23, 18, 22],
    ],
    [
        [88, 88, 147, 150, 42, 46, 45, 196, 205],
        [43, 97, 183, 117, 85, 38, 35, 179, 61],
        [39, 53, 200, 87, 26, 21, 43, 232, 171],
        [56, 34, 51, 104, 114, 102, 29, 93, 77],
        [107, 54, 32, 26, 51, 1, 81, 43, 31],
        [39, 28, 85, 171, 58, 165, 90, 98, 64],
        [34, 22, 116, 206, 23, 34, 43, 166, 73],
        [68, 25, 106, 22, 64, 171, 36, 225, 114],
        [34, 19, 21, 102, 132, 188, 16, 76, 124],
        [62, 18, 78, 95, 85, 57, 50, 48, 51],
    ],
    [
        [193, 101, 35, 159, 215, 111, 89, 46, 111],
        [60, 148, 31, 172, 219, 228, 21, 18, 111],
        [112, 113, 77, 85, 179, 255, 38, 120, 114],
        [40, 42, 1, 196, 245, 209, 10, 25, 109],
        [100, 80, 8, 43, 154, 1, 51, 26, 71],
        [88, 43, 29, 140, 166, 213, 37, 43, 154],
        [61, 63, 30, 155, 67, 45, 68, 1, 209],
        [142, 78, 78, 16, 255, 128, 34, 197, 171],
        [41, 40, 5, 102, 211, 183, 4, 1, 221],
        [51, 50, 17, 168, 209, 192, 23, 25, 82],
    ],
    [
        [125, 98, 42, 88, 104, 85, 117, 175, 82],
        [95, 84, 53, 89, 128, 100, 113, 101, 45],
        [75, 79, 123, 47, 51, 128, 81, 171, 1],
        [57, 17, 5, 71, 102, 57, 53, 41, 49],
        [115, 21, 2, 10, 102, 255, 166, 23, 6],
        [38, 33, 13, 121, 57, 73, 26, 1, 85],
        [41, 10, 67, 138, 77, 110, 90, 47, 114],
        [101, 29, 16, 10, 85, 128, 101, 196, 26],
        [57, 18, 10, 102, 102, 213, 34, 20, 43],
        [117, 20, 15, 36, 163, 128, 68, 1, 26],
    ],
    [
        [138, 31, 36, 171, 27, 166, 38, 44, 229],
        [67, 87, 58, 169, 82, 115, 26, 59, 179],
        [63, 59, 90, 180, 59, 166, 93, 73, 154],
        [40, 40, 21, 116, 143, 209, 34, 39, 175],
        [57, 46, 22, 24, 128, 1, 54, 17, 37],
        [47, 15, 16, 183, 34, 223, 49, 45, 183],
        [46, 17, 33, 183, 6, 98, 15, 32, 183],
        [65, 32, 73, 115, 28, 128, 23, 128, 205],
        [40, 3, 9, 115, 51, 192, 18, 6, 223],
        [87, 37, 9, 115, 59, 77, 64, 21, 47],
    ],
    [
        [104, 55, 44, 218, 9, 54, 53, 130, 226],
        [64, 90, 70, 205, 40, 41, 23, 26, 57],
        [54, 57, 112, 184, 5, 41, 38, 166, 213],
        [30, 34, 26, 133, 152, 116, 10, 32, 134],
        [75, 32, 12, 51, 192, 255, 160, 43, 51],
        [39, 19, 53, 221, 26, 114, 32, 73, 255],
        [31, 9, 65, 234, 2, 15, 1, 118, 73],
        [88, 31, 35, 67, 102, 85, 55, 186, 85],
        [56, 21, 23, 111, 59, 205, 45, 37, 192],
        [55, 38, 70, 124, 73, 102, 1, 34, 98],
    ],
    [
        [102, 61, 71, 37, 34, 53, 31, 243, 192],
        [69, 60, 71, 38, 73, 119, 28, 222, 37],
        [68, 45, 128, 34, 1, 47, 11, 245, 171],
        [62, 17, 19, 70, 146, 85, 55, 62, 70],
        [75, 15, 9, 9, 64, 255, 184, 119, 16],
        [37, 43, 37, 154, 100, 163, 85, 160, 1],
        [63, 9, 92, 136, 28, 64, 32, 201, 85],
        [86, 6, 28, 5, 64, 255, 25, 248, 1],
        [56, 8, 17, 132, 137, 255, 55, 116, 128],
        [58, 15, 20, 82, 135, 57, 26, 121, 40],
    ],
    [
        [164, 50, 31, 137, 154, 133, 25, 35, 218],
        [51, 103, 44, 131, 131, 123, 31, 6, 158],
        [86, 40, 64, 135, 148, 224, 45, 183, 128],
        [22, 26, 17, 131, 240, 154, 14, 1, 209],
        [83, 12, 13, 54, 192, 255, 68, 47, 28],
        [45, 16, 21, 91, 64, 222, 7, 1, 197],
        [56, 21, 39, 155, 60, 138, 23, 102, 213],
        [85, 26, 85, 85, 128, 128, 32, 146, 171],
        [18, 11, 7, 63, 144, 171, 4, 4, 246],
        [35, 27, 10, 146, 174, 171, 12, 26, 128],
    ],
    [
        [190, 80, 35, 99, 180, 80, 126, 54, 45],
        [85, 126, 47, 87, 176, 51, 41, 20, 32],
        [101, 75, 128, 139, 118, 146, 116, 128, 85],
        [56, 41, 15, 176, 236, 85, 37, 9, 62],
        [146, 36, 19, 30, 171, 255, 97, 27, 20],
        [71, 30, 17, 119, 118, 255, 17, 18, 138],
        [101, 38, 60, 138, 55, 70, 43, 26, 142],
        [138, 45, 61, 62, 219, 1, 81, 188, 64],
        [32, 41, 20, 117, 151, 142, 20, 21, 163],
        [112, 19, 12, 61, 195, 128, 48, 4, 24],
    ],
];

#[cfg(test)]
mod tests {
    use super::{
        decode, inverse_transform, inverse_walsh, predict_sub_block, BoolDecoder, Header, Luma,
        Macroblock, Tag, BANDS, B_DC, ZIGZAG,
    };
    use crate::picture::webp::tests::{agrees, chunk, LOSSY, LOSSY_SIMPLE, ROOMY};
    use crate::picture::Unreadable;

    #[test]
    fn indexed_chroma_spans_preserve_odd_edges_and_span_boundaries() {
        use super::{colour, interpolate, neighbours, Backing, Frame};
        use crate::picture::scratch::{Raster, Scratch};
        for width in [1_usize, 2, 3, 255, 256, 257, 513] {
            let height = 3_usize;
            let scratch = Scratch::for_test();
            let luma_stride = width.div_ceil(16) * 16;
            let chroma_stride = luma_stride / 2;
            let luma_at = |x: usize, y: usize| (31 * x + 17 * y + 16) as u8;
            let blue_at = |x: usize, y: usize| (13 * x + 29 * y + 61) as u8;
            let red_at = |x: usize, y: usize| (7 * x + 23 * y + 127) as u8;
            let mut frame = Frame {
                width,
                height,
                luma_stride,
                chroma_stride,
                luma: Backing::new(luma_stride * 16, 0, Some(&scratch)).expect("luma"),
                blue: Backing::new(chroma_stride * 8, 0, Some(&scratch)).expect("blue"),
                red: Backing::new(chroma_stride * 8, 0, Some(&scratch)).expect("red"),
            };
            for y in 0..height {
                for x in 0..width {
                    frame
                        .luma
                        .set(y * luma_stride + x, luma_at(x, y))
                        .expect("luma pixel");
                }
            }
            for y in 0..height.div_ceil(2) {
                for x in 0..width.div_ceil(2) {
                    frame
                        .blue
                        .set(y * chroma_stride + x, blue_at(x, y))
                        .expect("blue sample");
                    frame
                        .red
                        .set(y * chroma_stride + x, red_at(x, y))
                        .expect("red sample");
                }
            }
            let raster = Raster::new(width as u32, height as u32, 0, &scratch).expect("raster");
            frame
                .write_indexed(&raster, 0, 0, None)
                .expect("converted spans");
            for y in 0..height {
                for x in 0..width {
                    let (near_row, far_row) = neighbours(y, height.div_ceil(2));
                    let (near, far) = neighbours(x, width.div_ceil(2));
                    let sample = |at: &dyn Fn(usize, usize) -> u8| {
                        interpolate(
                            i32::from(at(near, near_row)),
                            i32::from(at(far, near_row)),
                            i32::from(at(near, far_row)),
                            i32::from(at(far, far_row)),
                        )
                    };
                    let expected =
                        colour(i32::from(luma_at(x, y)), sample(&blue_at), sample(&red_at));
                    assert_eq!(
                        raster.pixel(x as u32, y as u32).expect("pixel"),
                        expected,
                        "{width}: ({x}, {y})"
                    );
                }
            }
        }
    }

    /// `webp-lossy.webp`, 96 by 64, as Pillow/libwebp decodes it.
    const LOSSY_CELLS: [[u8; 4]; 64] = [
        [14, 14, 241, 255],
        [47, 13, 225, 255],
        [82, 21, 209, 255],
        [134, 56, 195, 255],
        [155, 42, 182, 255],
        [185, 58, 172, 255],
        [209, 71, 169, 255],
        [233, 58, 150, 255],
        [14, 45, 226, 255],
        [46, 46, 209, 255],
        [88, 57, 196, 255],
        [134, 86, 183, 255],
        [166, 97, 179, 255],
        [182, 83, 160, 255],
        [207, 72, 141, 255],
        [237, 85, 138, 255],
        [14, 78, 209, 255],
        [45, 78, 193, 255],
        [83, 84, 177, 255],
        [134, 109, 175, 255],
        [189, 145, 109, 255],
        [241, 202, 60, 255],
        [220, 139, 118, 255],
        [233, 110, 126, 255],
        [16, 109, 191, 255],
        [47, 110, 175, 255],
        [88, 119, 165, 255],
        [138, 138, 161, 255],
        [235, 205, 52, 255],
        [250, 220, 39, 255],
        [240, 186, 70, 255],
        [239, 138, 112, 255],
        [21, 91, 111, 255],
        [35, 85, 96, 255],
        [84, 146, 147, 255],
        [137, 161, 149, 255],
        [240, 216, 50, 255],
        [250, 221, 38, 255],
        [240, 201, 60, 255],
        [234, 163, 99, 255],
        [21, 99, 89, 255],
        [35, 97, 82, 255],
        [88, 179, 137, 255],
        [138, 189, 136, 255],
        [207, 207, 86, 255],
        [248, 220, 42, 255],
        [222, 193, 67, 255],
        [239, 192, 85, 255],
        [23, 114, 82, 255],
        [35, 114, 73, 255],
        [86, 208, 118, 255],
        [135, 213, 125, 255],
        [156, 212, 100, 255],
        [194, 213, 92, 255],
        [216, 219, 96, 255],
        [238, 213, 73, 255],
        [22, 131, 74, 255],
        [37, 128, 65, 255],
        [88, 238, 108, 255],
        [140, 239, 112, 255],
        [170, 239, 109, 255],
        [188, 238, 85, 255],
        [214, 239, 57, 255],
        [240, 242, 59, 255],
    ];

    /// `webp-lossy-simple.webp`, 75 by 85, as Pillow/libwebp decodes it.
    const LOSSY_SIMPLE_CELLS: [[u8; 4]; 64] = [
        [13, 14, 242, 255],
        [48, 12, 223, 255],
        [86, 28, 209, 255],
        [131, 64, 201, 255],
        [160, 59, 188, 255],
        [178, 45, 168, 255],
        [209, 79, 173, 255],
        [233, 43, 139, 255],
        [13, 43, 228, 255],
        [45, 43, 211, 255],
        [75, 44, 193, 255],
        [137, 92, 190, 255],
        [154, 69, 172, 255],
        [190, 98, 167, 255],
        [205, 69, 145, 255],
        [231, 87, 139, 255],
        [14, 76, 208, 255],
        [45, 76, 193, 255],
        [86, 85, 183, 255],
        [122, 96, 170, 255],
        [206, 176, 131, 255],
        [216, 163, 77, 255],
        [225, 145, 114, 255],
        [231, 118, 134, 255],
        [18, 107, 190, 255],
        [48, 106, 182, 255],
        [88, 113, 171, 255],
        [182, 178, 129, 255],
        [250, 219, 43, 255],
        [249, 220, 36, 255],
        [249, 220, 40, 255],
        [242, 149, 93, 255],
        [18, 86, 109, 255],
        [37, 86, 101, 255],
        [79, 141, 141, 255],
        [172, 187, 114, 255],
        [249, 218, 45, 255],
        [248, 220, 37, 255],
        [248, 220, 37, 255],
        [243, 175, 79, 255],
        [21, 96, 95, 255],
        [35, 97, 83, 255],
        [83, 178, 133, 255],
        [126, 179, 124, 255],
        [203, 207, 87, 255],
        [235, 215, 68, 255],
        [223, 197, 54, 255],
        [238, 190, 97, 255],
        [22, 112, 81, 255],
        [36, 112, 71, 255],
        [84, 207, 125, 255],
        [143, 213, 131, 255],
        [161, 212, 112, 255],
        [187, 211, 92, 255],
        [215, 217, 96, 255],
        [237, 213, 63, 255],
        [27, 126, 77, 255],
        [36, 129, 63, 255],
        [80, 236, 98, 255],
        [140, 236, 123, 255],
        [156, 240, 86, 255],
        [192, 239, 98, 255],
        [212, 236, 60, 255],
        [240, 241, 63, 255],
    ];

    #[test]
    fn a_lossy_picture_decodes_to_what_libwebp_makes_of_it() {
        let picture = crate::picture::webp::decode(LOSSY, ROOMY).expect("a lossy WebP");
        assert_eq!((picture.width(), picture.height()), (96, 64));
        assert!(picture.pixels().iter().all(|pixel| pixel >> 24 == 0xff));
        agrees(&picture, &LOSSY_CELLS, 1);
    }

    #[test]
    fn the_simple_loop_filter_and_four_partitions_decode_as_libwebp_does() {
        // An odd size as well, so the last macroblocks and chroma samples
        // are only partly in the picture.
        let picture = crate::picture::webp::decode(LOSSY_SIMPLE, ROOMY).expect("a lossy WebP");
        assert_eq!((picture.width(), picture.height()), (75, 85));
        agrees(&picture, &LOSSY_SIMPLE_CELLS, 1);
    }

    /// The frame header of a fixture's lossy picture, and how many of its
    /// macroblocks are predicted in sub-blocks and how many whole.
    fn header_of(file: &[u8]) -> (Header, usize, usize) {
        let data = chunk(file, b"VP8 ");
        let tag = Tag::read(&data).expect("a key frame");
        let mut modes = BoolDecoder::new(&data[10..10 + tag.first_partition]);
        let header = Header::read(&mut modes);
        let (across, down) = (
            tag.width.div_ceil(16) as usize,
            tag.height.div_ceil(16) as usize,
        );
        let mut above = vec![B_DC; across * 4];
        let (mut split, mut whole) = (0, 0);
        for _ in 0..down {
            let mut left = [B_DC; 4];
            for x in 0..across {
                let block =
                    Macroblock::read(&mut modes, &header, &mut above[x * 4..x * 4 + 4], &mut left);
                match block.luma {
                    Luma::Split(_) => split += 1,
                    Luma::Whole(_) => whole += 1,
                }
            }
        }
        assert!(!modes.overran());
        (header, split, whole)
    }

    #[test]
    fn the_fixtures_exercise_what_their_comparisons_are_meant_to_prove() {
        let (header, split, whole) = header_of(LOSSY);
        assert!(header.segment_map.is_some(), "segments");
        assert!(
            header.filtered && !header.simple_filter,
            "the normal loop filter"
        );
        assert_eq!(header.partitions, 1);
        assert!(
            split > 0 && whole > 0,
            "{split} split and {whole} whole macroblocks"
        );

        let (header, ..) = header_of(LOSSY_SIMPLE);
        assert!(header.segment_map.is_none(), "no segments");
        assert!(
            header.filtered && header.simple_filter,
            "the simple loop filter"
        );
        assert_eq!(header.partitions, 4);
        // Six rows of macroblocks over four partitions: the last two rows
        // go round to the first partitions again.
        let (_, height) = super::size(&chunk(LOSSY_SIMPLE, b"VP8 ")).expect("a size");
        assert_eq!(height.div_ceil(16), 6);
    }

    /// The boolean entropy encoder of RFC 6386 section 7.3, which the
    /// decoder must undo exactly.
    struct Encoder {
        output: Vec<u8>,
        range: u32,
        bottom: u32,
        bit_count: i32,
    }

    impl Encoder {
        fn new() -> Self {
            Self {
                output: Vec::new(),
                range: 255,
                bottom: 0,
                bit_count: 24,
            }
        }

        fn carry(&mut self) {
            for byte in self.output.iter_mut().rev() {
                if *byte == 255 {
                    *byte = 0;
                } else {
                    *byte += 1;
                    return;
                }
            }
        }

        fn write(&mut self, bit: bool, probability: u8) {
            let split = 1 + (((self.range - 1) * u32::from(probability)) >> 8);
            if bit {
                self.bottom = self.bottom.wrapping_add(split);
                self.range -= split;
            } else {
                self.range = split;
            }
            while self.range < 128 {
                self.range <<= 1;
                if self.bottom & (1 << 31) != 0 {
                    self.carry();
                }
                self.bottom <<= 1;
                self.bit_count -= 1;
                if self.bit_count == 0 {
                    self.output.push((self.bottom >> 24) as u8);
                    self.bottom &= (1 << 24) - 1;
                    self.bit_count = 8;
                }
            }
        }

        fn finish(mut self) -> Vec<u8> {
            let mut count = self.bit_count;
            let mut value = self.bottom;
            if value & (1 << (32 - count)) != 0 {
                self.carry();
            }
            value <<= count & 7;
            count >>= 3;
            while count > 0 {
                value <<= 8;
                count -= 1;
            }
            for _ in 0..4 {
                self.output.push((value >> 24) as u8);
                value <<= 8;
            }
            self.output
        }
    }

    #[test]
    fn the_boolean_decoder_reads_back_what_the_rfc_encoder_wrote() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let written: Vec<(bool, u8)> = (0..5000)
            .map(|_| {
                let probability = (next() % 255) as u8 + 1;
                // Mostly as likely as the probability says, so the stream is
                // a realistic one and its range is exercised both ways.
                let bit = (next() % 256) as u8 >= probability;
                (bit, probability)
            })
            .collect();
        let mut encoder = Encoder::new();
        for &(bit, probability) in &written {
            encoder.write(bit, probability);
        }
        for value in [0, 1, 0x55, 0x7f] {
            for shift in (0..7).rev() {
                encoder.write((value >> shift) & 1 == 1, 128);
            }
        }
        let bytes = encoder.finish();
        let mut decoder = BoolDecoder::new(&bytes);
        for (at, &(bit, probability)) in written.iter().enumerate() {
            assert_eq!(decoder.bit(probability), bit, "bit {at}");
        }
        for value in [0, 1, 0x55, 0x7f] {
            assert_eq!(decoder.literal(7), value);
        }
        assert!(!decoder.overran());
        // Reading on past the end is noticed, and costs nothing else.
        for _ in 0..64 {
            decoder.bit(128);
        }
        assert!(decoder.overran());
    }

    #[test]
    fn a_lone_coefficient_spreads_through_the_transforms_as_the_rfc_computes() {
        // A DC term alone is a flat block, rounded.
        let mut block = [0_i16; 16];
        block[0] = 100;
        assert_eq!(inverse_transform(&block), [[13; 4]; 4]);
        let mut dc = [0_i16; 16];
        dc[0] = 100;
        assert_eq!(inverse_walsh(&dc), [12; 16]);
        // The first horizontal frequency alone is the same row four times,
        // by RFC 6386's fixed-point cosines: 130 and 54 of 100, over eight.
        block[0] = 0;
        block[1] = 100;
        assert_eq!(inverse_transform(&block), [[16, 7, -7, -16]; 4]);
        block[1] = 0;
        block[4] = 100;
        assert_eq!(
            inverse_transform(&block),
            [[16; 4], [7; 4], [-7; 4], [-16; 4]]
        );
    }

    #[test]
    fn the_zigzag_visits_every_coefficient_once() {
        let mut seen = [false; 16];
        for position in ZIGZAG {
            assert!(!seen[usize::from(position)], "{position} twice");
            seen[usize::from(position)] = true;
        }
        assert!(seen.iter().all(|seen| *seen));
        assert!(BANDS.iter().all(|band| *band < 8));
    }

    #[test]
    fn each_sub_block_mode_predicts_from_its_edge_as_the_rfc_says() {
        let mut work = [0_u8; 21 * 5];
        work[0] = 10;
        for (column, value) in (20..=90).step_by(10).enumerate() {
            work[1 + column] = value;
        }
        for row in 0..4 {
            work[(row + 1) * 21] = 11 + row as u8;
        }
        let predicted = |mode: u8| {
            let mut work = work;
            predict_sub_block(&mut work, 21, 22, mode);
            [0, 1, 2, 3].map(|row| [0, 1, 2, 3].map(|column| work[22 + row * 21 + column]))
        };
        // Worked by hand from the formulas of RFC 6386 section 12.3.
        assert_eq!(predicted(0), [[24; 4]; 4], "DC");
        assert_eq!(predicted(1)[0][0], 21, "TrueMotion: left + above - corner");
        assert_eq!(predicted(2)[3], [20, 30, 40, 50], "vertical, smoothed");
        assert_eq!(predicted(3)[0], [11; 4], "horizontal, smoothed");
        assert_eq!(predicted(4)[0][0], 30, "down and left");
        assert_eq!(predicted(4)[3][3], 88, "down and left, the last");
        assert_eq!(predicted(5)[0][0], 13, "down and right");
        assert_eq!(predicted(6)[3][0], 12, "vertical and right");
        assert_eq!(predicted(7)[3][3], 80, "vertical and left");
        assert_eq!(predicted(8)[0][3], 30, "horizontal and down");
        assert_eq!(predicted(9)[0][0], 12, "horizontal and up");
        assert_eq!(predicted(9)[3], [14; 4], "horizontal and up, the last");
        let mut flat = [77_u8; 21 * 5];
        for mode in 0..10 {
            predict_sub_block(&mut flat, 21, 22, mode);
            for row in 0..4 {
                assert_eq!(flat[22 + row * 21..26 + row * 21], [77; 4], "mode {mode}");
            }
        }
    }

    #[test]
    fn a_frame_tag_names_its_size_and_refuses_what_is_not_a_key_frame() {
        let data = chunk(LOSSY, b"VP8 ");
        assert_eq!(super::size(&data), Ok((96, 64)));
        let mut interframe = data.clone();
        interframe[0] |= 1;
        assert!(matches!(
            super::size(&interframe),
            Err(Unreadable::Damaged(_))
        ));
        let mut no_start = data.clone();
        no_start[4] = 0;
        assert!(matches!(
            super::size(&no_start),
            Err(Unreadable::Damaged(_))
        ));
        assert_eq!(super::size(&data[..9]), Err(Unreadable::Truncated));
    }

    #[test]
    fn a_frame_whose_partitions_run_past_its_data_is_refused_as_cut_short() {
        for file in [LOSSY, LOSSY_SIMPLE] {
            let data = chunk(file, b"VP8 ");
            let first = Tag::read(&data).expect("a key frame").first_partition;
            // Inside the first partition, inside the partition sizes, and
            // inside the token partitions.
            for cut in [12, 10 + first / 2, 10 + first + 2, data.len() * 3 / 4] {
                assert_eq!(
                    decode(&data[..cut]).err(),
                    Some(Unreadable::Truncated),
                    "cut to {cut} of {}",
                    data.len()
                );
            }
            assert!(decode(&data).is_ok());
        }
    }
}

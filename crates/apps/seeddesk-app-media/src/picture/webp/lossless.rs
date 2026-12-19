//! VP8L lossless WebP decoder (RFC 9649 section 3): undoes up to four transforms over an
//! entropy-coded image with 2D LZ77 distances, colour cache, and spatial prefix-code groups.
//! `decode_stream` also decodes headerless lossy-alpha streams via the green channel.

use super::{damaged, room, Backing};
use crate::picture::scratch::Scratch;
use crate::picture::{memory, Unreadable};
use std::borrow::Cow;

const SIGNATURE: u8 = 0x2f;

pub(super) fn size(data: &[u8]) -> Result<(u32, u32), Unreadable> {
    let header = data.get(..5).ok_or(Unreadable::Truncated)?;
    if header[0] != SIGNATURE {
        return Err(damaged(
            "its lossless picture does not begin with its signature",
        ));
    }
    let fields = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
    // Bit 28 says whether the picture uses its alpha channel, which is a
    // hint: the pixels carry their alpha either way.
    let version = fields >> 29;
    if version != 0 {
        return Err(Unreadable::Unsupported(format!(
            "version {version} of the lossless format"
        )));
    }
    Ok(((fields & 0x3fff) + 1, ((fields >> 14) & 0x3fff) + 1))
}

/// Decodes a VP8L image of the container's `(width, height)` directly into `Picture`'s ARGB `u32`
/// word layout.
pub(super) fn decode(data: &[u8], width: u32, height: u32) -> Result<Vec<u32>, Unreadable> {
    if size(data)? != (width, height) {
        return Err(damaged(
            "its lossless picture states another size than its container",
        ));
    }
    decode_stream(data.get(5..).unwrap_or_default(), width, height)
}

/// Decodes a headerless VP8L stream of external `(width, height)` (used for compressed lossy `ALPH`
/// chunks).
pub(super) fn decode_stream(
    stream: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<u32>, Unreadable> {
    decode_stream_with(stream, width, height, None)?.into_memory()
}

pub(super) fn decode_indexed(
    data: &[u8],
    width: u32,
    height: u32,
    scratch: &Scratch,
) -> Result<Backing<u32>, Unreadable> {
    if size(data)? != (width, height) {
        return Err(damaged(
            "its lossless picture states another size than its container",
        ));
    }
    decode_stream_with(
        data.get(5..).unwrap_or_default(),
        width,
        height,
        Some(scratch),
    )
}

pub(super) fn decode_stream_with(
    stream: &[u8],
    width: u32,
    height: u32,
    scratch: Option<&Scratch>,
) -> Result<Backing<u32>, Unreadable> {
    let size = (width, height);
    let (Ok(width), Ok(height)) = (usize::try_from(width), usize::try_from(height)) else {
        return Err(Unreadable::OutOfMemory);
    };
    let mut bits = Bits::new(stream);
    let (transforms, coded_width) = read_transforms(&mut bits, width, height, scratch)?;
    // What the transforms say the picture holds, asked of the free memory
    // before its pixels are allocated. Pixels kept in a scratch file are not
    // held in memory.
    if scratch.is_none() {
        let held = transforms.iter().map(Transform::held).sum();
        let indexed = transforms
            .iter()
            .any(|transform| matches!(transform, Transform::ColourIndexing { .. }));
        let needed = memory::webp_lossless(
            size.0,
            size.1,
            u32::try_from(coded_width).unwrap_or(u32::MAX),
            held,
            code_map(&bits, coded_width, height)?,
            indexed,
        );
        memory::admit(Some(size), needed)?;
    }
    let mut pixels = main_image(&mut bits, coded_width, height, scratch)?;
    for transform in transforms.iter().rev() {
        pixels = transform.undo(pixels, height, scratch)?;
    }
    Ok(pixels)
}

enum Transform {
    /// Every pixel was stored as its difference from one of fourteen
    /// predictions from its neighbours, chosen block by block.
    Predictor {
        width: usize,
        bits: u32,
        modes: Backing<u32>,
    },
    /// Red and blue were stored less the shares of green (and blue less the
    /// share of red) that each block's multipliers predict.
    CrossColour {
        width: usize,
        bits: u32,
        multipliers: Backing<u32>,
    },
    /// Red and blue were stored less green.
    SubtractGreen,
    /// Every pixel was stored as an index into a palette, and up to eight
    /// indexes share one pixel's green. `width` is the width before packing.
    ColourIndexing {
        width: usize,
        bits: u32,
        palette: Backing<u32>,
    },
}

impl Transform {
    fn held(&self) -> u64 {
        let entries = match self {
            Self::Predictor { modes: data, .. }
            | Self::CrossColour {
                multipliers: data, ..
            }
            | Self::ColourIndexing { palette: data, .. } => data.len(),
            Self::SubtractGreen => 0,
        };
        (entries as u64).saturating_mul(4)
    }

    fn undo(
        &self,
        mut pixels: Backing<u32>,
        height: usize,
        scratch: Option<&Scratch>,
    ) -> Result<Backing<u32>, Unreadable> {
        match self {
            Self::Predictor { width, bits, modes } => {
                unpredict(&mut pixels, *width, height, *bits, modes)?;
                Ok(pixels)
            }
            Self::CrossColour {
                width,
                bits,
                multipliers,
            } => {
                uncross(&mut pixels, *width, *bits, multipliers)?;
                Ok(pixels)
            }
            Self::SubtractGreen => {
                for at in 0..pixels.len() {
                    let pixel = pixels.get(at)?;
                    let green = (pixel >> 8) & 0xff;
                    let red = ((pixel >> 16) + green) & 0xff;
                    let blue = pixel.wrapping_add(green) & 0xff;
                    let alpha_green = pixel & 0xff00_ff00; // theme-ratchet: content
                    pixels.set(at, alpha_green | (red << 16) | blue)?;
                }
                Ok(pixels)
            }
            Self::ColourIndexing {
                width,
                bits,
                palette,
            } => unindex(&pixels, *width, height, *bits, palette, scratch),
        }
    }
}

/// Reads the transforms in front of the image, in the order they were
/// written, and the width the image under them is coded at, which packing
/// a palette's indexes makes narrower.
fn read_transforms(
    bits: &mut Bits<'_>,
    width: usize,
    height: usize,
    scratch: Option<&Scratch>,
) -> Result<(Vec<Transform>, usize), Unreadable> {
    let mut transforms = Vec::with_capacity(4);
    let mut seen = [false; 4];
    let mut width = width;
    while bits.read(1)? == 1 {
        let kind = bits.read(2)? as usize;
        if std::mem::replace(&mut seen[kind], true) {
            return Err(damaged("its lossless stream applies one transform twice"));
        }
        transforms.push(match kind {
            0 | 1 => {
                let block = bits.read(3)? + 2;
                let data = entropy_image(
                    bits,
                    subsample(width, block),
                    subsample(height, block),
                    scratch,
                )?;
                if kind == 0 {
                    Transform::Predictor {
                        width,
                        bits: block,
                        modes: data,
                    }
                } else {
                    Transform::CrossColour {
                        width,
                        bits: block,
                        multipliers: data,
                    }
                }
            }
            2 => Transform::SubtractGreen,
            _ => {
                let colours = bits.read(8)? as usize + 1;
                let mut palette = entropy_image(bits, colours, 1, scratch)?;
                // Each entry is stored as its difference from the one before.
                let mut previous = 0;
                for at in 0..palette.len() {
                    previous = add(palette.get(at)?, previous);
                    palette.set(at, previous)?;
                }
                let packing = match colours {
                    0..=2 => 3,
                    3..=4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                let full = width;
                width = subsample(width, packing);
                Transform::ColourIndexing {
                    width: full,
                    bits: packing,
                    palette,
                }
            }
        });
    }
    Ok((transforms, width))
}

const fn subsample(size: usize, bits: u32) -> usize {
    (size + (1 << bits) - 1) >> bits
}

/// The colour cache a coded image uses, as the number of bits of its
/// index: nought for none.
fn colour_cache(bits: &mut Bits<'_>) -> Result<u32, Unreadable> {
    if bits.read(1)? == 0 {
        return Ok(0);
    }
    let cache = bits.read(4)?;
    if !(1..=11).contains(&cache) {
        return Err(damaged(format!(
            "its lossless stream names a colour cache of {cache} bits"
        )));
    }
    Ok(cache)
}

/// A small picture inside the stream — a transform's data, a palette, or
/// the map of which prefix codes each area uses — coded with one set of
/// prefix codes.
fn entropy_image(
    bits: &mut Bits<'_>,
    width: usize,
    height: usize,
    scratch: Option<&Scratch>,
) -> Result<Backing<u32>, Unreadable> {
    let cache = colour_cache(bits)?;
    let mut list = GroupStore::new(1, cache, scratch)?;
    list.set(0, Group::read(bits, cache)?)?;
    let groups = Groups { map: None, list };
    pixels(bits, width, height, cache, &groups, scratch)
}

/// The bytes of the map of which prefix codes each area of the picture
/// coded `width` by `height` uses, read ahead of `bits` without moving it:
/// nothing when one set is used throughout.
fn code_map(bits: &Bits<'_>, width: usize, height: usize) -> Result<u64, Unreadable> {
    let mut ahead = bits.clone();
    colour_cache(&mut ahead)?;
    if ahead.read(1)? == 0 {
        return Ok(0);
    }
    let block = ahead.read(3)? + 2;
    Ok((subsample(width, block) as u64)
        .saturating_mul(subsample(height, block) as u64)
        .saturating_mul(4))
}

fn main_image(
    bits: &mut Bits<'_>,
    width: usize,
    height: usize,
    scratch: Option<&Scratch>,
) -> Result<Backing<u32>, Unreadable> {
    let cache = colour_cache(bits)?;
    let groups = if bits.read(1)? == 1 {
        let block = bits.read(3)? + 2;
        let across = subsample(width, block);
        let mut codes = entropy_image(bits, across, subsample(height, block), scratch)?;
        let mut count = 0;
        for at in 0..codes.len() {
            let code = (codes.get(at)? >> 8) & 0xffff;
            codes.set(at, code)?;
            count = count.max(code as usize + 1);
        }
        // Read all named sets, retaining only sets used by an area.
        let mut kept = Backing::new(count, u32::MAX, scratch)?;
        for at in 0..codes.len() {
            kept.set(codes.get(at)? as usize, 0)?;
        }
        let mut used = 0;
        for at in 0..kept.len() {
            if kept.get(at)? == 0 {
                kept.set(at, used)?;
                used += 1;
            }
        }
        for at in 0..codes.len() {
            codes.set(at, kept.get(codes.get(at)? as usize)?)?;
        }
        let mut list = GroupStore::new(used as usize, cache, scratch)?;
        for at in 0..kept.len() {
            let group = Group::read(bits, cache)?;
            let slot = kept.get(at)?;
            if slot != u32::MAX {
                list.set(slot as usize, group)?;
            }
        }
        Groups {
            map: Some(Map {
                block,
                across,
                codes,
            }),
            list,
        }
    } else {
        let mut list = GroupStore::new(1, cache, scratch)?;
        list.set(0, Group::read(bits, cache)?)?;
        Groups { map: None, list }
    };
    pixels(bits, width, height, cache, &groups, scratch)
}

/// Which set of prefix codes each area of the picture uses.
struct Map {
    block: u32,
    across: usize,
    codes: Backing<u32>,
}

/// Every set of prefix codes one coded image uses. Serialized tables keep
/// a source-sized number of groups in the same backing as the image; only
/// the current group's bounded tables are expanded for entropy decoding.
struct Groups {
    map: Option<Map>,
    list: GroupStore,
}

impl Groups {
    fn index(&self, x: usize, y: usize) -> Result<usize, Unreadable> {
        match &self.map {
            None => Ok(0),
            Some(map) => Ok(map
                .codes
                .get((y >> map.block) * map.across + (x >> map.block))?
                as usize),
        }
    }
}

enum GroupStore {
    Memory(Vec<Group>),
    Indexed {
        data: crate::picture::scratch::Array<u16>,
        count: usize,
        stride: usize,
    },
}

impl GroupStore {
    fn new(count: usize, cache: u32, scratch: Option<&Scratch>) -> Result<Self, Unreadable> {
        let cache_size = if cache > 0 { 1 << cache } else { 0 };
        let Some(scratch) = scratch else {
            // A set costs a few bytes of the stream and holds kilobytes: its
            // five codes' tables and at most every symbol of their alphabets.
            // Admitted all together, since each set's own symbols are small.
            let symbols = 256 + 24 + cache_size + 3 * 256 + 40;
            let each = std::mem::size_of::<Group>() + symbols * std::mem::size_of::<u16>();
            memory::admit(None, (count as u64).saturating_mul(each as u64))?;
            return room(count).map(Self::Memory);
        };
        // Each code stores its singleton, symbol count, 256 fast entries,
        // sixteen counts, and at most its alphabet's symbols.
        let stride = 5 * 274 + 280 + cache_size + 3 * 256 + 40;
        Ok(Self::Indexed {
            data: scratch.array(count.checked_mul(stride).ok_or(Unreadable::OutOfMemory)?, 0)?,
            count,
            stride,
        })
    }

    fn set(&mut self, index: usize, group: Group) -> Result<(), Unreadable> {
        match self {
            Self::Memory(groups) => {
                if index != groups.len() {
                    return Err(damaged(
                        "its lossless stream names prefix codes it does not have",
                    ));
                }
                groups.push(group);
            }
            Self::Indexed {
                data,
                count,
                stride,
            } => {
                if index >= *count {
                    return Err(damaged(
                        "its lossless stream names prefix codes it does not have",
                    ));
                }
                let mut at = index * *stride;
                for code in [
                    &group.green,
                    &group.red,
                    &group.blue,
                    &group.alpha,
                    &group.distance,
                ] {
                    data.set(at, code.only.unwrap_or(u16::MAX))?;
                    data.set(at + 1, code.symbols.len() as u16)?;
                    data.write(at + 2, &code.fast)?;
                    data.write(at + 258, &code.counts)?;
                    data.write(at + 274, &code.symbols)?;
                    at += 274 + code.symbols.len();
                }
            }
        }
        Ok(())
    }

    fn get(&self, index: usize) -> Result<Cow<'_, Group>, Unreadable> {
        match self {
            Self::Memory(groups) => groups
                .get(index)
                .map(Cow::Borrowed)
                .ok_or_else(|| damaged("its lossless stream names prefix codes it does not have")),
            Self::Indexed {
                data,
                count,
                stride,
            } => {
                if index >= *count {
                    return Err(damaged(
                        "its lossless stream names prefix codes it does not have",
                    ));
                }
                let mut at = index * *stride;
                let mut read = || -> Result<Code, Unreadable> {
                    let only = data.get(at)?;
                    let count = data.get(at + 1)? as usize;
                    let mut code = Code {
                        only: (only != u16::MAX).then_some(only),
                        fast: [0; 256],
                        counts: [0; 16],
                        symbols: room(count)?,
                    };
                    code.symbols.resize(count, 0);
                    data.read(at + 2, &mut code.fast)?;
                    data.read(at + 258, &mut code.counts)?;
                    data.read(at + 274, &mut code.symbols)?;
                    at += 274 + count;
                    Ok(code)
                };
                Ok(Cow::Owned(Group {
                    green: read()?,
                    red: read()?,
                    blue: read()?,
                    alpha: read()?,
                    distance: read()?,
                }))
            }
        }
    }
}

#[derive(Clone)]
struct Group {
    /// Green, or the length of a copy, or an entry of the colour cache.
    green: Code,
    red: Code,
    blue: Code,
    alpha: Code,
    distance: Code,
}

impl Group {
    fn read(bits: &mut Bits<'_>, cache: u32) -> Result<Self, Unreadable> {
        let cache_size = if cache > 0 { 1 << cache } else { 0 };
        Ok(Self {
            green: Code::read(bits, 256 + 24 + cache_size)?,
            red: Code::read(bits, 256)?,
            blue: Code::read(bits, 256)?,
            alpha: Code::read(bits, 256)?,
            distance: Code::read(bits, 40)?,
        })
    }
}

fn pixels(
    bits: &mut Bits<'_>,
    width: usize,
    height: usize,
    cache_bits: u32,
    groups: &Groups,
    scratch: Option<&Scratch>,
) -> Result<Backing<u32>, Unreadable> {
    let total = width.checked_mul(height).ok_or(Unreadable::OutOfMemory)?;
    let mut out = Backing::new(total, 0, scratch)?;
    // The colour cache is bounded by the format to 2048 entries.
    let mut cache = vec![0_u32; if cache_bits > 0 { 1 << cache_bits } else { 0 }];
    let mut at = 0;
    let mut group_index = groups.index(0, 0)?;
    let mut group = groups.list.get(group_index)?;
    while at < total {
        let index = groups.index(at % width, at / width)?;
        if index != group_index {
            group = groups.list.get(index)?;
            group_index = index;
        }
        let start = at;
        let green = group.green.decode(bits)?;
        match green {
            0..=255 => {
                let red = group.red.decode(bits)?;
                let blue = group.blue.decode(bits)?;
                let alpha = group.alpha.decode(bits)?;
                out.set(
                    at,
                    (u32::from(alpha) << 24)
                        | (u32::from(red) << 16)
                        | (u32::from(green) << 8)
                        | u32::from(blue),
                )?;
                at += 1;
            }
            256..=279 => {
                let length = prefix_value(bits, green - 256)?;
                let symbol = group.distance.decode(bits)?;
                let distance = plane_distance(prefix_value(bits, symbol)?, width);
                if distance > at {
                    return Err(damaged(
                        "its lossless stream copies from before its first pixel",
                    ));
                }
                if length > total - at {
                    return Err(damaged("its lossless stream copies past its last pixel"));
                }
                for _ in 0..length {
                    out.set(at, out.get(at - distance)?)?;
                    at += 1;
                }
            }
            _ => {
                let pixel = cache
                    .get(usize::from(green - 280))
                    .copied()
                    .ok_or_else(|| {
                        damaged("its lossless stream names a colour its cache cannot hold")
                    })?;
                out.set(at, pixel)?;
                at += 1;
            }
        }
        if cache_bits > 0 {
            for index in start..at {
                let pixel = out.get(index)?;
                cache[(pixel.wrapping_mul(0x1e35_a7bd) >> (32 - cache_bits)) as usize] = pixel;
            }
        }
    }
    Ok(out)
}

/// The length or distance a prefix symbol and its extra bits stand for.
fn prefix_value(bits: &mut Bits<'_>, symbol: u16) -> Result<usize, Unreadable> {
    let symbol = u32::from(symbol);
    if symbol < 4 {
        return Ok(symbol as usize + 1);
    }
    let extra = (symbol - 2) >> 1;
    let offset = (2 + (symbol & 1)) << extra;
    Ok((offset + bits.read(extra)?) as usize + 1)
}

/// How far back a distance code reaches: the first 120 codes name the
/// pixels nearest above and to either side by their offsets, the rest a
/// plain distance in pixels.
fn plane_distance(code: usize, width: usize) -> usize {
    match code.checked_sub(1).and_then(|index| NEAR.get(index)) {
        Some(&(across, down)) => {
            let reach = isize::from(across) + isize::from(down) * width as isize;
            usize::try_from(reach).unwrap_or(0).max(1)
        }
        None => code.saturating_sub(120).max(1),
    }
}

/// The offsets (to the left as negative, and up) the first 120 distance
/// codes name, nearest first: the table of the lossless specification,
/// section 3.6.2.
#[rustfmt::skip]
const NEAR: [(i8, i8); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2),
    (2, 1), (-2, 1), (2, 2), (-2, 2), (0, 3), (3, 0), (1, 3), (-1, 3),
    (3, 1), (-3, 1), (2, 3), (-2, 3), (3, 2), (-3, 2), (0, 4), (4, 0),
    (1, 4), (-1, 4), (4, 1), (-4, 1), (3, 3), (-3, 3), (2, 4), (-2, 4),
    (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0),
    (1, 5), (-1, 5), (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2),
    (4, 4), (-4, 4), (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0),
    (1, 6), (-1, 6), (6, 1), (-6, 1), (2, 6), (-2, 6), (6, 2), (-6, 2),
    (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6), (6, 3), (-6, 3),
    (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1),
    (4, 6), (-4, 6), (6, 4), (-6, 4), (2, 7), (-2, 7), (7, 2), (-7, 2),
    (3, 7), (-3, 7), (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5),
    (8, 0), (4, 7), (-4, 7), (7, 4), (-7, 4), (8, 1), (8, 2), (6, 6),
    (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5), (8, 4), (6, 7),
    (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];

/// The order a normal prefix code's code-length code lengths are written
/// in.
const LENGTH_ORDER: [usize; 19] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];

#[derive(Clone)]
struct Code {
    /// The one symbol of a code that has only one, which takes no bits.
    only: Option<u16>,
    /// For every value of the next eight bits, the symbol whose code they
    /// begin with in the low twelve bits and the code's length above them,
    /// or nought where the code is longer than eight bits.
    fast: [u16; 256],
    counts: [u16; 16],
    /// The symbols in the order of their codes.
    symbols: Vec<u16>,
}

impl Code {
    /// Reads one prefix code over an alphabet of `alphabet` symbols: either
    /// one or two symbols named outright, or a code length for every symbol,
    /// themselves coded with a small prefix code of their own.
    fn read(bits: &mut Bits<'_>, alphabet: usize) -> Result<Self, Unreadable> {
        let mut lengths = vec![0_u8; alphabet];
        if bits.read(1)? == 1 {
            let two = bits.read(1)? == 1;
            let first_bits = if bits.read(1)? == 1 { 8 } else { 1 };
            let mut symbols = vec![bits.read(first_bits)?];
            if two {
                symbols.push(bits.read(8)?);
            }
            for symbol in symbols {
                *lengths.get_mut(symbol as usize).ok_or_else(|| {
                    damaged("its lossless stream names a symbol past its alphabet")
                })? = 1;
            }
            return Self::from_lengths(&lengths);
        }
        let mut length_lengths = [0_u8; 19];
        let count = bits.read(4)? as usize + 4;
        for &at in LENGTH_ORDER.iter().take(count) {
            length_lengths[at] = bits.read(3)? as u8;
        }
        let length_code = Self::from_lengths(&length_lengths)?;
        let mut limit = if bits.read(1)? == 1 {
            let width = 2 + 2 * bits.read(3)?;
            let limit = 2 + bits.read(width)? as usize;
            if limit > alphabet {
                return Err(damaged(
                    "its lossless stream codes more lengths than its alphabet has",
                ));
            }
            limit
        } else {
            alphabet
        };
        let mut previous = 8;
        let mut symbol = 0;
        while symbol < alphabet && limit > 0 {
            limit -= 1;
            let code = length_code.decode(bits)?;
            if code < 16 {
                lengths[symbol] = code as u8;
                symbol += 1;
                if code != 0 {
                    previous = code as u8;
                }
                continue;
            }
            let (extra, base, length) = match code {
                16 => (2, 3, previous),
                17 => (3, 3, 0),
                _ => (7, 11, 0),
            };
            let repeat = bits.read(extra)? as usize + base;
            let run = lengths.get_mut(symbol..symbol + repeat).ok_or_else(|| {
                damaged("its lossless stream repeats a code length past its alphabet")
            })?;
            run.fill(length);
            symbol += repeat;
        }
        Self::from_lengths(&lengths)
    }

    /// The canonical code with these code lengths, of which nought means a
    /// symbol has no code. A code must be complete, so that every string of
    /// bits means something, unless it has a single symbol.
    fn from_lengths(lengths: &[u8]) -> Result<Self, Unreadable> {
        let mut counts = [0_u16; 16];
        for &length in lengths {
            let count = counts.get_mut(usize::from(length)).ok_or_else(|| {
                damaged("its lossless stream holds a code longer than fifteen bits")
            })?;
            *count += 1;
        }
        counts[0] = 0;
        let coded: usize = counts.iter().map(|count| usize::from(*count)).sum();
        let mut code = Self {
            only: None,
            fast: [0; 256],
            counts,
            symbols: Vec::new(),
        };
        if coded == 0 {
            return Err(damaged(
                "its lossless stream holds a prefix code with no symbols",
            ));
        }
        if coded == 1 {
            let symbol = lengths.iter().position(|length| *length != 0).unwrap_or(0);
            code.only = Some(symbol as u16);
            return Ok(code);
        }
        let mut open = 1_i32;
        for &count in &counts[1..] {
            open = 2 * open - i32::from(count);
            if open < 0 {
                return Err(damaged(
                    "its lossless stream holds a prefix code with too many codes",
                ));
            }
        }
        if open != 0 {
            return Err(damaged(
                "its lossless stream holds a prefix code that is not complete",
            ));
        }
        let mut next = [0_u16; 16];
        let mut offsets = [0_usize; 16];
        for length in 1..16 {
            next[length] = (next[length - 1] + counts[length - 1]) << 1;
            offsets[length] = offsets[length - 1] + usize::from(counts[length - 1]);
        }
        code.symbols = room(coded)?;
        code.symbols.resize(coded, 0);
        for (symbol, &length) in lengths.iter().enumerate() {
            if length == 0 {
                continue;
            }
            let length = usize::from(length);
            if let Some(slot) = code.symbols.get_mut(offsets[length]) {
                *slot = symbol as u16;
            }
            offsets[length] += 1;
            let value = next[length];
            next[length] += 1;
            if length <= 8 {
                // The stream holds a code's first bit first, which is its
                // most significant: reversed, it is the low bits of a
                // window read least significant first.
                let reversed = value.reverse_bits() >> (16 - length);
                let entry = symbol as u16 | ((length as u16) << 12);
                for slot in code
                    .fast
                    .iter_mut()
                    .skip(usize::from(reversed))
                    .step_by(1 << length)
                {
                    *slot = entry;
                }
            }
        }
        Ok(code)
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, Unreadable> {
        if let Some(symbol) = self.only {
            return Ok(symbol);
        }
        let window = bits.peek();
        let entry = self.fast[(window & 0xff) as usize];
        let length = u32::from(entry >> 12);
        if length != 0 {
            bits.skip(length)?;
            return Ok(entry & 0xfff);
        }
        // Longer than eight bits: walk the code lengths from the shortest,
        // as a canonical code is defined.
        let (mut code, mut first, mut index) = (0_i32, 0_i32, 0_i32);
        for length in 1..16 {
            code |= ((window >> (length - 1)) & 1) as i32;
            let count = i32::from(self.counts[length as usize]);
            if code - first < count {
                bits.skip(length)?;
                return self
                    .symbols
                    .get((index + code - first) as usize)
                    .copied()
                    .ok_or_else(|| {
                        damaged("its lossless stream holds a code no prefix code defines")
                    });
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(damaged(
            "its lossless stream holds a code no prefix code defines",
        ))
    }
}

/// The bits of a lossless stream, read least significant first.
#[derive(Clone)]
struct Bits<'a> {
    data: &'a [u8],
    next: usize,
    buffer: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            next: 0,
            buffer: 0,
            count: 0,
        }
    }

    fn refill(&mut self) {
        while self.count <= 56 {
            let Some(&byte) = self.data.get(self.next) else {
                return;
            };
            self.buffer |= u64::from(byte) << self.count;
            self.next += 1;
            self.count += 8;
        }
    }

    /// The next `count` bits, at most 32 of them.
    fn read(&mut self, count: u32) -> Result<u32, Unreadable> {
        if self.count < count {
            self.refill();
            if self.count < count {
                return Err(Unreadable::Truncated);
            }
        }
        let value = (self.buffer & ((1_u64 << count) - 1)) as u32;
        self.buffer >>= count;
        self.count -= count;
        Ok(value)
    }

    /// The next fifteen bits without taking them, with zeros past the end:
    /// the longest code there is.
    fn peek(&mut self) -> u32 {
        if self.count < 15 {
            self.refill();
        }
        (self.buffer & 0x7fff) as u32
    }

    fn skip(&mut self, count: u32) -> Result<(), Unreadable> {
        if self.count < count {
            return Err(Unreadable::Truncated);
        }
        self.buffer >>= count;
        self.count -= count;
        Ok(())
    }
}

/// Two pixels added channel by channel, each modulo 256.
const fn add(a: u32, b: u32) -> u32 {
    let alpha_green = (a & 0xff00_ff00).wrapping_add(b & 0xff00_ff00) & 0xff00_ff00; // theme-ratchet: content
    let red_blue = (a & 0x00ff_00ff).wrapping_add(b & 0x00ff_00ff) & 0x00ff_00ff;
    alpha_green | red_blue
}

/// The mean of two pixels, channel by channel, rounded down.
const fn average(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefe_fefe) >> 1) + (a & b)
}

const fn channels(pixel: u32) -> [i32; 4] {
    [
        (pixel >> 24) as i32,
        ((pixel >> 16) & 0xff) as i32,
        ((pixel >> 8) & 0xff) as i32,
        (pixel & 0xff) as i32,
    ]
}

/// A pixel from channels already in range, alpha first.
fn pixel_of(channels: [i32; 4]) -> u32 {
    channels
        .iter()
        .fold(0, |pixel, channel| (pixel << 8) | (*channel as u32 & 0xff))
}

/// Whichever of the left and top pixels is nearer to the gradient
/// left + top − top-left, by the sum of the channels' distances.
fn select(left: u32, top: u32, top_left: u32) -> u32 {
    let distance = |a: u32, b: u32| {
        channels(a)
            .iter()
            .zip(channels(b))
            .map(|(a, b)| (a - b).abs())
            .sum::<i32>()
    };
    // The estimate's distance to left is top's from top-left, and to top
    // left's from top-left.
    if distance(top, top_left) < distance(left, top_left) {
        left
    } else {
        top
    }
}

fn clamped_gradient(a: u32, b: u32, c: u32) -> u32 {
    let (a, b, c) = (channels(a), channels(b), channels(c));
    pixel_of([0, 1, 2, 3].map(|at| (a[at] + b[at] - c[at]).clamp(0, 255))) // theme-ratchet: content
}

fn clamped_half_gradient(a: u32, b: u32) -> u32 {
    let (a, b) = (channels(a), channels(b));
    pixel_of([0, 1, 2, 3].map(|at| (a[at] + (a[at] - b[at]) / 2).clamp(0, 255)))
    // theme-ratchet: content
}

fn predict(mode: u32, left: u32, top: u32, top_left: u32, top_right: u32) -> u32 {
    match mode {
        1 => left,
        2 => top,
        3 => top_right,
        4 => top_left,
        5 => average(average(left, top_right), top),
        6 => average(left, top_left),
        7 => average(left, top),
        8 => average(top_left, top),
        9 => average(top, top_right),
        10 => average(average(left, top_left), average(top, top_right)),
        11 => select(left, top, top_left),
        12 => clamped_gradient(left, top, top_left),
        13 => clamped_half_gradient(average(left, top), top_left),
        // Modes 0, 14, and 15 all map to opaque black (matching libwebp).
        _ => 0xff00_0000, // theme-ratchet: content
    }
}

/// Undoes the predictor transform row by row: (0,0) predicts opaque black, row 0 uses left, column
/// 0 uses top, and interior pixels use their block mode.
/// In the last column, top-right wraps to the first pixel of the current row per stream order.
fn unpredict(
    pixels: &mut Backing<u32>,
    width: usize,
    height: usize,
    bits: u32,
    modes: &Backing<u32>,
) -> Result<(), Unreadable> {
    if pixels.len() != width * height {
        return Err(damaged(
            "its lossless picture changes size between transforms",
        ));
    }
    if pixels.len() == 0 {
        return Ok(());
    }
    let across = subsample(width, bits);
    let mut left = 0xff00_0000; // theme-ratchet: content
    for x in 0..width {
        left = add(pixels.get(x)?, left);
        pixels.set(x, left)?;
    }
    for y in 1..height {
        let start = y * width;
        let first = add(pixels.get(start)?, pixels.get(start - width)?);
        pixels.set(start, first)?;
        let mut left = first;
        for x in 1..width {
            let mode = (modes.get_or((y >> bits) * across + (x >> bits), 0)? >> 8) & 0xf;
            let above = start - width + x;
            let top_right = if x + 1 < width {
                pixels.get(above + 1)?
            } else {
                first
            };
            let prediction = predict(
                mode,
                left,
                pixels.get(above)?,
                pixels.get(above - 1)?,
                top_right,
            );
            left = add(pixels.get(start + x)?, prediction);
            pixels.set(start + x, left)?;
        }
    }
    Ok(())
}

/// Undoes cross-colour with the original signed-byte integer arithmetic.
fn uncross(
    pixels: &mut Backing<u32>,
    width: usize,
    bits: u32,
    multipliers: &Backing<u32>,
) -> Result<(), Unreadable> {
    let across = subsample(width, bits);
    let share = |multiplier: u32, channel: u32| -> u32 {
        ((i32::from(multiplier as u8 as i8) * i32::from(channel as u8 as i8)) >> 5) as u32
    };
    for at in 0..pixels.len() {
        let (x, y) = (at % width.max(1), at / width.max(1));
        let element = multipliers.get_or((y >> bits) * across + (x >> bits), 0)?;
        let pixel = pixels.get(at)?;
        let green = pixel >> 8;
        let red = ((pixel >> 16).wrapping_add(share(element, green))) & 0xff;
        let blue = pixel
            .wrapping_add(share(element >> 8, green))
            .wrapping_add(share(element >> 16, red))
            & 0xff;
        pixels.set(at, (pixel & 0xff00_ff00) | (red << 16) | blue)?; // theme-ratchet: content
    }
    Ok(())
}

/// Unpack palette indexes, retaining transparent black for missing colours.
fn unindex(
    packed: &Backing<u32>,
    width: usize,
    height: usize,
    bits: u32,
    palette: &Backing<u32>,
    scratch: Option<&Scratch>,
) -> Result<Backing<u32>, Unreadable> {
    let packed_width = subsample(width, bits);
    if packed.len() != packed_width * height {
        return Err(damaged(
            "its lossless picture changes size between transforms",
        ));
    }
    let mut out = Backing::new(
        width.checked_mul(height).ok_or(Unreadable::OutOfMemory)?,
        0,
        scratch,
    )?;
    let index_bits = 8 >> bits;
    let index_mask = (1 << index_bits) - 1;
    let within = (1 << bits) - 1;
    for y in 0..height {
        for x in 0..width {
            let byte = (packed.get(y * packed_width + (x >> bits))? >> 8) & 0xff;
            let index = (byte >> ((x & within) as u32 * index_bits)) & index_mask;
            out.set(y * width + x, palette.get_or(index as usize, 0)?)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{
        colour_cache, decode_stream, plane_distance, prefix_value, read_transforms, size, unindex,
        Bits, Code, Transform,
    };

    #[test]
    fn a_lossless_picture_is_charged_for_what_its_transforms_and_codes_hold() {
        use crate::picture::memory::{largest_attempt, with_free, Shortfall};
        use crate::picture::Unreadable;
        // 12000 by 12000 pixels at 4 bytes each.
        let pixels = 576_000_000;
        let refused = |stream: &[u8], free: u64| {
            with_free(Some(free), || {
                let refused = decode_stream(stream, 12_000, 12_000);
                assert_eq!(largest_attempt(), 0, "refused before anything was tried");
                refused
            })
        };
        let shortfall = |needed| {
            Err(Unreadable::NeedsMemory(Shortfall {
                size: Some((12_000, 12_000)),
                needed,
                free: Some(pixels - 1),
            }))
        };
        // No transforms, no colour cache and one set of prefix codes: the
        // pixels alone, not twice them and three maps.
        assert_eq!(refused(&[0b000], pixels - 1), shortfall(pixels));
        // Subtracting green is undone in place and holds nothing more.
        assert_eq!(refused(&[0b00_0101], pixels - 1), shortfall(pixels));
        // A map of code areas of 4 by 4 pixels is held beside the pixels.
        let map = 3_000 * 3_000 * 4;
        assert_eq!(refused(&[0b100], pixels - 1), shortfall(pixels + map));
    }

    #[test]
    fn every_set_of_prefix_codes_is_admitted_with_its_symbols_before_any_is_read() {
        use crate::picture::memory::{largest_attempt, with_free};
        use crate::picture::Unreadable;
        // The most sets a picture can name, with the largest colour cache:
        // a stream of a few hundred kilobytes can ask for all of them.
        let count = 1 << 16;
        let each = std::mem::size_of::<super::Group>() + 2 * (256 + 24 + 2048 + 3 * 256 + 40);
        let needed = (count * each) as u64;
        let refused = with_free(Some(needed - 1), || {
            let refused = super::GroupStore::new(count, 11, None).map(|_| ());
            assert_eq!(largest_attempt(), 0, "refused before anything was tried");
            refused
        });
        let Err(Unreadable::NeedsMemory(shortfall)) = refused else {
            panic!("{:?}", refused.map(|()| "kept"));
        };
        assert_eq!(
            (shortfall.needed, shortfall.free),
            (needed, Some(needed - 1))
        );
        assert!(with_free(Some(needed), || super::GroupStore::new(16, 11, None)).is_ok());
    }
    use crate::picture::webp::decode;
    use crate::picture::webp::tests::{chunk, matches, Reference, LOSSLESS, PALETTE, ROOMY};
    use crate::picture::Unreadable;

    /// `webp-lossless.webp`, 128 by 96, as Pillow/libwebp decodes it.
    const LOSSLESS_REFERENCE: Reference = Reference {
        width: 128,
        height: 96,
        hash: 0x087e37dcb606b837,
        spots: &[
            (0, 0, 0xff553c1e),
            (100, 10, 0xffc81a8e),
            (20, 70, 0xff000000),
            (127, 95, 0xff2060df),
            (30, 20, 0xffa28970),
        ],
    };

    /// `webp-lossless-palette.webp`, 64 by 48, as Pillow/libwebp decodes it.
    const PALETTE_REFERENCE: Reference = Reference {
        width: 64,
        height: 48,
        hash: 0x3ff4aef0d5cbb137,
        spots: &[
            (0, 0, 0xffff0000),
            (20, 2, 0xffffffff),
            (40, 24, 0xfffadc28),
            (63, 47, 0xff000000),
            (30, 30, 0xfffadc28),
        ],
    };

    #[test]
    fn a_lossless_picture_reads_back_pixel_for_pixel() {
        let picture = decode(LOSSLESS, ROOMY).expect("a lossless WebP");
        matches(&picture, &LOSSLESS_REFERENCE);
    }

    #[test]
    fn a_picture_of_six_colours_reads_back_pixel_for_pixel() {
        let picture = decode(PALETTE, ROOMY).expect("a lossless WebP with a palette");
        matches(&picture, &PALETTE_REFERENCE);
    }

    /// Inspects a VP8L fixture's `(transforms_with_palette_bits, cache_bits, has_code_map)`.
    fn makeup(file: &[u8]) -> (Vec<(usize, u32)>, u32, bool) {
        let data = chunk(file, b"VP8L");
        let (width, height) = size(&data).expect("a lossless header");
        let mut bits = Bits::new(&data[5..]);
        let (transforms, _) = read_transforms(&mut bits, width as usize, height as usize, None)
            .expect("the transforms");
        let cache = colour_cache(&mut bits).expect("the colour cache");
        let areas = bits.read(1).expect("the flag") == 1;
        let kinds = transforms
            .iter()
            .map(|transform| match transform {
                Transform::Predictor { bits, .. } => (0, *bits),
                Transform::CrossColour { bits, .. } => (1, *bits),
                Transform::SubtractGreen => (2, 0),
                Transform::ColourIndexing { bits, .. } => (3, *bits),
            })
            .collect();
        (kinds, cache, areas)
    }

    #[test]
    fn the_fixtures_exercise_every_transform_a_cache_and_areas_of_codes() {
        // So that the two comparisons above prove each of these: libwebp
        // chose them for the pictures `fixtures/webp.py` drew.
        let (transforms, cache, areas) = makeup(LOSSLESS);
        for kind in [0, 1, 2] {
            assert!(
                transforms.iter().any(|(found, _)| *found == kind),
                "transform {kind} of {transforms:?}"
            );
        }
        assert!(cache > 0, "a colour cache");
        assert!(areas, "prefix codes that change from area to area");
        // Six colours: two indexes to a byte.
        let (transforms, ..) = makeup(PALETTE);
        assert!(transforms.contains(&(3, 1)), "{transforms:?}");
    }

    /// Writes bits least significant first, as the stream is read.
    #[derive(Default)]
    struct Writer {
        bytes: Vec<u8>,
        used: u32,
    }

    impl Writer {
        fn put(&mut self, value: u32, count: u32) -> &mut Self {
            for bit in 0..count {
                if self.used.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                if (value >> bit) & 1 == 1 {
                    *self.bytes.last_mut().expect("a byte") |= 1 << (self.used % 8);
                }
                self.used += 1;
            }
            self
        }

        /// A prefix code of one symbol, which takes no bits to read.
        fn single(&mut self, symbol: u32) -> &mut Self {
            self.put(1, 1).put(0, 1).put(1, 1).put(symbol, 8)
        }
    }

    #[test]
    fn a_stream_written_by_hand_decodes_to_its_one_colour() {
        // No transform, no colour cache, one set of codes; green, red, blue
        // and alpha each a code of one symbol, so the pixels take no bits.
        let mut stream = Writer::default();
        stream.put(0, 1).put(0, 1).put(0, 1);
        stream
            .single(0x40)
            .single(0x80)
            .single(0xc0)
            .single(0xff)
            .single(0);
        let pixels = decode_stream(&stream.bytes, 3, 2).expect("a stream");
        assert_eq!(pixels, vec![0xff80_40c0; 6]);
    }

    #[test]
    fn a_two_symbol_code_spends_one_bit_a_pixel() {
        let mut stream = Writer::default();
        stream.put(0, 1).put(0, 1).put(0, 1);
        // Green: two symbols, 0x10 and 0x20.
        stream
            .put(1, 1)
            .put(1, 1)
            .put(1, 1)
            .put(0x10, 8)
            .put(0x20, 8);
        stream.single(0).single(0).single(0xff).single(0);
        stream.put(0b0110, 4);
        let pixels = decode_stream(&stream.bytes, 4, 1).expect("a stream");
        assert_eq!(
            pixels,
            vec![0xff00_1000, 0xff00_2000, 0xff00_2000, 0xff00_1000]
        );
        // One pixel more than the stream holds bits for.
        assert_eq!(
            decode_stream(&stream.bytes, 9, 1),
            Err(Unreadable::Truncated)
        );
    }

    #[test]
    fn a_colour_cache_past_eleven_bits_is_refused_by_its_size() {
        let mut stream = Writer::default();
        stream.put(0, 1).put(1, 1).put(12, 4);
        assert_eq!(
            decode_stream(&stream.bytes, 1, 1),
            Err(Unreadable::Damaged(
                "its lossless stream names a colour cache of 12 bits".to_owned()
            ))
        );
    }

    #[test]
    fn a_transform_given_twice_is_refused() {
        let mut stream = Writer::default();
        stream.put(1, 1).put(2, 2).put(1, 1).put(2, 2);
        assert!(matches!(
            decode_stream(&stream.bytes, 1, 1),
            Err(Unreadable::Damaged(_))
        ));
    }

    #[test]
    fn prefix_codes_must_be_complete_unless_they_have_one_symbol() {
        assert!(Code::from_lengths(&[1, 1]).is_ok());
        assert!(Code::from_lengths(&[1, 2, 2]).is_ok());
        assert!(Code::from_lengths(&[1, 1, 1]).is_err(), "too many codes");
        assert!(Code::from_lengths(&[1, 2]).is_err(), "a code left over");
        assert!(Code::from_lengths(&[0, 0]).is_err(), "no symbol at all");
        let single = Code::from_lengths(&[0, 0, 7]).expect("one symbol");
        let mut bits = Bits::new(&[]);
        assert_eq!(single.decode(&mut bits), Ok(2));
    }

    #[test]
    fn a_canonical_code_reads_its_symbols_shortest_first() {
        // Lengths 2, 1, 3, 3, and a long tail past the eight bits read at
        // once: codes 10, 0, 110, 1110 and fifteen-bit ones beyond.
        let mut lengths = vec![2, 1, 3, 4, 0];
        lengths.extend([5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 15]);
        let code = Code::from_lengths(&lengths).expect("a complete code");
        let mut writer = Writer::default();
        // Each code is written first bit first.
        let codes: [(u32, u32); 5] = [
            (0b10, 2),
            (0b0, 1),
            (0b110, 3),
            (0b1110, 4),
            (0b111_1111_1111_1111, 15),
        ];
        for (value, length) in codes {
            for bit in (0..length).rev() {
                writer.put((value >> bit) & 1, 1);
            }
        }
        let mut bits = Bits::new(&writer.bytes);
        let read: Vec<u16> = (0..5)
            .map(|_| code.decode(&mut bits).expect("a symbol"))
            .collect();
        assert_eq!(read, vec![0, 1, 2, 3, 16]);
    }

    #[test]
    fn lengths_and_distances_take_their_extra_bits() {
        let mut writer = Writer::default();
        writer.put(1, 1).put(0b101, 3).put(0x3_ffff, 18);
        let mut bits = Bits::new(&writer.bytes);
        assert_eq!(prefix_value(&mut bits, 3), Ok(4));
        // Symbol 4 is 5 or 6; symbol 9 is 25 to 32.
        assert_eq!(prefix_value(&mut bits, 4), Ok(6));
        assert_eq!(prefix_value(&mut bits, 9), Ok(30));
        assert_eq!(prefix_value(&mut bits, 39), Ok((3 << 18) + 0x3_ffff + 1));
    }

    #[test]
    fn short_distances_name_nearby_pixels_in_two_dimensions() {
        // The pixel above, the one to the left, above and to the right.
        assert_eq!(plane_distance(1, 100), 100);
        assert_eq!(plane_distance(2, 100), 1);
        assert_eq!(plane_distance(4, 100), 99);
        assert_eq!(plane_distance(120, 100), 8 + 7 * 100);
        // Past the table, a plain distance; and never less than one.
        assert_eq!(plane_distance(121, 100), 1);
        assert_eq!(plane_distance(500, 100), 380);
        assert_eq!(plane_distance(4, 1), 1);
    }

    #[test]
    fn packed_indexes_unpack_and_one_past_the_palette_is_transparent() {
        let palette = super::Backing::Memory(vec![0xff11_1111, 0xff22_2222, 0xff33_3333]);
        // Four indexes to a byte, the first in the lowest bits: 0, 1, 2, 3.
        let packed = super::Backing::Memory(vec![0b1110_0100 << 8]);
        let pixels = unindex(&packed, 4, 1, 2, &palette, None)
            .expect("the pixels")
            .into_memory()
            .expect("memory");
        assert_eq!(pixels, vec![0xff11_1111, 0xff22_2222, 0xff33_3333, 0]);
    }
}

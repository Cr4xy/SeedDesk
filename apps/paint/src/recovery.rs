//! Versioned recovery envelope (metadata + length-delimited PNGs) keeping floating pieces separate
//! and decoding into temporary state before adoption.
//! Version 3 stores lifted/origin selection shape masks as in-bounds bytes; versions 1 and 2 fall
//! back to bounding boxes.
use crate::{
    app::Floating,
    formats,
    geom::Rect,
    image::{FloodArea, Image},
    messages::{self, Notice},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const MAGIC: &[u8; 8] = b"SDPAINT\x01";

pub struct Copy {
    pub image: Image,
    pub draft: Option<Draft>,
    pub selection: Option<Rect>,
    pub floating: Option<Floating>,
    /// The exact shape a lifted selection carries, which it lands as.
    pub shape: Option<Arc<FloodArea>>,
    /// The exact shape the lifted selection had before it was lifted, which
    /// putting it back restores.
    pub origin_shape: Option<Arc<FloodArea>>,
    // The latest canvas resize is reversible after recovery as well.
    pub before: Option<Before>,
}

/// Only accepted draft input is saved; the prospective pointer endpoint is
/// a view preview and is deliberately absent.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Draft {
    Lettering {
        at: (i32, i32),
        text: String,
        secondary: bool,
        settings: crate::tool::Settings,
        second: u32,
    },
    Polygon {
        corners: Vec<(i32, i32)>,
        secondary: bool,
        smooth: bool,
        settings: crate::tool::Settings,
        second: u32,
    },
}

impl Draft {
    fn validate(&self) -> Result<(), Notice> {
        let (settings, points) = match self {
            Self::Lettering {
                at, text, settings, ..
            } => {
                if text.chars().any(char::is_control) {
                    return Err(messages::plain("The recovery file has invalid lettering"));
                }
                (settings, std::slice::from_ref(at))
            }
            Self::Polygon {
                corners, settings, ..
            } => {
                if corners.is_empty() {
                    return Err(messages::plain("The recovery file has no polygon corners"));
                }
                (settings, corners.as_slice())
            }
        };
        if settings.size <= 0
            || settings.opacity > 100
            || settings.tolerance > 255
            || settings.text_size == 0
            || settings.text_size > i32::MAX as u32 / 4
            || points.iter().any(|(x, y)| {
                !(-1_073_741_824..=1_073_741_824).contains(x)
                    || !(-1_073_741_824..=1_073_741_824).contains(y)
            })
        {
            return Err(messages::plain(
                "The recovery file has invalid draft settings or positions",
            ));
        }
        Ok(())
    }
}

pub struct Before {
    pub image: Image,
    pub selection: Option<Rect>,
    pub floating: Option<Floating>,
    pub shape: Option<Arc<FloodArea>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    draft: Option<Draft>,
    current: State,
    before: Option<State>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    selection: Option<[i32; 4]>,
    piece: Option<Piece>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shape: Option<Mask>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Piece {
    x: i32,
    y: i32,
    lifted: Option<[i32; 4]>,
    origin: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin_shape: Option<Mask>,
}

/// Where a shape's membership stands: the size of the picture it was
/// measured on, its bounds, and the colour it was chosen on. Its bytes, one
/// for each pixel inside the bounds, row by row, follow the pictures.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mask {
    width: i32,
    height: i32,
    bounds: [i32; 4],
    target: u32,
}

fn invalid_shape() -> Notice {
    messages::plain("The recovery file has an invalid selection shape")
}

fn mask_of(area: &FloodArea) -> Result<(Mask, Vec<u8>), Notice> {
    let (share, bounds, target, width) = area.parts();
    let columns = usize::try_from(width).map_err(|_| invalid_shape())?;
    if columns == 0 || share.len() % columns != 0 {
        return Err(invalid_shape());
    }
    let height = i32::try_from(share.len() / columns).map_err(|_| invalid_shape())?;
    let inside = |value: i32| usize::try_from(value).map_err(|_| invalid_shape());
    let (left, top) = (inside(bounds.x)?, inside(bounds.y)?);
    let (across, down) = (inside(bounds.width)?, inside(bounds.height)?);
    let count = across.checked_mul(down).ok_or_else(invalid_shape)?;
    let mut bytes = Vec::new();
    crate::image::room(&mut bytes, count, (width, height))?;
    for row in top..top + down {
        let start = row
            .checked_mul(columns)
            .and_then(|start| start.checked_add(left))
            .ok_or_else(invalid_shape)?;
        bytes.extend_from_slice(share.get(start..start + across).ok_or_else(invalid_shape)?);
    }
    Ok((
        Mask {
            width,
            height,
            bounds: rect_numbers(bounds),
            target,
        },
        bytes,
    ))
}

fn read_mask(input: &mut &[u8], mask: Mask) -> Result<Arc<FloodArea>, Notice> {
    let bytes = read_part(input)?;
    let bounds = rect(mask.bounds).map_err(|_| invalid_shape())?;
    if mask.width <= 0
        || mask.height <= 0
        || bounds.x < 0
        || bounds.y < 0
        || bounds.right() > mask.width
        || bounds.bottom() > mask.height
    {
        return Err(invalid_shape());
    }
    let columns = mask.width as usize;
    let (left, top) = (bounds.x as usize, bounds.y as usize);
    let across = bounds.width as usize;
    let count = across
        .checked_mul(bounds.height as usize)
        .ok_or_else(invalid_shape)?;
    if bytes.len() != count {
        return Err(invalid_shape());
    }
    let total = columns
        .checked_mul(mask.height as usize)
        .filter(|total| isize::try_from(*total).is_ok())
        .ok_or_else(invalid_shape)?;
    let mut share = Vec::new();
    crate::image::room(&mut share, total, (mask.width, mask.height))?;
    share.resize(total, 0);
    for (row, line) in bytes.chunks_exact(across).enumerate() {
        let start = (top + row) * columns + left;
        share[start..start + across].copy_from_slice(line);
    }
    FloodArea::from_parts(share, bounds, mask.target, mask.width)
        .map(Arc::new)
        .map_err(|_| invalid_shape())
}

fn rect_numbers(r: Rect) -> [i32; 4] {
    [r.x, r.y, r.width, r.height]
}

fn rect(r: [i32; 4]) -> Result<Rect, Notice> {
    let [x, y, width, height] = r;
    if width <= 0
        || height <= 0
        || x.checked_add(width).is_none()
        || y.checked_add(height).is_none()
    {
        return Err(messages::plain(
            "The recovery file has an invalid selection area",
        ));
    }
    Ok(Rect::new(x, y, width, height))
}

/// A state's metadata, and the bytes of the shapes it declares, in the
/// order they follow its pictures.
fn state(
    selection: Option<Rect>,
    floating: Option<&Floating>,
    shape: Option<&FloodArea>,
    origin_shape: Option<&FloodArea>,
) -> Result<(State, Vec<Vec<u8>>), Notice> {
    let mut masks = Vec::new();
    // A shape carried wholly off its picture takes nothing, and keeps no
    // membership worth writing.
    let mut keep = |area: Option<&FloodArea>| -> Result<Option<Mask>, Notice> {
        area.filter(|area| !area.bounds().is_empty())
            .map(|area| {
                mask_of(area).map(|(mask, bytes)| {
                    masks.push(bytes);
                    mask
                })
            })
            .transpose()
    };
    let shape = keep(shape)?;
    let origin_shape = keep(origin_shape)?;
    Ok((
        State {
            selection: selection.map(rect_numbers),
            piece: floating.map(|f| Piece {
                x: f.x,
                y: f.y,
                lifted: f.lifted.map(rect_numbers),
                origin: f.origin.as_ref().map(|(_, area)| rect_numbers(*area)),
                origin_shape,
            }),
            shape,
        },
        masks,
    ))
}

fn write_part(output: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Notice> {
    let length = u64::try_from(bytes.len())
        .map_err(|_| messages::plain("The recovery file cannot represent this picture"))?;
    let needed = 8_usize
        .checked_add(bytes.len())
        .ok_or_else(|| messages::plain("The recovery file cannot fit in memory"))?;
    // The copy grows by doubling, each doubling measured against the free
    // memory, so a refusal reaches the copy's failure report before any of
    // it is allocated.
    if output.capacity() - output.len() < needed {
        let more = needed.max(output.capacity());
        seeddesk_app_media::picture::memory::reserve(output, more, None)
            .map_err(|shortfall| crate::image::needs_memory(&shortfall))?;
    }
    output.extend_from_slice(&length.to_le_bytes());
    output.extend_from_slice(bytes);
    Ok(())
}

fn write_state(
    output: &mut Vec<u8>,
    image: &Image,
    floating: Option<&Floating>,
    masks: &[Vec<u8>],
) -> Result<(), Notice> {
    write_part(output, &formats::encode(image)?)?;
    if let Some(f) = floating {
        write_part(output, &formats::encode(&f.image)?)?;
        if let Some((origin, _)) = &f.origin {
            write_part(output, &formats::encode(origin)?)?;
        }
    }
    for mask in masks {
        write_part(output, mask)?;
    }
    Ok(())
}

fn read_part<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], Notice> {
    let length = input
        .get(..8)
        .ok_or_else(|| messages::plain("The recovery file ended early"))?;
    let length = usize::try_from(u64::from_le_bytes(length.try_into().unwrap()))
        .map_err(|_| messages::plain("This machine cannot hold the recovery picture"))?;
    let end = 8_usize
        .checked_add(length)
        .ok_or_else(|| messages::plain("The recovery file has an invalid picture length"))?;
    let part = input
        .get(8..end)
        .ok_or_else(|| messages::plain("The recovery file ended early"))?;
    *input = &input[end..];
    Ok(part)
}

/// One state, and the shape putting its lifted piece back restores.
type ReadState = (Before, Option<Arc<FloodArea>>);

fn read_state(input: &mut &[u8], state: State) -> Result<ReadState, Notice> {
    let image = formats::decode(read_part(input)?)?;
    let selection = state.selection.map(rect).transpose()?;
    // Only a lifted selection carries a shape; nothing else was kept with one.
    if state.shape.is_some()
        && !state
            .piece
            .as_ref()
            .is_some_and(|piece| piece.lifted.is_some())
    {
        return Err(invalid_shape());
    }
    let mut origin_shape = None;
    let floating = if let Some(piece) = state.piece {
        let patch = formats::decode(read_part(input)?)?;
        if piece.x.checked_add(patch.width()).is_none()
            || piece.y.checked_add(patch.height()).is_none()
        {
            return Err(messages::plain(
                "The recovery file has an invalid piece position",
            ));
        }
        let lifted = piece.lifted.map(rect).transpose()?;
        if lifted.is_some() != piece.origin.is_some() {
            return Err(messages::plain(
                "The recovery file is missing the picture before the move",
            ));
        }
        if piece.origin_shape.is_some() && piece.origin.is_none() {
            return Err(invalid_shape());
        }
        let origin = if let Some(area) = piece.origin {
            let original = formats::decode(read_part(input)?)?;
            let area = rect(area)?;
            if area.intersect(original.bounds()) != area {
                return Err(messages::plain(
                    "The recovery file has an invalid original selection",
                ));
            }
            origin_shape = piece.origin_shape.map(|mask| (mask, original.clone()));
            Some((Arc::new(original), area))
        } else {
            None
        };
        Some(Floating {
            image: patch,
            x: piece.x,
            y: piece.y,
            lifted,
            origin,
        })
    } else {
        None
    };
    let shape = state.shape.map(|mask| read_mask(input, mask)).transpose()?;
    // The shape putting the piece back restores was measured on the
    // picture it was lifted off.
    let origin_shape = origin_shape
        .map(|(mask, original)| {
            read_mask(input, mask).and_then(|shape| {
                if shape.fits(&original) {
                    Ok(shape)
                } else {
                    Err(invalid_shape())
                }
            })
        })
        .transpose()?;
    Ok((
        Before {
            image,
            selection,
            floating,
            shape,
        },
        origin_shape,
    ))
}

impl Copy {
    pub fn encode(&self) -> Result<Vec<u8>, Notice> {
        if self.floating.is_none() && self.draft.is_none() {
            return formats::encode(&self.image);
        }
        let (current, current_masks) = state(
            self.selection,
            self.floating.as_ref(),
            self.shape.as_deref(),
            self.origin_shape.as_deref(),
        )?;
        let (before, before_masks) = match &self.before {
            Some(b) => {
                let (state, masks) =
                    state(b.selection, b.floating.as_ref(), b.shape.as_deref(), None)?;
                (Some(state), masks)
            }
            None => (None, Vec::new()),
        };
        let shaped = !current_masks.is_empty() || !before_masks.is_empty();
        let header = Header {
            version: if shaped {
                3
            } else if self.draft.is_some() {
                2
            } else {
                1
            },
            draft: self.draft.clone(),
            current,
            before,
        };
        let header = serde_json::to_vec(&header).map_err(|e| e.to_string())?;
        let mut output = MAGIC.to_vec();
        write_part(&mut output, &header)?;
        write_state(
            &mut output,
            &self.image,
            self.floating.as_ref(),
            &current_masks,
        )?;
        if let Some(before) = &self.before {
            write_state(
                &mut output,
                &before.image,
                before.floating.as_ref(),
                &before_masks,
            )?;
        }
        Ok(output)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Notice> {
        let Some(mut input) = bytes.strip_prefix(MAGIC) else {
            // Older copies remain plain pictures.
            return Ok(Self {
                image: formats::decode(bytes)?,
                draft: None,
                selection: None,
                floating: None,
                shape: None,
                origin_shape: None,
                before: None,
            });
        };
        let header: Header = serde_json::from_slice(read_part(&mut input)?).map_err(|e| {
            let text = e.to_string();
            messages::notice_or_detail(
                "The recovery file's description is damaged: {e}",
                &[("e", &text)],
                "The recovery file's description is damaged.",
                text.clone(),
            )
        })?;
        if !(1..=3).contains(&header.version) {
            return Err(messages::plain(
                "This Paint recovery version is not supported",
            ));
        }
        // Version 3 is exactly the copies that keep a shape, and only the
        // current piece keeps the shape it was lifted with.
        let declares_shape = |state: &State| {
            state.shape.is_some()
                || state
                    .piece
                    .as_ref()
                    .is_some_and(|piece| piece.origin_shape.is_some())
        };
        if (header.version == 3)
            != (declares_shape(&header.current)
                || header.before.as_ref().is_some_and(declares_shape))
            || header
                .before
                .as_ref()
                .and_then(|state| state.piece.as_ref())
                .is_some_and(|piece| piece.origin_shape.is_some())
        {
            return Err(invalid_shape());
        }
        if header.draft.is_some()
            && (header.version != 2 || header.current.piece.is_some() || header.before.is_some())
        {
            return Err(messages::plain(
                "The recovery file has incompatible draft state",
            ));
        }
        if let Some(draft) = &header.draft {
            draft.validate()?;
        }
        let (current, origin_shape) = read_state(&mut input, header.current)?;
        let before = header
            .before
            .map(|state| read_state(&mut input, state).map(|(before, _)| before))
            .transpose()?;
        if !input.is_empty() {
            return Err(messages::plain(
                "The recovery file has unexpected extra bytes",
            ));
        }
        Ok(Self {
            image: current.image,
            draft: header.draft,
            selection: current.selection,
            floating: current.floating,
            shape: current.shape,
            origin_shape,
            before,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn partial() -> Arc<FloodArea> {
        let mut share = vec![0; 30];
        share[7] = 255;
        share[8] = 128;
        share[13] = 1;
        Arc::new(FloodArea::from_parts(share, Rect::new(1, 1, 2, 2), 0xffff_ffff, 6).unwrap())
    }

    fn lifted(shape: Option<Arc<FloodArea>>, origin_shape: Option<Arc<FloodArea>>) -> Copy {
        let area = Rect::new(1, 1, 2, 2);
        Copy {
            image: Image::new(6, 5, crate::image::WHITE).unwrap(),
            draft: None,
            selection: None,
            floating: Some(Floating {
                image: Image::new(2, 2, 0xff00_0000).unwrap(),
                x: 3,
                y: 1,
                lifted: Some(area),
                origin: Some((Arc::new(Image::new(6, 5, 0xff00_00ff).unwrap()), area)),
            }),
            shape,
            origin_shape,
            before: None,
        }
    }

    fn described(bytes: &[u8], change: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        let mut parts = bytes.strip_prefix(MAGIC).unwrap();
        let mut header: serde_json::Value =
            serde_json::from_slice(read_part(&mut parts).unwrap()).unwrap();
        change(&mut header);
        let mut output = MAGIC.to_vec();
        write_part(&mut output, &serde_json::to_vec(&header).unwrap()).unwrap();
        output.extend_from_slice(parts);
        output
    }

    #[test]
    fn exact_partial_shapes_round_trip_and_malformed_ones_are_refused() {
        let bytes = lifted(Some(partial()), Some(partial())).encode().unwrap();
        let back = Copy::decode(&bytes).unwrap();
        assert!(back.shape.unwrap().parts() == partial().parts());
        assert!(back.origin_shape.unwrap().parts() == partial().parts());
        let mut parts = bytes.strip_prefix(MAGIC).unwrap();
        let header: serde_json::Value =
            serde_json::from_slice(read_part(&mut parts).unwrap()).unwrap();
        assert_eq!(header["version"], 3);
        let only_origin = lifted(None, Some(partial())).encode().unwrap();
        let back = Copy::decode(&only_origin).unwrap();
        assert!(back.shape.is_none() && back.origin_shape.is_some());
        for damaged in [
            described(&bytes, |h| h["version"] = 2.into()),
            described(&bytes, |h| {
                h["current"]["shape"]["bounds"] = serde_json::json!([5, 4, 3, 3]);
            }),
            described(&bytes, |h| {
                h["current"]["shape"]["bounds"] = serde_json::json!([1, 1, 2, 1]);
            }),
            described(&bytes, |h| h["current"]["shape"]["width"] = 0.into()),
            described(&bytes, |h| {
                h["current"]["piece"]["origin_shape"]["width"] = 5.into();
            }),
            described(&bytes, |h| {
                h["current"]["piece"]["lifted"] = serde_json::Value::Null;
            }),
            bytes[..bytes.len() - 1].to_vec(),
        ] {
            assert!(Copy::decode(&damaged).is_err());
        }
        // Older copies never held a shape, and still read.
        let older = lifted(None, None).encode().unwrap();
        let back = Copy::decode(&older).unwrap();
        assert!(back.shape.is_none() && back.origin_shape.is_none());
        assert!(back.floating.unwrap().lifted.is_some());
    }
    #[test]
    fn a_draftless_floating_copy_keeps_the_legacy_header_shape() {
        let copy = Copy {
            floating: Some(crate::test_support::plain_floating(
                Image::new(2, 1, 0xff00_0000).unwrap(),
                1,
                1,
            )),
            ..crate::test_support::plain_recovery_copy(
                Image::new(4, 3, crate::image::WHITE).unwrap(),
            )
        };
        let bytes = copy.encode().unwrap();
        let mut parts = bytes.strip_prefix(MAGIC).unwrap();
        let header: serde_json::Value =
            serde_json::from_slice(read_part(&mut parts).unwrap()).unwrap();
        assert_eq!(header["version"], 1);
        assert!(!header.as_object().unwrap().contains_key("draft"));
        assert_eq!(
            header.as_object().unwrap().len(),
            3,
            "version, current and before only"
        );
        let reopened = Copy::decode(&bytes).unwrap();
        assert!(reopened.draft.is_none());
        assert!(reopened.floating.unwrap().image == copy.floating.unwrap().image);
    }
}

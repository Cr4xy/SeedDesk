//! Versioned recovery envelope (metadata + length-delimited PNGs) keeping floating pieces separate
//! and decoding into temporary state before adoption.
//! Version 5 is a copy whose piece floats over two canvases, the one before the latest resize
//! included, and was lifted off one picture: that picture is written once, for both.
//! Version 4 is every copy with a draft: words may have several lines, be bold and stand on a box.
//! Version 3 stores lifted/origin selection shape masks as in-bounds bytes; the others fall back to
//! bounding boxes. Version 2 held drafts before words had more than one line.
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
    fn validate(&self, version: u32) -> Result<(), Notice> {
        let (settings, points) = match self {
            Self::Lettering {
                at, text, settings, ..
            } => {
                let ends_a_line = |letter| version >= 4 && letter == '\n';
                if text
                    .chars()
                    .any(|letter| letter.is_control() && !ends_a_line(letter))
                {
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
            || !(1..=crate::image::MAX_DIMENSION).contains(&settings.callout_size)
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
    /// Whether the picture it was lifted off is the one the current piece was, written there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    shares_origin: bool,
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

fn missing_origin() -> Notice {
    messages::plain("The recovery file is missing the picture before the move")
}

fn mask_of(area: &FloodArea) -> Result<(Mask, Vec<u8>), Notice> {
    let (share, bounds, target, (width, height)) = area.parts();
    let mut bytes = Vec::new();
    crate::image::room(&mut bytes, share.len(), (width, height))?;
    bytes.extend_from_slice(share);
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
    let count = i64::from(bounds.width) * i64::from(bounds.height);
    if i64::try_from(bytes.len()) != Ok(count) {
        return Err(invalid_shape());
    }
    let size = (mask.width, mask.height);
    let mut share = Vec::new();
    crate::image::room(&mut share, bytes.len(), size)?;
    share.extend_from_slice(bytes);
    FloodArea::from_parts(share, bounds, mask.target, size)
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
    shares_origin: bool,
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
                shares_origin,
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
    shares_origin: bool,
) -> Result<(), Notice> {
    write_part(output, &formats::encode(image)?)?;
    if let Some(f) = floating {
        write_part(output, &formats::encode(&f.image)?)?;
        if let Some((origin, _)) = f.origin.as_ref().filter(|_| !shares_origin) {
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

/// `shared` is the picture the current piece was lifted off, for the state before it to share.
fn read_state(
    input: &mut &[u8],
    state: State,
    shared: Option<&Arc<Image>>,
) -> Result<ReadState, Notice> {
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
            return Err(missing_origin());
        }
        if piece.origin_shape.is_some() && piece.origin.is_none() {
            return Err(invalid_shape());
        }
        let origin = if let Some(area) = piece.origin {
            let original = if piece.shares_origin {
                Arc::clone(shared.ok_or_else(missing_origin)?)
            } else {
                Arc::new(formats::decode(read_part(input)?)?)
            };
            let area = rect(area)?;
            if area.intersect(original.bounds()) != area {
                return Err(messages::plain(
                    "The recovery file has an invalid original selection",
                ));
            }
            origin_shape = piece.origin_shape.map(|mask| (mask, Arc::clone(&original)));
            Some((original, area))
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
            false,
        )?;
        // Resizing the canvas under a lifted piece leaves both states holding the same pixels it
        // was lifted off, as many as the whole canvas has.
        let origin = |floating: &Option<Floating>| {
            let (origin, _) = floating.as_ref()?.origin.as_ref()?;
            Some(origin.storage_identity())
        };
        let shares_origin = self
            .before
            .as_ref()
            .and_then(|before| origin(&before.floating))
            .is_some_and(|before| origin(&self.floating) == Some(before));
        let (before, before_masks) = match &self.before {
            Some(b) => {
                let (state, masks) = state(
                    b.selection,
                    b.floating.as_ref(),
                    b.shape.as_deref(),
                    None,
                    shares_origin,
                )?;
                (Some(state), masks)
            }
            None => (None, Vec::new()),
        };
        let shaped = !current_masks.is_empty() || !before_masks.is_empty();
        let header = Header {
            version: if shares_origin {
                5
            } else if shaped {
                3
            } else if self.draft.is_some() {
                4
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
            false,
        )?;
        if let Some(before) = &self.before {
            write_state(
                &mut output,
                &before.image,
                before.floating.as_ref(),
                &before_masks,
                shares_origin,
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
        if !(1..=5).contains(&header.version) {
            return Err(messages::plain(
                "This Paint recovery version is not supported",
            ));
        }
        // Version 3 is exactly the copies that keep a shape and share no
        // picture, and only the current piece keeps the shape it was lifted with.
        let declares_shape = |state: &State| {
            state.shape.is_some()
                || state
                    .piece
                    .as_ref()
                    .is_some_and(|piece| piece.origin_shape.is_some())
        };
        let shaped =
            declares_shape(&header.current) || header.before.as_ref().is_some_and(declares_shape);
        if (header.version != 5 && (header.version == 3) != shaped)
            || header
                .before
                .as_ref()
                .and_then(|state| state.piece.as_ref())
                .is_some_and(|piece| piece.origin_shape.is_some())
        {
            return Err(invalid_shape());
        }
        // Version 5 is exactly the copies whose earlier state shares the picture.
        let shares = |state: &State| {
            state
                .piece
                .as_ref()
                .is_some_and(|piece| piece.shares_origin)
        };
        if shares(&header.current)
            || (header.version == 5) != header.before.as_ref().is_some_and(shares)
        {
            return Err(missing_origin());
        }
        if header.draft.is_some()
            && (!matches!(header.version, 2 | 4)
                || header.current.piece.is_some()
                || header.before.is_some())
        {
            return Err(messages::plain(
                "The recovery file has incompatible draft state",
            ));
        }
        if let Some(draft) = &header.draft {
            draft.validate(header.version)?;
        }
        let (current, origin_shape) = read_state(&mut input, header.current, None)?;
        let shared = current.floating.as_ref().and_then(|f| f.origin.as_ref());
        let before = header
            .before
            .map(|state| {
                read_state(&mut input, state, shared.map(|(origin, _)| origin))
                    .map(|(before, _)| before)
            })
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
    use crate::test_support::RED;

    fn partial() -> Arc<FloodArea> {
        let share = vec![255, 128, 1, 0];
        let area = FloodArea::from_parts(share, Rect::new(1, 1, 2, 2), 0xffff_ffff, (6, 5));
        Arc::new(area.unwrap())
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
    fn the_picture_both_states_were_lifted_off_is_written_once_and_shared_again() {
        let header = |bytes: &[u8]| -> serde_json::Value {
            let mut parts = bytes.strip_prefix(MAGIC).unwrap();
            serde_json::from_slice(read_part(&mut parts).unwrap()).unwrap()
        };
        for shape in [None, Some(partial())] {
            let mut copy = lifted(shape.clone(), shape.clone());
            let (origin, area) = copy.floating.as_ref().unwrap().origin.clone().unwrap();
            let mut earlier = copy.floating.clone();
            earlier.as_mut().unwrap().x = 1;
            copy.before = Some(Before {
                image: Image::new(6, 4, RED).unwrap(),
                selection: None,
                floating: earlier.clone(),
                shape: shape.clone(),
            });
            let shared = copy.encode().unwrap();
            assert_eq!(header(&shared)["version"], 5);
            let back = Copy::decode(&shared).unwrap();
            assert_eq!(back.floating, copy.floating);
            assert_eq!(back.origin_shape.is_some(), shape.is_some());
            let before = back.before.unwrap();
            assert_eq!(before.floating, earlier);
            assert_eq!(before.shape.is_some(), shape.is_some());
            let held = |floating: Option<Floating>| floating.unwrap().origin.unwrap().0;
            assert!(
                Arc::ptr_eq(&held(before.floating), &held(back.floating)),
                "and is held once again"
            );

            // The same pixels held twice over are written twice, as every earlier Paint reads.
            let twice = Image::from_argb(6, 5, origin.argb().to_vec()).unwrap();
            let before = copy.before.as_mut().unwrap();
            before.floating.as_mut().unwrap().origin = Some((Arc::new(twice), area));
            let apart = copy.encode().unwrap();
            assert_eq!(
                header(&apart)["version"],
                if shape.is_some() { 3 } else { 1 }
            );
            assert!(apart.len() > shared.len());
            assert_eq!(Copy::decode(&apart).unwrap().floating, copy.floating);

            for damaged in [
                described(&shared, |h| h["version"] = 3.into()),
                described(&shared, |h| h["version"] = 1.into()),
                described(&apart, |h| h["version"] = 5.into()),
                described(&shared, |h| {
                    h["current"]["piece"]["shares_origin"] = true.into();
                }),
                described(&shared, |h| {
                    h["current"]["piece"]["lifted"] = serde_json::Value::Null;
                    h["current"]["piece"]["origin"] = serde_json::Value::Null;
                }),
                described(&shared, |h| {
                    h["before"]["piece"]["origin"] = serde_json::json!([5, 4, 3, 3]);
                }),
                shared[..shared.len() - 1].to_vec(),
            ] {
                assert!(Copy::decode(&damaged).is_err());
            }
        }
    }

    #[test]
    fn words_of_several_lines_are_kept_and_drafts_from_before_they_could_be_still_read() {
        use crate::tool::{Corners, Settings};
        let settings = Settings {
            bold: true,
            backed: true,
            corners: Corners::Round,
            callout_size: 44,
            ..Settings::default()
        };
        let words = |text: &str, settings| Copy {
            draft: Some(Draft::Lettering {
                at: (7, 9),
                text: text.into(),
                secondary: true,
                settings,
                second: 0xff12_3456,
            }),
            ..crate::test_support::plain_recovery_copy(
                Image::new(4, 3, crate::image::WHITE).unwrap(),
            )
        };
        let bytes = words("two\nlines", settings).encode().unwrap();
        let version = |bytes: &[u8]| {
            let mut parts = bytes.strip_prefix(MAGIC).unwrap();
            let header: serde_json::Value =
                serde_json::from_slice(read_part(&mut parts).unwrap()).unwrap();
            header["version"].clone()
        };
        assert_eq!(version(&bytes), 4);
        let Some(Draft::Lettering {
            text,
            settings: read,
            at,
            ..
        }) = Copy::decode(&bytes).unwrap().draft
        else {
            panic!("the words are gone");
        };
        assert_eq!((text.as_str(), at), ("two\nlines", (7, 9)));
        assert!(read == settings);

        // What an earlier Paint wrote says nothing of what came since.
        let older = |text: &str| {
            let bytes = words(text, Settings::default()).encode().unwrap();
            described(&bytes, |header| {
                header["version"] = 2.into();
                let settings = header["draft"]["Lettering"]["settings"]
                    .as_object_mut()
                    .unwrap();
                for since in ["bold", "backed", "corners", "callout_size"] {
                    settings.remove(since).expect("a setting");
                }
            })
        };
        let back = Copy::decode(&older("one line")).unwrap();
        let Some(Draft::Lettering { settings: read, .. }) = back.draft else {
            panic!("the words are gone");
        };
        assert!(read == Settings::default());
        for damaged in [
            older("two\nlines"),
            described(&bytes, |h| h["version"] = 3.into()),
            described(&bytes, |h| h["version"] = 5.into()),
            described(&bytes, |h| {
                h["draft"]["Lettering"]["text"] = "bell\u{7}".into();
            }),
            described(&bytes, |h| {
                h["draft"]["Lettering"]["settings"]["callout_size"] = 0.into();
            }),
        ] {
            assert!(Copy::decode(&damaged).is_err());
        }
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

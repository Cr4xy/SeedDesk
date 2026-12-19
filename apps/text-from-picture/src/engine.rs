//! The two neural networks this program reads a picture with, and the one
//! pass over a picture that uses them.

use ocrs::{ImageSource, OcrEngine, OcrEngineParams};
use seeddesk_app_services::regional;

use crate::picture::{Picture, MAX_PIXELS};

mod geometry;
mod layout;
mod sampling;
mod staged;

/// Oriented, globally matte-composited source pixels. Implementations may read
/// an indexed operation-private store; the engine never requests a page tensor.
pub trait PixelSource {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    fn rgb_pixel(&mut self, x: u32, y: u32) -> Result<[u8; 3], String>;
}

/// Compiled in rather than loaded from disk because this binary runs in a private mount namespace
/// with no model files reachable; see third-party/ocrs-models/NOTICE.md.
const DETECTION_MODEL: &[u8] = include_bytes!("../third-party/ocrs-models/text-detection.rten");
const RECOGNITION_MODEL: &[u8] = include_bytes!("../third-party/ocrs-models/text-recognition.rten");

/// OCRS pads short edges to detector input before resizing, so thin images blow up tensor memory;
/// route larger padded shapes to staged.
pub const MAX_PREPARED_PIXELS: u64 = MAX_PIXELS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DetectorInput {
    pub width: u32,
    pub height: u32,
}

impl DetectorInput {
    /// What `model` declares it reads: one picture of one channel at a fixed
    /// height and width, which is the only input OCRS hands a detector.
    fn of(model: &rten::Model) -> Result<Self, String> {
        let declared = model
            .input_ids()
            .first()
            .and_then(|input| model.node_info(*input))
            .and_then(|input| input.shape());
        let unstated = || "the text detector does not state the size it reads".to_owned();
        let [_, _, rten::Dimension::Fixed(height), rten::Dimension::Fixed(width)] =
            declared.as_deref().ok_or_else(unstated)?
        else {
            return Err(unstated());
        };
        Ok(Self {
            width: u32::try_from(*width).map_err(|_| unstated())?,
            height: u32::try_from(*height).map_err(|_| unstated())?,
        })
    }

    /// How many pixels OCRS lays out to hand the detector a picture of this
    /// size: the picture, padded out to the detector's own size along every
    /// edge that falls short of it. `None` when that is too many to count.
    pub fn prepared_pixels(self, width: u32, height: u32) -> Option<u64> {
        u64::from(width.max(self.width)).checked_mul(u64::from(height.max(self.height)))
    }

    pub fn admit(self, width: u32, height: u32) -> Result<(), String> {
        if self
            .prepared_pixels(width, height)
            .is_some_and(|pixels| pixels <= MAX_PREPARED_PIXELS)
        {
            return Ok(());
        }
        let size = format!(
            "the picture is {} by {} pixels",
            regional::integer(width),
            regional::integer(height)
        );
        Err(if width < self.width {
            format!(
                "{size}, too long and narrow to read: one less than {} pixels wide may be at most {} pixels tall",
                regional::integer(self.width),
                regional::integer(MAX_PREPARED_PIXELS / u64::from(self.width))
            )
        } else if height < self.height {
            format!(
                "{size}, too long and narrow to read: one less than {} pixels tall may be at most {} pixels wide",
                regional::integer(self.height),
                regional::integer(MAX_PREPARED_PIXELS / u64::from(self.height))
            )
        } else {
            format!("{size}, which is more than this program reads")
        })
    }
}

pub struct Reader {
    engine: OcrEngine,
    detector: DetectorInput,
    recognition_height: u32,
}

impl Reader {
    pub fn new() -> Result<Self, String> {
        let detection = rten::Model::load_static_slice(DETECTION_MODEL)
            .map_err(|error| format!("the text detector could not be built: {error}"))?;
        // Read here, because OCRS keeps the model to itself once it has it.
        let detector = DetectorInput::of(&detection)?;
        let recognition = rten::Model::load_static_slice(RECOGNITION_MODEL)
            .map_err(|error| format!("the text recognizer could not be built: {error}"))?;
        // Match OCRS's fixed-height input, including its symbolic-height
        // fallback, before the engine takes custody of the only model.
        let recognition_height = match recognition
            .input_ids()
            .first()
            .and_then(|input| recognition.node_info(*input))
            .and_then(|input| input.shape())
            .as_deref()
        {
            Some([_, _, rten::Dimension::Fixed(height), _]) => u32::try_from(*height)
                .ok()
                .filter(|height| *height > 0)
                .ok_or_else(|| "the text recognizer states an invalid line height".to_owned())?,
            Some([_, _, rten::Dimension::Symbolic(_), _]) => 50,
            _ => return Err("the text recognizer does not state its input shape".to_owned()),
        };
        let engine = OcrEngine::new(OcrEngineParams {
            detection_model: Some(detection),
            recognition_model: Some(recognition),
            ..Default::default()
        })
        .map_err(|error| format!("the reader could not be started: {error}"))?;
        Ok(Self {
            engine,
            detector,
            recognition_height,
        })
    }

    /// Reads a stored source with bounded detector images and direct line
    /// sampling. No whole-source tensor, mask or line bounding-box image is
    /// materialized. Geometry remains proportional to detected content.
    pub fn read_large_text(&self, source: &mut impl PixelSource) -> Result<String, String> {
        staged::read(self, source).map(|text| tidied(&text))
    }

    pub fn detector(&self) -> DetectorInput {
        self.detector
    }

    /// Reads text from a decoded picture; images with no writing return Ok("") rather than an
    /// error.
    pub fn read_text(&self, picture: &Picture) -> Result<String, String> {
        // Before OCRS is handed anything, and on the size the picture decoded
        // to rather than the one its header stated: past this line the engine
        // pads the picture out without asking what that costs.
        self.detector.admit(picture.width, picture.height)?;
        // Do not prescale before OCRS; picture.rs records why the engine's own normalizations
        // outperform prescaling.
        let read = picture;
        let source = ImageSource::from_bytes(&read.rgb, (read.width, read.height))
            .map_err(|error| format!("the picture could not be handed to the reader: {error}"))?;
        let prepared = self
            .engine
            .prepare_input(source)
            .map_err(|error| format!("the picture could not be prepared for reading: {error}"))?;
        let text = self
            .engine
            .get_text(&prepared)
            .map_err(|error| format!("the writing in the picture could not be read: {error}"))?;
        Ok(tidied(&text))
    }
}

/// Strips trailing spaces and outer blank lines (detector-box artefacts) so pasted text stays clean
/// and blank images yield empty output.
fn tidied(text: &str) -> String {
    let lines = text.lines().map(str::trim_end).collect::<Vec<_>>();
    let first = lines.iter().position(|line| !line.trim().is_empty());
    let last = lines.iter().rposition(|line| !line.trim().is_empty());
    match (first, last) {
        (Some(first), Some(last)) => lines[first..=last].join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_keeps_its_own_lines_and_loses_the_detector_s_blank_ones() {
        assert_eq!(tidied("\n\nHello   \n\nthere  \n\n\n"), "Hello\n\nthere");
        assert_eq!(tidied("   \n \n"), "");
        assert_eq!(tidied(""), "");
        assert_eq!(tidied("one line"), "one line");
    }
}

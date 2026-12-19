//! Overview and local detection feed one source-coordinate layout. Recognition
//! then visits complete line polygons directly in the indexed source.

use ocrs::{DimOrder, ImageSource};
use rten_imageproc::{RectF, RotatedRect};
use rten_tensor::prelude::*;

use super::{geometry, layout, sampling, PixelSource, Reader};

pub(super) fn read(reader: &Reader, source: &mut impl PixelSource) -> Result<String, String> {
    let width = source.width();
    let height = source.height();
    if width == 0 || height == 0 {
        return Err("the picture has no readable pixels".to_owned());
    }
    let overview = {
        let pixels = sampling::overview(source, reader.detector.width, reader.detector.height)?;
        let image = ImageSource::from_tensor(pixels.view(), DimOrder::Chw).map_err(|error| {
            format!("the picture overview could not be handed to the reader: {error}")
        })?;
        reader.engine.prepare_input(image).map_err(|error| {
            format!("the picture overview could not be prepared for reading: {error}")
        })?
    };
    let mut proposals = reader
        .engine
        .detect_words(&overview)
        .map_err(|error| {
            format!("the writing in the picture overview could not be found: {error}")
        })?
        .into_iter()
        .map(|rect| geometry::Proposal {
            rect: geometry::transformed(
                rect,
                width as f32 / reader.detector.width as f32,
                height as f32 / reader.detector.height as f32,
                0.,
                0.,
            ),
            clipped: false,
            overview: true,
        })
        .collect::<Vec<_>>();
    drop(overview);

    for window in geometry::windows(width, height) {
        let mut rgb = Vec::with_capacity(window.width as usize * window.height as usize * 3);
        for y in window.top..window.top + window.height {
            for x in window.left..window.left + window.width {
                rgb.extend_from_slice(&source.rgb_pixel(x, y)?);
            }
        }
        let image =
            ImageSource::from_bytes(&rgb, (window.width, window.height)).map_err(|error| {
                format!("part of the picture could not be handed to the reader: {error}")
            })?;
        let input = reader.engine.prepare_input(image).map_err(|error| {
            format!("part of the picture could not be prepared for reading: {error}")
        })?;
        proposals.extend(
            reader
                .engine
                .detect_words(&input)
                .map_err(|error| {
                    format!("the writing in part of the picture could not be found: {error}")
                })?
                .into_iter()
                .map(|rect| geometry::local_proposal(rect, window, width, height)),
        );
    }

    let words = geometry::merged(proposals);
    let lines = layout::lines(&words);
    let mut text = Vec::new();
    for words in lines {
        let pixels = sampling::line(source, &words, reader.recognition_height)?;
        let image = ImageSource::from_tensor(pixels.view(), DimOrder::Chw).map_err(|error| {
            format!("a detected line could not be handed to the reader: {error}")
        })?;
        let input = reader.engine.prepare_input(image).map_err(|error| {
            format!("a detected line could not be prepared for reading: {error}")
        })?;
        // Pass full sampled bounds as one RotatedRect so OCRS's recognizer resize is an identity
        // pass.
        let line = vec![RotatedRect::from_rect(RectF::from_hw(
            pixels.size(1) as f32,
            pixels.size(2) as f32,
        ))];
        let recognized = reader
            .engine
            .recognize_text(&input, &[line])
            .map_err(|error| {
                format!("the writing in a detected line could not be read: {error}")
            })?;
        text.extend(
            recognized
                .into_iter()
                .flatten()
                .map(|line| line.to_string()),
        );
    }
    Ok(text.join("\n"))
}

//! Shows the camera picture center-cropped (never squeezed or bordered) to fill the window, or a
//! status sentence.
//! Never mirrored, because screen recordings capture this window and held-up text must read the
//! right way round.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::{self, Text};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::theme;
use seeddesk_app_window::shell::Frame;
use seeddesk_pipewire::camera::Frame as Picture;

pub const PICTURE_DRAW: WidgetSource = widget_source!(Draw);
pub const MESSAGE_DRAW: WidgetSource = widget_source!(Draw);

const MARGIN: i32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Asking,
    Starting,
    Showing,
    Refused,
    NoCamera,
    Unavailable,
    /// The camera can be used after logging out and back in once: the
    /// computer's media services started before they could be checked.
    NewLogin,
    Stopped,
}

impl State {
    pub const fn words(self) -> Option<&'static str> {
        match self {
            Self::Asking => Some("Waiting for permission to use the camera"),
            Self::Starting => Some("Starting the camera"),
            Self::Showing => None,
            Self::Refused => {
                Some("The camera was not allowed. You can change this in Settings, under Camera.")
            }
            Self::NoCamera => Some("No camera was found"),
            Self::Unavailable => Some("The camera is not available on this computer"),
            Self::NewLogin => Some("To use the camera, log out and log back in once"),
            Self::Stopped => Some("The camera stopped"),
        }
    }
}

/// The part of a `source`-sized picture that fills a `window`-sized area:
/// centred, as large as the window's proportions allow, never stretched.
pub fn cover(source: (u32, u32), window: (u32, u32)) -> Rect {
    let (source_width, source_height) = (u64::from(source.0), u64::from(source.1));
    let (window_width, window_height) = (u64::from(window.0.max(1)), u64::from(window.1.max(1)));
    // Compare the shapes by cross-multiplying, so no rounding decides which
    // side is cut.
    let (width, height) = if source_width * window_height > source_height * window_width {
        (
            (source_height * window_width / window_height).max(1),
            source_height,
        )
    } else {
        (
            source_width,
            (source_width * window_height / window_width).max(1),
        )
    };
    let narrow = |value: u64| i32::try_from(value).unwrap_or(i32::MAX);
    Rect::new(
        narrow((source_width - width) / 2),
        narrow((source_height - height) / 2),
        narrow(width),
        narrow(height),
    )
}

pub fn paint(frame: &mut Frame<'_>, picture: Option<&Picture>, state: State, text: &Text) {
    if let Some(picture) = picture.filter(|_| state == State::Showing) {
        paint_picture(frame, picture);
        return;
    }
    let (width, height) = frame.logical();
    let mut canvas = frame.whole_canvas();
    canvas.clear(theme::role_background());
    if let Some(words) = state.words() {
        paint_words(&mut canvas, text, words, Rect::new(0, 0, width, height));
    }
}

/// Scales the cropped picture into every buffer pixel by its nearest sample.
fn paint_picture(frame: &mut Frame<'_>, picture: &Picture) {
    let (width, height) = (
        frame.width().max(0) as usize,
        frame.height().max(0) as usize,
    );
    let crop = cover(
        (picture.width, picture.height),
        (width as u32, height as u32),
    );
    let stride = picture.width as usize * 4;
    if width == 0 || height == 0 || picture.pixels.len() < stride * picture.height as usize {
        return;
    }
    let (crop_x, crop_y) = (crop.x as usize, crop.y as usize);
    let (crop_width, crop_height) = (crop.width as usize, crop.height as usize);
    let columns = (0..width)
        .map(|x| (crop_x + x * crop_width / width) * 4)
        .collect::<Vec<_>>();
    for (y, row) in frame.pixels().chunks_exact_mut(width * 4).enumerate() {
        let source = &picture.pixels[(crop_y + y * crop_height / height) * stride..];
        for (pixel, column) in row.as_chunks_mut::<4>().0.iter_mut().zip(&columns) {
            pixel.copy_from_slice(&source[*column..*column + 4]);
        }
    }
}

/// The rows the sentence is wrapped into for `area`, and the box they fill.
pub fn message_layout(text: &Text, words: &str, area: Rect) -> (Vec<String>, Rect) {
    let size = theme::text_size();
    let inside = area.inset(MARGIN);
    let rows = text::wrap(text, words, inside.width.max(1), size);
    let line = text.line_height(size);
    let tall = line * i32::try_from(rows.len()).unwrap_or(i32::MAX);
    let top = inside.y + (inside.height - tall).max(0) / 2;
    (rows, Rect::new(inside.x, top, inside.width, tall))
}

fn paint_words(canvas: &mut Canvas<'_>, text: &Text, words: &str, area: Rect) {
    let size = theme::text_size();
    let (rows, placed) = message_layout(text, words, area);
    let line = text.line_height(size);
    for (index, row) in rows.iter().enumerate() {
        let band = Rect::new(
            placed.x,
            placed.y + line * i32::try_from(index).unwrap_or(0),
            placed.width,
            line,
        );
        let left = band.x + (band.width - text.measure(row, size)).max(0) / 2;
        text.draw(
            canvas,
            left,
            text.centred_baseline(band, size),
            row,
            size,
            theme::role_text(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_picture_loses_its_sides_and_a_tall_one_its_top_and_bottom() {
        // A 4:3 camera in an 8:9 portrait window keeps its middle columns.
        assert_eq!(cover((640, 480), (240, 270)), Rect::new(107, 0, 426, 480));
        assert_eq!(cover((480, 640), (240, 135)), Rect::new(0, 185, 480, 270));
        assert_eq!(cover((640, 480), (640, 480)), Rect::new(0, 0, 640, 480));
        // Nothing degenerate escapes the picture.
        let tiny = cover((1, 1), (1000, 1));
        assert!(tiny.width >= 1 && tiny.height >= 1);
        assert_eq!(cover((8, 8), (0, 0)), Rect::new(0, 0, 8, 8));
    }

    #[test]
    fn every_state_without_a_picture_says_why() {
        for state in [
            State::Asking,
            State::Starting,
            State::Refused,
            State::NoCamera,
            State::Unavailable,
            State::NewLogin,
            State::Stopped,
        ] {
            assert!(
                state.words().is_some_and(|words| !words.is_empty()),
                "{state:?}"
            );
        }
        assert_eq!(State::Showing.words(), None);
    }
}

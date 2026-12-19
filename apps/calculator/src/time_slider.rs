//! Time slider tracks normalized progress (along) so editing the flow's span preserves relative
//! position.
//! 2D plane flows recompute per frame and advance only when settled (Playback::advance), whereas
//! space curves scrub precomputed points.

use std::time::Instant;

use seeddesk_app_drawing::icon::{self, CommandIcon, Common};
use seeddesk_app_drawing::text::Align;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::controls::{self, ButtonEdge, ButtonStyle};
use seeddesk_app_widgets::slider::{Look, Slider, SliderStyle};
use seeddesk_ui::ButtonState;

use crate::canvas::Canvas;
use crate::format;
use crate::geom::Rect;
use crate::text::Text;
use crate::theme;

pub const DRAW: WidgetSource = widget_source!(Draw);

pub const ACTION: WidgetSource = widget_source!(Action);

pub const PLAY_DRAW: WidgetSource = widget_source!(Draw);

/// How long playing takes the slider from one end to the other, in seconds
/// of the window's clock, whatever time the flow itself runs over.
pub const PLAY_LENGTH: f64 = 8.0;

/// The most of the whole time one picture played moves on from the last,
/// so a picture that took long to finish is not followed by a leap.
const MOST_STEP: f64 = 1.0 / 120.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Playback {
    last: Option<Instant>,
}

impl Playback {
    /// Advances along by elapsed wall time only when settled is true, holding position while a slow
    /// frame is still computing.
    pub fn advance(&mut self, along: f64, now: Instant, settled: bool) -> f64 {
        let Some(last) = self.last.replace(now) else {
            return along;
        };
        if !settled {
            return along;
        }
        let moved = now.saturating_duration_since(last).as_secs_f64() / PLAY_LENGTH;
        (along + moved.min(MOST_STEP)).min(1.0)
    }
}

const HEIGHT: i32 = 22;

/// How much of the band's width the time beside the slider is given.
const LABEL_WIDTH: i32 = 96;

const NARROWEST: i32 = 240;

pub fn band(plot: Rect) -> Option<Rect> {
    let gap = theme::role_gap();
    (plot.width >= NARROWEST && plot.height >= HEIGHT * 3)
        .then(|| Rect::new(plot.x + gap, plot.y + gap, plot.width - gap * 2, HEIGHT))
}

pub fn button(plot: Rect) -> Option<Rect> {
    let band = band(plot)?;
    Some(Rect::new(band.x + 2, band.y + 1, HEIGHT - 2, HEIGHT - 2))
}

pub fn slider(plot: Rect, along: f64) -> Option<Slider> {
    let band = band(plot)?;
    let gap = theme::role_gap();
    let left = band.x + HEIGHT + gap;
    let area = Rect::new(
        left,
        band.y,
        band.right() - LABEL_WIDTH - gap - left,
        band.height,
    );
    Some(Slider::new(
        area,
        seeddesk_app_widgets::slider::Range::new(0.0, 1.0),
        along,
        &SliderStyle::playhead(),
    ))
}

pub fn time((from, to): (f64, f64), along: f64) -> f64 {
    (to - from).mul_add(along, from)
}

pub fn label(span: (f64, f64), along: f64) -> String {
    format!("t = {}", format::readout(time(span, along)))
}

/// Draws the slider over an opaque plot-face panel for legibility over plot colours, showing a
/// pause icon when playing is true.
pub fn paint(
    canvas: &mut Canvas,
    text: &Text,
    plot: Rect,
    (span, along): ((f64, f64), f64),
    state: ButtonState,
    (playing, button_state): (bool, ButtonState),
) {
    let (Some(band), Some(slider), Some(button)) = (band(plot), slider(plot, along), button(plot))
    else {
        return;
    };
    canvas.fill_rounded_faded(band, HEIGHT / 2, theme::role_plot_background(), 0.85);
    let style = ButtonStyle {
        edge: ButtonEdge::Flat {
            radius: theme::role_key_radius(),
        },
        ..ButtonStyle::standard(controls::Look::Plain)
    };
    let picture = if playing {
        Common::Command(CommandIcon::Pause)
    } else {
        Common::Command(CommandIcon::Play)
    };
    controls::quiet_button(
        canvas,
        button,
        &style,
        button_state,
        |canvas, inside, ink| {
            let mark = inside.inset(inside.height.min(inside.width) / 5);
            icon::draw(canvas, mark, &picture, ink);
        },
    );
    let _control = canvas.control_area(slider.area);
    slider.paint(canvas, Look::new(state), &SliderStyle::playhead());
    let style = theme::plot_chart();
    let gap = theme::role_gap();
    text.draw_in(
        canvas,
        Rect::new(
            band.right() - LABEL_WIDTH - gap,
            band.y,
            LABEL_WIDTH,
            band.height,
        ),
        Align::Left,
        &label(span, along),
        style.label_size,
        theme::role_text(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slider_runs_from_where_the_flow_starts_to_where_it_stops() {
        assert_eq!(time((2.0, 12.0), 0.0), 2.0);
        assert_eq!(time((2.0, 12.0), 0.5), 7.0);
        assert_eq!(time((2.0, 12.0), 1.0), 12.0);
        assert_eq!(label((0.0, 20.0), 0.25), "t = 5");
    }

    #[test]
    fn playing_runs_the_whole_time_by_the_clock_and_waits_for_a_picture() {
        let start = Instant::now();
        let at = |seconds: f64| start + std::time::Duration::from_secs_f64(seconds);
        let mut playback = Playback::default();
        // The first frame only starts the clock.
        assert_eq!(playback.advance(0.0, at(0.0), true), 0.0);
        let along = playback.advance(0.0, at(0.05), true);
        assert!((along - 0.05 / PLAY_LENGTH).abs() < 1e-12, "{along}");
        // A picture still being worked out holds the slider, and the time it
        // took is not made up afterwards in one leap.
        assert_eq!(playback.advance(along, at(3.0), false), along);
        let next = playback.advance(along, at(3.01), true);
        assert!((next - along - 0.01 / PLAY_LENGTH).abs() < 1e-12, "{next}");
        assert_eq!(playback.advance(next, at(60.0), true), next + MOST_STEP);
        assert_eq!(
            playback.advance(0.999, at(60.1), true),
            1.0,
            "it stops at the end"
        );
        let plot = Rect::new(0, 0, 600, 400);
        let (button, slider) = (button(plot).unwrap(), slider(plot, 0.0).unwrap());
        assert!(
            button.right() <= slider.area.x,
            "the button stands before the slider"
        );
    }

    #[test]
    fn a_press_along_the_rail_moves_the_slider_there() {
        let plot = Rect::new(0, 0, 600, 400);
        let slider = slider(plot, 1.0).unwrap();
        let middle = f64::from(slider.area.x) + f64::from(slider.area.width) / 2.0;
        let press = slider
            .press(middle, f64::from(slider.area.centre_y()))
            .unwrap();
        let value = press.value.unwrap();
        assert!((value - 0.5).abs() < 0.05, "{value}");
        assert!(
            band(Rect::new(0, 0, 100, 100)).is_none(),
            "a small plot has none"
        );
    }
}

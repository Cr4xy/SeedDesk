//! Windows re-lay out a `Chart` per paint/pointer pass (like scrollbars); `series::regions` tracks
//! drawn pixels for line hit-testing, and `ChartStyle` never owns a painter.

pub mod axis;
pub mod legend;
pub mod readout;
pub mod series;
pub mod stroke;
pub mod zoom;

use seeddesk_ui::appearance::skin::{self, State};

use crate::canvas::Canvas;
use crate::controls::Bevel;
use crate::geom::Rect;
use crate::localtime::TimeZone;
use crate::looks;
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::{Hierarchy, WidgetSource};
use crate::widget_source;

use axis::{Scale, Span, TimeStep};

pub const DRAW: WidgetSource = widget_source!(Draw);

pub const ROLE: &str = "chart";
pub const PLOT_ROLE: &str = "plot";
pub const AXIS_ROLE: &str = "axis";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameLook {
    None,
    Flat { edge: Option<u32> },
    Rounded { radius: i32, edge: Option<u32> },
    Sunken(Bevel),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChartStyle {
    pub frame: FrameLook,
    pub face: u32,
    /// Plot background colour and corner radius when different from the frame's face.
    pub plot_face: Option<(u32, i32)>,
    /// How far the parts stand in from the frame's outside, across and down:
    /// never less than the frame's own edge.
    pub inset: (i32, i32),
    pub grid: u32,
    pub axis: u32,
    pub label: u32,
    pub title: u32,
    pub title_size: f32,
    pub label_size: f32,
    pub title_height: i32,
    pub gutter: i32,
    pub footer: i32,
    /// How far past the plot, in logical pixels, a series may still be
    /// drawn — never past the frame's inside — so a line running along the
    /// floor keeps its whole width and a dot at an end its whole round.
    pub overhang: i32,
    pub guide: u32,
    pub crosshair: u32,
    pub empty: u32,
}

impl ChartStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            frame: FrameLook::Flat {
                edge: Some(theme::role_divider()),
            },
            face: theme::role_paper(),
            plot_face: None,
            inset: (0, 0),
            grid: seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.chart_grid.argb()),
            axis: seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.chart_axis.argb()),
            label: seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.chart_label.argb()),
            title: theme::role_text_muted(),
            title_size: theme::small_text_size(),
            label_size: theme::small_text_size(),
            title_height: seeddesk_ui::appearance::metric(18),
            gutter: seeddesk_ui::appearance::metric(62),
            footer: seeddesk_ui::appearance::metric(18),
            overhang: 0,
            guide: seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.chart_guide.argb()),
            crosshair: theme::role_button_edge(),
            empty: theme::role_text_muted(),
        }
    }

    #[must_use]
    pub fn bevelled() -> Self {
        let bevel = theme::bevel();
        Self {
            frame: FrameLook::Sunken(Bevel {
                thickness: bevel.thickness,
                light: bevel.light,
                shadow: bevel.shadow,
            }),
            face: seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.chart_face.argb()),
            grid: seeddesk_ui::appearance::theme::with(|t| {
                t.palette.widgets.chart_bevelled_grid.argb()
            }),
            axis: seeddesk_ui::appearance::theme::with(|t| {
                t.palette.widgets.chart_bevelled_axis.argb()
            }),
            label: theme::role_text_muted(),
            ..Self::standard()
        }
    }

    fn edge(&self) -> i32 {
        match self.frame {
            FrameLook::None => 0,
            FrameLook::Flat { edge } | FrameLook::Rounded { edge, .. } => i32::from(edge.is_some()),
            FrameLook::Sunken(bevel) => bevel.thickness,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ticks {
    None,
    /// Numbers 1, 2 or 5 times a power of ten apart, about `spacing` logical
    /// pixels apart on the screen.
    Numbers {
        spacing: f64,
    },
    /// Moments — seconds since the epoch — on the clock and calendar of
    /// `zone`, about `spacing` logical pixels apart.
    Moments {
        zone: TimeZone,
        spacing: f64,
    },
    /// Spans of time from nought — seconds into something — about `spacing`
    /// logical pixels apart, and never finer than `finest`.
    Durations {
        spacing: f64,
        finest: f64,
    },
    /// Every multiple of one step of the axis's own values.
    Every(f64),
    /// Every so many logical pixels from the axis's low end: a grid of cells
    /// standing still on the screen, whatever the values do.
    Pixels(i32),
    Given(Vec<(f64, String)>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Labels {
    None,
    Outside,
    /// Inside the plot, along the other axis's nought, or along the edge it
    /// is nearest when its nought is out of view: a plot of the plane.
    Along,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    None,
    /// Where the other axis is nought, while that is in view.
    AtZero,
    /// Along the plot's low edge: its left side for the values up it, its
    /// bottom for the values along it.
    AtEdge,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Axis {
    pub span: Span,
    pub ticks: Ticks,
    pub labels: Labels,
    pub line: Line,
    pub grid: bool,
    pub name: &'static str,
}

impl Axis {
    #[must_use]
    pub const fn plain(span: Span, name: &'static str) -> Self {
        Self {
            span,
            ticks: Ticks::None,
            labels: Labels::None,
            line: Line::None,
            grid: false,
            name,
        }
    }

    /// The same axis with these ticks, drawn across the plot as its grid.
    #[must_use]
    pub fn ticked(self, ticks: Ticks) -> Self {
        Self {
            ticks,
            grid: true,
            ..self
        }
    }

    #[must_use]
    pub fn labelled(self, labels: Labels) -> Self {
        Self { labels, ..self }
    }

    #[must_use]
    pub fn lined(self, line: Line) -> Self {
        Self { line, ..self }
    }

    #[must_use]
    pub fn without_grid(self) -> Self {
        Self {
            grid: false,
            ..self
        }
    }
}

/// One tick, laid out: its value, where it is drawn along its axis in
/// logical pixels, and what its label says.
#[derive(Clone, Debug, PartialEq)]
pub struct Tick {
    pub value: f64,
    pub at: f64,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Title,
    Legend,
    Gutter,
    Footer,
    Plot,
    Frame,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub frame: Rect,
    /// The title row, and the end of it beside the title a legend goes in.
    pub title: Rect,
    pub legend: Rect,
    pub gutter: Rect,
    pub footer: Rect,
    pub plot: Rect,
    pub x: Scale,
    pub y: Scale,
    pub x_ticks: Vec<Tick>,
    pub y_ticks: Vec<Tick>,
    x_axis: Axis,
    y_axis: Axis,
    style: ChartStyle,
    heading: Option<String>,
}

impl Chart {
    #[must_use]
    pub fn lay_out(
        frame: Rect,
        x: Axis,
        y: Axis,
        titled: bool,
        title_width: i32,
        style: &ChartStyle,
    ) -> Self {
        let edge = style.edge();
        let inside = frame.inset_xy(style.inset.0.max(edge), style.inset.1.max(edge));
        let (title_row, rest) = if titled {
            inside.split_top(style.title_height.min(inside.height).max(0))
        } else {
            (Rect::EMPTY, inside)
        };
        let (title, legend) = if titled {
            // The legend takes everything the title does not need, a gap
            // after it, rather than a fixed share of the row.
            let (_, legend) =
                title_row.split_left((title_width + theme::role_gap()).min(title_row.width));
            (title_row, legend)
        } else {
            (Rect::EMPTY, Rect::EMPTY)
        };
        let (rest, footer) = if x.labels == Labels::Outside {
            let (rest, footer) = rest.split_bottom(style.footer.min(rest.height).max(0));
            (rest, footer)
        } else {
            (rest, Rect::EMPTY)
        };
        let (gutter, plot) = if y.labels == Labels::Outside {
            rest.split_left(style.gutter.min(rest.width).max(0))
        } else {
            (Rect::EMPTY, rest)
        };
        let footer = if footer.is_empty() {
            footer
        } else {
            Rect::new(plot.x, footer.y, plot.width, footer.height)
        };
        let x_scale = Scale::across(x.span, f64::from(plot.x), f64::from(plot.right()));
        let y_scale = Scale::up(y.span, f64::from(plot.bottom()), f64::from(plot.y));
        let x_ticks = ticks(&x.ticks, x_scale);
        let y_ticks = ticks(&y.ticks, y_scale);
        Self {
            frame,
            title,
            legend,
            gutter,
            footer,
            plot,
            x: x_scale,
            y: y_scale,
            x_ticks,
            y_ticks,
            x_axis: x,
            y_axis: y,
            style: *style,
            heading: None,
        }
    }

    /// Sets only the **Point at...** heading for the title/legend row (used when the chart's
    /// overall inspect label is longer); does not draw the title.
    #[must_use]
    pub fn titled(self, title: impl Into<String>) -> Self {
        Self {
            heading: Some(title.into()),
            ..self
        }
    }

    #[must_use]
    pub fn series_area(&self) -> Rect {
        let edge = self.style.edge();
        self.plot
            .inset(-self.style.overhang.max(0))
            .intersect(self.frame.inset(edge))
    }

    #[must_use]
    pub const fn style(&self) -> &ChartStyle {
        &self.style
    }

    #[must_use]
    pub const fn x_axis(&self) -> &Axis {
        &self.x_axis
    }

    #[must_use]
    pub const fn y_axis(&self) -> &Axis {
        &self.y_axis
    }

    /// Where the value pair `(x, y)` is drawn, in logical pixels.
    #[must_use]
    pub fn place(&self, x: f64, y: f64) -> (f64, f64) {
        (self.x.place(x), self.y.place(y))
    }

    #[must_use]
    pub fn value_at(&self, x: f64, y: f64) -> (f64, f64) {
        (self.x.value_at(x), self.y.value_at(y))
    }

    #[must_use]
    pub fn part_at(&self, x: f64, y: f64) -> Option<Part> {
        if !self.frame.holds(x, y) {
            return None;
        }
        Some(if self.plot.holds(x, y) {
            Part::Plot
        } else if self.legend.holds(x, y) && !self.legend.is_empty() {
            Part::Legend
        } else if self.title.holds(x, y) {
            Part::Title
        } else if self.gutter.holds(x, y) {
            Part::Gutter
        } else if self.footer.holds(x, y) {
            Part::Footer
        } else {
            Part::Frame
        })
    }

    pub fn paint(&self, canvas: &mut Canvas, text: &Text, title: Option<&str>) {
        self.paint_frame(canvas, text, title);
        self.paint_scales(canvas, text);
    }

    /// Draws the frame, plot face, and title; custom plot content rendered under the grid must be
    /// drawn after this and before `Chart::paint_scales`.
    pub fn paint_frame(&self, canvas: &mut Canvas, text: &Text, title: Option<&str>) {
        let style = &self.style;
        let face = looks::widget().rest(looks::colour(style.face));
        let edged = |look: skin::Look, edge: Option<u32>| match edge {
            Some(edge) => look.edge(1, looks::colour(edge)),
            None => look,
        };
        let frame = match style.frame {
            FrameLook::None => None,
            FrameLook::Flat { edge } => Some(edged(face, edge)),
            FrameLook::Rounded { radius, edge } => {
                Some(edged(face.corners(looks::rounded(radius)), edge))
            }
            FrameLook::Sunken(bevel) => Some(looks::bevelled(face, bevel)),
        };
        if let Some(look) = frame {
            looks::paint(canvas, 1.0, |canvas, theme| {
                skin::field(canvas, theme, looks::area(self.frame), &look, State::REST);
            });
        }
        if let Some((face, radius)) = style.plot_face {
            canvas.fill_rounded(self.plot, radius, face);
        }
        if let Some(title) = title {
            text.draw_in(
                canvas,
                self.title,
                Align::Left,
                title,
                style.title_size,
                style.title,
            );
        }
    }

    /// Like `Chart::paint_frame`, but leaves the plot's pixels untouched for externally rendered or
    /// read-back content (e.g. GPU overlays).
    pub fn paint_frame_around_plot(&self, canvas: &mut Canvas, text: &Text, title: Option<&str>) {
        let (frame, plot) = (self.frame, self.plot);
        let strips = [
            Rect::new(frame.x, frame.y, frame.width, plot.y - frame.y),
            Rect::new(
                frame.x,
                plot.bottom(),
                frame.width,
                frame.bottom() - plot.bottom(),
            ),
            Rect::new(frame.x, plot.y, plot.x - frame.x, plot.height),
            Rect::new(
                plot.right(),
                plot.y,
                frame.right() - plot.right(),
                plot.height,
            ),
        ];
        for strip in strips {
            if strip.width > 0 && strip.height > 0 {
                canvas.clipped(strip, |canvas| self.paint_frame(canvas, text, title));
            }
        }
    }

    pub fn paint_scales(&self, canvas: &mut Canvas, text: &Text) {
        if self.plot.is_empty() {
            return;
        }
        canvas.clipped(self.plot, |canvas| {
            self.paint_grid(canvas);
            self.paint_axis_lines(canvas);
        });
        self.paint_labels(canvas, text);
    }

    fn paint_grid(&self, canvas: &mut Canvas) {
        let plot = self.plot;
        if self.x_axis.grid {
            for tick in &self.x_ticks {
                let x = pixel_inside(tick.at, plot.x, plot.right());
                canvas.fill(Rect::new(x, plot.y, 1, plot.height), self.style.grid);
            }
        }
        if self.y_axis.grid {
            for tick in &self.y_ticks {
                let y = pixel_inside(tick.at, plot.y, plot.bottom());
                canvas.fill(Rect::new(plot.x, y, plot.width, 1), self.style.grid);
            }
        }
    }

    fn axis_lines(&self) -> (Option<i32>, Option<i32>) {
        let plot = self.plot;
        let along = match self.x_axis.line {
            Line::None => None,
            Line::AtEdge => Some(plot.bottom() - 1),
            Line::AtZero => Some(self.y.place(0.0).round() as i32)
                .filter(|y| (plot.y..plot.bottom()).contains(y)),
        };
        let up = match self.y_axis.line {
            Line::None => None,
            Line::AtEdge => Some(plot.x),
            Line::AtZero => Some(self.x.place(0.0).round() as i32)
                .filter(|x| (plot.x..plot.right()).contains(x)),
        };
        (along, up)
    }

    fn paint_axis_lines(&self, canvas: &mut Canvas) {
        let plot = self.plot;
        let (along, up) = self.axis_lines();
        if let Some(y) = along {
            canvas.fill(Rect::new(plot.x, y, plot.width, 1), self.style.axis);
        }
        if let Some(x) = up {
            canvas.fill(Rect::new(x, plot.y, 1, plot.height), self.style.axis);
        }
    }

    fn paint_labels(&self, canvas: &mut Canvas, text: &Text) {
        for (area, label, align) in self.label_boxes(text) {
            text.draw_in(
                canvas,
                area,
                align,
                &label,
                self.style.label_size,
                self.style.label,
            );
        }
    }

    fn label_boxes(&self, text: &Text) -> Vec<(Rect, String, Align)> {
        let mut boxes = Vec::new();
        let size = self.style.label_size;
        let line = text.line_height(size) + 2;
        let plot = self.plot;
        match self.x_axis.labels {
            Labels::None => {}
            Labels::Outside => {
                let footer = self.footer;
                for tick in &self.x_ticks {
                    if tick.label.is_empty() {
                        continue;
                    }
                    let width = text.measure(&tick.label, size) + 2;
                    let left = (tick.at.round() as i32 - width / 2)
                        .clamp(footer.x, (footer.right() - width).max(footer.x));
                    let area = Rect::new(left, footer.y, width, footer.height).intersect(footer);
                    boxes.push((area, tick.label.clone(), Align::Centre));
                }
            }
            Labels::Along => {
                let (along, up) = self.axis_lines();
                let top = along
                    .map_or(plot.bottom() - line, |y| y + 3)
                    .clamp(plot.y, (plot.bottom() - line).max(plot.y));
                for tick in &self.x_ticks {
                    if tick.value == 0.0 && up.is_some() {
                        continue;
                    }
                    let x = tick.at.round() as i32;
                    let area = Rect::new(x - 44, top, 88, line).intersect(plot);
                    boxes.push((area, tick.label.clone(), Align::Centre));
                }
            }
        }
        match self.y_axis.labels {
            Labels::None => {}
            Labels::Outside => {
                let gutter = self.gutter.inset_xy(theme::role_gap() / 2, 0);
                for tick in &self.y_ticks {
                    if tick.label.is_empty() {
                        continue;
                    }
                    let top = (tick.at.round() as i32 - line / 2).clamp(
                        self.gutter.y,
                        (self.gutter.bottom() - line).max(self.gutter.y),
                    );
                    let area = Rect::new(gutter.x, top, gutter.width, line);
                    boxes.push((area, tick.label.clone(), Align::Right));
                }
            }
            Labels::Along => {
                let (_, up) = self.axis_lines();
                let right = up
                    .map_or(plot.x + 30, |x| x - 4)
                    .clamp(plot.x + 30, plot.right());
                for tick in &self.y_ticks {
                    if tick.value == 0.0 {
                        continue;
                    }
                    let top = tick.at.round() as i32 - line / 2;
                    let area = Rect::new(right - 88, top, 88, line).intersect(plot);
                    boxes.push((area, tick.label.clone(), Align::Right));
                }
            }
        }
        boxes
    }

    pub fn paint_series(&self, canvas: &mut Canvas, series: &series::Series<'_>) {
        canvas.clipped(self.series_area(), |canvas| {
            series::paint(self, canvas, series)
        });
    }

    pub fn paint_guide(&self, canvas: &mut Canvas, x: f64, colour: u32) {
        let plot = self.plot;
        let at = self.x.place(x).floor() as i32;
        if (plot.x..plot.right()).contains(&at) {
            canvas.fill(Rect::new(at, plot.y, 1, plot.height), colour);
        }
    }

    pub fn paint_crosshair(&self, canvas: &mut Canvas, x: i32, y: i32) {
        let plot = self.plot;
        if !plot.holds_pixel(x, y) {
            return;
        }
        canvas.fill(Rect::new(x, plot.y, 1, plot.height), self.style.crosshair);
        canvas.fill(Rect::new(plot.x, y, plot.width, 1), self.style.crosshair);
    }

    /// Draws a dot at data value `(x, y)`; when `hole` is true, fills its centre with the plot face
    /// to distinguish it from a series dot.
    pub fn paint_point(
        &self,
        canvas: &mut Canvas,
        x: f64,
        y: f64,
        radius: f64,
        colour: u32,
        hole: f64,
    ) {
        let centre = self.place(x, y);
        canvas.clipped(self.plot, |canvas| {
            canvas.dot(centre, radius, colour);
            if hole > 0.0 {
                canvas.dot(centre, hole, self.plot_face());
            }
        });
    }

    /// Mixes `colour` 82% toward `plot_face()` so de-emphasized series stay opaque.
    #[must_use]
    pub fn faded(&self, colour: u32) -> u32 {
        crate::canvas::mix(colour, self.plot_face(), 0.82)
    }

    #[must_use]
    pub fn plot_face(&self) -> u32 {
        self.style
            .plot_face
            .map_or(self.style.face, |(face, _)| face)
    }

    pub fn paint_empty(&self, canvas: &mut Canvas, text: &Text, words: &str) {
        text.draw_in(
            canvas,
            self.plot,
            Align::Centre,
            words,
            self.style.label_size,
            self.style.empty,
        );
    }

    pub fn paint_hint(&self, canvas: &mut Canvas, text: &Text, words: &str) {
        let plot = self.plot;
        let line = text.line_height(self.style.label_size) + 2;
        if plot.width < 300 || plot.height < line * 2 || words.is_empty() {
            return;
        }
        let strip = Rect::new(
            plot.x + theme::role_gap(),
            plot.bottom() - line - 4,
            plot.width - theme::role_gap() * 2,
            line,
        );
        // High contrast strengthens grid lines enough to strike through the hint; clear behind the
        // text.
        if seeddesk_ui::appearance::high_contrast() {
            text.set_scale(canvas.scale());
            let width = text.measure(words, self.style.label_size).min(strip.width);
            let ground = Rect::new(strip.right() - width - 2, strip.y, width + 4, line);
            canvas.fill(ground.intersect(plot), self.plot_face());
        }
        text.draw_in(
            canvas,
            strip,
            Align::Right,
            words,
            self.style.label_size,
            self.style.label,
        );
    }

    /// Pushes **Point at...** nodes for logical pixel `(x, y)`, omitting the plot level when it
    /// equals the whole chart; callers must add `series::inspect`, `readout::ReadoutBox::inspect`,
    /// and `legend::Legend::inspect`.
    pub fn inspect(
        &self,
        nodes: &mut Hierarchy,
        x: f64,
        y: f64,
        label: &str,
        interactive: bool,
        sources: &[WidgetSource],
    ) -> Option<Part> {
        let part = self.part_at(x, y)?;
        let mut reported: Vec<WidgetSource> = sources.to_vec();
        reported.push(DRAW);
        nodes.push_rect(label, ROLE, interactive, self.frame, &reported);
        match part {
            Part::Plot if self.plot != self.frame => {
                nodes.push_rect("Plot", PLOT_ROLE, interactive, self.plot, &[DRAW]);
            }
            Part::Gutter => {
                nodes.push_rect(self.y_axis.name, AXIS_ROLE, false, self.gutter, &[DRAW]);
            }
            Part::Footer => {
                nodes.push_rect(self.x_axis.name, AXIS_ROLE, false, self.footer, &[DRAW]);
            }
            // The legend stands in the title's row, so an entry of it is
            // reported under the row it is in.
            Part::Title | Part::Legend => {
                let heading = self.heading.as_deref().unwrap_or(label);
                nodes.push_rect(heading, "heading", false, self.title, &[DRAW]);
            }
            Part::Plot | Part::Frame => {}
        }
        Some(part)
    }

    #[must_use]
    pub fn describe(&self, x: f64, y: f64) -> (String, String) {
        (
            describe(&self.x_axis.ticks, x),
            describe(&self.y_axis.ticks, y),
        )
    }
}

#[must_use]
pub fn describe(ticks: &Ticks, value: f64) -> String {
    match ticks {
        Ticks::Moments { zone, .. } => axis::moment_readout(value, zone, false),
        Ticks::Durations { finest, .. } => axis::duration_label(value, *finest),
        _ => axis::number_with_digits(value, 6),
    }
}

/// The whole pixel a line at `at` is drawn in, inside `low..high`: a tick
/// that lands on the plot's far edge is drawn in its last row rather than
/// just outside it.
fn pixel_inside(at: f64, low: i32, high: i32) -> i32 {
    (at.round() as i32).clamp(low, (high - 1).max(low))
}

fn ticks(ticks: &Ticks, scale: Scale) -> Vec<Tick> {
    let span = scale.span;
    let pixels = scale.pixels();
    let tick = |value: f64, label: String| Tick {
        value,
        at: scale.place(value),
        label,
    };
    match ticks {
        Ticks::None => Vec::new(),
        Ticks::Numbers { spacing } => {
            let step = axis::number_step_for(span, pixels, *spacing);
            axis::multiples(span, step)
                .into_iter()
                .map(|value| tick(value, axis::number_label(value, step)))
                .collect()
        }
        Ticks::Every(step) => axis::multiples(span, *step)
            .into_iter()
            .map(|value| tick(value, axis::number_label(value, *step)))
            .collect(),
        Ticks::Moments { zone, spacing } => {
            let step: TimeStep = axis::time_step_for(span, pixels, *spacing);
            let moments = axis::moments(span, step, zone);
            let labels = axis::moment_labels(&moments, step, zone);
            moments
                .into_iter()
                .zip(labels)
                .map(|(at, label)| tick(at, label))
                .collect()
        }
        Ticks::Durations { spacing, finest } => {
            let step = axis::duration_step(span.length().abs(), pixels / spacing.max(1.0), *finest);
            axis::multiples(span, step)
                .into_iter()
                .map(|value| tick(value, axis::duration_label(value, step)))
                .collect()
        }
        Ticks::Pixels(every) => {
            let every = f64::from((*every).max(1));
            let per_unit = scale.pixels_per_unit();
            if per_unit <= 0.0 {
                return Vec::new();
            }
            let step = every / per_unit;
            let low = span.low.min(span.high);
            let count = (pixels / every).floor() as i64;
            (1..=count.min(1000))
                .map(|index| {
                    let value = low + step * index as f64;
                    tick(value, String::new())
                })
                .filter(|tick| span.contains(tick.value))
                .collect()
        }
        Ticks::Given(given) => given
            .iter()
            .filter(|(value, _)| span.contains(*value))
            .map(|(value, label)| tick(*value, label.clone()))
            .collect(),
    }
}

#[cfg(test)]
mod tests;

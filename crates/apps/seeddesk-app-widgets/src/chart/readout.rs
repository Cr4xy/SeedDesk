//! Chart pointer readout: appears immediately on pointer entry and goes on exit (unlike
//! crate::tooltip, which waits for pointer rest). lay_out places the box in the furthest corner or
//! beside the guide line where it covers least.

use seeddesk_ui::appearance::skin;

use crate::canvas::Canvas;
use crate::colour_picker::swatch::{self, SwatchStyle};
use crate::controls::{Bevel, ButtonEdge};
use crate::geom::Rect;
use crate::looks;
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::{Hierarchy, WidgetRegion, WidgetSource};
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);

/// The role a **Point at...** answer gives a readout, and one of its lines.
pub const ROLE: &str = "tooltip";
pub const LINE_ROLE: &str = "text";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub swatch: Option<u32>,
    pub name: String,
    pub value: String,
    /// The value's own colour, when it is not the style's: a figure nobody
    /// recorded, or a load that runs hot.
    pub value_colour: Option<u32>,
    /// A line of words across the whole row rather than a name and a value:
    /// how many more there are, or why there is nothing to read.
    pub note: bool,
}

impl Row {
    #[must_use]
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn keyed(colour: u32, name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            swatch: Some(colour),
            ..Self::new(name, value)
        }
    }

    #[must_use]
    pub fn note(words: impl Into<String>) -> Self {
        Self {
            name: words.into(),
            note: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn coloured(self, colour: u32) -> Self {
        Self {
            value_colour: Some(colour),
            ..self
        }
    }

    /// What **Point at...** calls this line.
    fn label(&self) -> String {
        if self.note || self.value.is_empty() {
            self.name.clone()
        } else {
            format!("{}: {}", self.name, self.value)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Readout {
    pub heading: Option<String>,
    /// A strong line under the heading, standing apart from the rows: the
    /// whole of what the rows are a part of.
    pub lead: Option<String>,
    pub rows: Vec<Row>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReadoutStyle {
    pub face: u32,
    pub edge: ButtonEdge,
    pub heading: u32,
    pub lead: u32,
    pub name: u32,
    pub value: u32,
    pub note: u32,
    /// The line under the heading and under the lead, when there is one.
    pub divider: Option<u32>,
    pub stripe: Option<u32>,
    pub size: f32,
    pub heading_row: i32,
    pub row: i32,
    pub padding: (i32, i32),
    pub least_width: i32,
    pub width: Option<i32>,
    /// The widest a value may be before it is shortened, when the names come
    /// first.
    pub value_width: Option<i32>,
}

impl ReadoutStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            face: theme::role_dialog(),
            edge: ButtonEdge::Outlined {
                radius: seeddesk_ui::appearance::theme::with(|t| {
                    t.shape.widgets.chart_readout_radius
                }),
                width: 1,
                colour: theme::role_dialog_edge(),
            },
            heading: theme::role_text_strong(),
            lead: theme::role_text_strong(),
            name: theme::role_text_muted(),
            value: theme::role_text(),
            note: theme::role_text_muted(),
            divider: None,
            stripe: None,
            size: theme::small_text_size(),
            heading_row: seeddesk_ui::appearance::metric(15),
            row: seeddesk_ui::appearance::metric(15),
            padding: (
                seeddesk_ui::appearance::metric(6),
                seeddesk_ui::appearance::metric(4),
            ),
            least_width: seeddesk_ui::appearance::metric(132),
            width: None,
            value_width: None,
        }
    }

    #[must_use]
    pub fn bevelled() -> Self {
        let bevel = theme::bevel();
        Self {
            edge: ButtonEdge::Bevelled {
                thickness: bevel.thickness,
                light: bevel.light,
                shadow: bevel.shadow,
            },
            padding: (theme::role_gap(), theme::role_gap()),
            ..Self::standard()
        }
    }

    fn edge_width(&self) -> i32 {
        match self.edge {
            ButtonEdge::Outlined { width, .. } => width,
            ButtonEdge::Bevelled { thickness, .. } => thickness,
            ButtonEdge::Flat { .. } => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The right, while it fits there, and the left when it does not.
    Right,
    Roomier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// In the corner of `area` furthest from the pointer, so the thing being
    /// read is never under the reading of it.
    Corner { area: Rect, pointer: (i32, i32) },
    /// Places the readout beside guide on side, aligned at top (or bottom if top is None) and kept
    /// inside within.
    Beside {
        guide: Rect,
        side: Side,
        top: Option<i32>,
        bottom: i32,
        within: Rect,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReadoutBox {
    pub area: Rect,
    heading: Option<(Rect, String)>,
    lead: Option<(Rect, String)>,
    rows: Vec<(Rect, Row)>,
    value_width: i32,
    style: ReadoutStyle,
}

fn key_size() -> (i32, i32) {
    (
        seeddesk_ui::appearance::metric(14),
        seeddesk_ui::appearance::metric(3).max(2),
    )
}

#[must_use]
pub fn lay_out(text: &Text, readout: &Readout, anchor: Anchor, style: ReadoutStyle) -> ReadoutBox {
    let size = style.size;
    let (key, _) = key_size();
    let keyed = readout.rows.iter().any(|row| row.swatch.is_some());
    let key_room = if keyed { key + theme::role_gap() } else { 0 };
    let widest_value = readout
        .rows
        .iter()
        .filter(|row| !row.note)
        .map(|row| text.measure(&row.value, size))
        .max()
        .unwrap_or(0);
    let value_width = style
        .value_width
        .map_or(widest_value, |most| widest_value.min(most));
    let lines = readout
        .rows
        .iter()
        .map(|row| {
            if row.note {
                text.measure(&row.name, size)
            } else {
                key_room + text.measure(&row.name, size) + theme::role_gap() * 2 + value_width
            }
        })
        .chain(
            readout
                .heading
                .iter()
                .map(|words| text.measure(words, size)),
        )
        .chain(readout.lead.iter().map(|words| text.measure(words, size)))
        .max()
        .unwrap_or(0);
    let chrome_x = (style.edge_width() + style.padding.0) * 2;
    let chrome_y = (style.edge_width() + style.padding.1) * 2;
    let room = match anchor {
        Anchor::Corner { area, .. } => area.width,
        Anchor::Beside { within, .. } => within.width,
    };
    let width = style
        .width
        .unwrap_or_else(|| (lines + chrome_x).max(style.least_width))
        .min(room)
        .max(0);
    let count =
        i32::try_from(readout.rows.len() + usize::from(readout.lead.is_some())).unwrap_or(i32::MAX);
    let height = chrome_y
        .saturating_add(if readout.heading.is_some() {
            style.heading_row
        } else {
            0
        })
        .saturating_add(count.saturating_mul(style.row));
    let area = match anchor {
        Anchor::Corner { area, pointer } => {
            let near_top = pointer.1 < area.y + area.height / 2;
            let near_left = pointer.0 < area.x + area.width / 2;
            Rect::new(
                if near_left {
                    area.right() - width - theme::role_gap()
                } else {
                    area.x + theme::role_gap()
                },
                if near_top {
                    area.bottom() - height - theme::role_gap()
                } else {
                    area.y + theme::role_gap()
                },
                width,
                height,
            )
            .intersect(area)
        }
        Anchor::Beside {
            guide,
            side,
            top,
            bottom,
            within,
        } => {
            let height = height.min(within.height).max(0);
            let right = guide.right() + theme::role_gap();
            let (x, width) = match side {
                Side::Right if right + width <= within.right() => (right, width),
                Side::Right => ((guide.x - theme::role_gap() - width).max(within.x), width),
                Side::Roomier => {
                    // Clamp width to the chosen side's available room so the readout never overlaps
                    // guide or extends past within.
                    let before = (guide.x - theme::role_gap() - within.x).max(0);
                    let after = (within.right() - guide.right() - theme::role_gap()).max(0);
                    if after >= before {
                        (right, width.min(after))
                    } else {
                        let width = width.min(before);
                        (guide.x - theme::role_gap() - width, width)
                    }
                }
            };
            let wanted = top.unwrap_or(bottom - height);
            let y = wanted.clamp(within.y, (within.bottom() - height).max(within.y));
            Rect::new(x, y, width, height)
        }
    };
    let edge = style.edge_width();
    let body = area.inset(edge).inset_xy(style.padding.0, style.padding.1);
    let mut top = body.y;
    let heading = readout.heading.as_ref().map(|words| {
        let line = Rect::new(body.x, top, body.width, style.heading_row);
        top += style.heading_row;
        (line, words.clone())
    });
    let lead = readout.lead.as_ref().map(|words| {
        let line = Rect::new(body.x, top, body.width, style.row);
        top += style.row;
        (line, words.clone())
    });
    let rows = readout
        .rows
        .iter()
        .map(|row| {
            let line = Rect::new(body.x, top, body.width, style.row);
            top += style.row;
            (line, row.clone())
        })
        .collect();
    ReadoutBox {
        area,
        heading,
        lead,
        rows,
        value_width,
        style,
    }
}

impl ReadoutBox {
    /// The box's face, and each of its rows: where the row is, where its
    /// colour key, its name and its value go, and the row itself.
    fn parts(&self) -> impl Iterator<Item = (usize, Rect, Rect, Rect, Rect, &Row)> + '_ {
        let (key, key_height) = key_size();
        let keyed = self.rows.iter().any(|(_, row)| row.swatch.is_some());
        self.rows
            .iter()
            .enumerate()
            .map(move |(index, (line, row))| {
                let (key_area, rest) = if keyed {
                    line.split_left((key + theme::role_gap()).min(line.width))
                } else {
                    (Rect::EMPTY, *line)
                };
                let (name, value) = rest.split_right(self.value_width.min(rest.width));
                let swatch = Rect::new(
                    key_area.x,
                    line.centre_y() - key_height / 2,
                    key.min(key_area.width),
                    key_height,
                );
                (index, *line, swatch, name, value, row)
            })
    }

    pub fn rows(&self) -> impl Iterator<Item = (Rect, &Row)> + '_ {
        self.rows.iter().map(|(line, row)| (*line, row))
    }

    /// Draw the box and everything it says. A readout stands in front of
    /// everything else on its chart, so a window paints it last.
    pub fn paint(&self, canvas: &mut Canvas, text: &Text) {
        let style = &self.style;
        let area = self.area;
        if area.is_empty() {
            return;
        }
        canvas.cover(area);
        // A readout is a caption standing in front of its chart: the
        // tooltip's skin draws its plate.
        let face = looks::widget().rest(looks::colour(style.face));
        let look = match style.edge {
            ButtonEdge::Outlined {
                radius,
                width,
                colour,
            } => face
                .edge(width, looks::colour(colour))
                .corners(looks::rounded(radius)),
            ButtonEdge::Bevelled {
                thickness,
                light,
                shadow,
            } => looks::bevelled(
                face,
                Bevel {
                    thickness,
                    light,
                    shadow,
                },
            ),
            ButtonEdge::Flat { radius } => face.corners(looks::rounded(radius)),
        };
        looks::paint(canvas, 1.0, |canvas, theme| {
            skin::tooltip(canvas, theme, looks::area(area), &look);
        });
        let inside = area.inset(style.edge_width());
        canvas.clipped(inside, |canvas| {
            for (line, words, colour) in self
                .heading
                .iter()
                .map(|(line, words)| (line, words, style.heading))
                .chain(
                    self.lead
                        .iter()
                        .map(|(line, words)| (line, words, style.lead)),
                )
            {
                text.draw_in(canvas, *line, Align::Left, words, style.size, colour);
                if let Some(divider) = style.divider {
                    canvas.fill(Rect::new(line.x, line.bottom() - 1, line.width, 1), divider);
                }
            }
            for (index, line, key, name, value, row) in self.parts() {
                if index % 2 == 1 {
                    if let Some(stripe) = style.stripe {
                        canvas.fill(line, stripe);
                    }
                }
                if row.note {
                    text.draw_in(canvas, line, Align::Left, &row.name, style.size, style.note);
                    continue;
                }
                if let Some(colour) = row.swatch {
                    swatch::swatch(canvas, key, colour, swatch::Look::IDLE, &SwatchStyle::key());
                }
                text.draw_in(canvas, name, Align::Left, &row.name, style.size, style.name);
                text.draw_in(
                    canvas,
                    value,
                    Align::Right,
                    &row.value,
                    style.size,
                    row.value_colour.unwrap_or(style.value),
                );
            }
        });
    }

    /// Reports the readout (named by heading or first line, attributed to definition) and the hit
    /// row for Point at... inspection; returns whether hit.
    pub fn inspect(&self, nodes: &mut Hierarchy, x: f64, y: f64, definition: WidgetSource) -> bool {
        if !self.area.holds(x, y) {
            return false;
        }
        let label = self
            .heading
            .as_ref()
            .map(|(_, words)| words.clone())
            .or_else(|| self.lead.as_ref().map(|(_, words)| words.clone()))
            .or_else(|| self.rows.first().map(|(_, row)| row.label()))
            .unwrap_or_else(|| "Readout".to_owned());
        nodes.push(
            label,
            ROLE,
            false,
            WidgetRegion::logical(self.area),
            &[definition, DRAW],
        );
        let lines = self
            .heading
            .iter()
            .chain(self.lead.iter())
            .map(|(line, words)| (*line, words.clone()))
            .chain(self.rows.iter().map(|(line, row)| (*line, row.label())));
        for (line, words) in lines {
            if line.holds(x, y) {
                nodes.push_rect(words, LINE_ROLE, false, line, &[DRAW]);
                break;
            }
        }
        true
    }
}

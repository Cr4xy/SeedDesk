//! Chart series legend along the title strip: every series gets a hoverable entry to fade others
//! and highlight its line.
//! Crowded names shorten to share width; unplaceable entries fold into a trailing `+N` count so no
//! drawn line goes unmentioned.

use crate::canvas::Canvas;
use crate::colour_picker::swatch::{self, SwatchStyle};
use crate::geom::Rect;
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::{Hierarchy, WidgetSource};
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);

pub const ENTRY_ROLE: &str = "legend-item";

/// The narrowest a name may be shortened to before the strip stops naming
/// series and shows only their colours.
const LEAST_NAME: i32 = 18;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub area: Rect,
    pub swatch: Rect,
    pub label: Rect,
    pub shown: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Legend {
    pub strip: Rect,
    pub entries: Vec<Entry>,
    pub left_out: usize,
    size: f32,
}

fn key() -> (i32, i32) {
    (
        seeddesk_ui::appearance::metric(14),
        seeddesk_ui::appearance::metric(3).max(2),
    )
}

/// Lays out legend entries along `strip` from the left at `size`; returns no entries for a single
/// series.
#[must_use]
pub fn lay_out(text: &Text, strip: Rect, names: &[&str], size: f32) -> Legend {
    let mut legend = Legend {
        strip,
        entries: Vec::new(),
        left_out: 0,
        size,
    };
    if strip.is_empty() || names.len() < 2 {
        return legend;
    }
    let (key_width, key_height) = key();
    let chrome = key_width + theme::role_gap() / 2;
    let between = theme::role_gap();
    let count = i32::try_from(names.len()).unwrap_or(1).max(1);
    let widest = names
        .iter()
        .map(|name| text.measure(name, size))
        .max()
        .unwrap_or(0);
    let share = (strip.width - between * (count - 1)) / count - chrome;
    let room = widest.min(share.max(0));
    let mut left = strip.x;
    for name in names {
        let shown = if room >= LEAST_NAME {
            text.ellipsize(name, size, room)
        } else {
            String::new()
        };
        let label = text.measure(&shown, size);
        let width = chrome + label;
        if left + width > strip.right() {
            break;
        }
        legend.entries.push(Entry {
            area: Rect::new(left, strip.y, width, strip.height),
            swatch: Rect::new(
                left,
                strip.centre_y() - key_height / 2,
                key_width,
                key_height,
            ),
            label: Rect::new(left + chrome, strip.y, label, strip.height),
            shown,
        });
        left += width + between;
    }
    legend.left_out = names.len() - legend.entries.len();
    legend
}

/// Lays out entries in equal shares of `strip` (omitting single series) so live-reading labels do
/// not shift later entries as numbers change width.
#[must_use]
pub fn lay_out_even(text: &Text, strip: Rect, names: &[&str], size: f32) -> Legend {
    let mut legend = Legend {
        strip,
        entries: Vec::new(),
        left_out: 0,
        size,
    };
    if strip.is_empty() || names.len() < 2 {
        return legend;
    }
    let (key_width, key_height) = key();
    let chrome = key_width + theme::role_gap() / 2;
    let count = i32::try_from(names.len()).unwrap_or(1).max(1);
    let share = strip.width / count;
    for (index, name) in names.iter().enumerate() {
        let left = strip.x + share * i32::try_from(index).unwrap_or(0);
        let room = share - chrome - theme::role_gap();
        let shown = if room >= LEAST_NAME {
            text.ellipsize(name, size, room)
        } else {
            String::new()
        };
        legend.entries.push(Entry {
            area: Rect::new(left, strip.y, share - theme::role_gap(), strip.height),
            swatch: Rect::new(
                left,
                strip.centre_y() - key_height / 2,
                key_width,
                key_height,
            ),
            label: Rect::new(left + chrome, strip.y, room.max(0), strip.height),
            shown,
        });
    }
    legend
}

impl Legend {
    #[must_use]
    pub fn entry_at(&self, x: f64, y: f64) -> Option<usize> {
        self.entries.iter().position(|entry| entry.area.holds(x, y))
    }

    pub fn paint(
        &self,
        canvas: &mut Canvas,
        text: &Text,
        colours: &[u32],
        only: Option<usize>,
        fade: impl Fn(u32) -> u32,
    ) {
        for (index, entry) in self.entries.iter().enumerate() {
            let Some(colour) = colours.get(index).copied() else {
                continue;
            };
            let pointed = only == Some(index);
            let faint = only.is_some() && !pointed;
            swatch::swatch(
                canvas,
                entry.swatch,
                if faint { fade(colour) } else { colour },
                swatch::Look::IDLE,
                &SwatchStyle::key(),
            );
            text.draw_in(
                canvas,
                entry.label,
                Align::Left,
                &entry.shown,
                self.size,
                // A series switched off can be switched on again, so its
                // name stays readable: quieter than the ones shown.
                match (pointed, faint) {
                    (true, _) => theme::role_text_strong(),
                    (_, true) => theme::role_text_muted(),
                    _ => theme::role_text(),
                },
            );
        }
        if self.left_out > 0 {
            if let Some(last) = self.entries.last() {
                text.draw_in(
                    canvas,
                    Rect::new(
                        last.area.right() + theme::role_gap(),
                        self.strip.y,
                        (self.strip.right() - last.area.right() - theme::role_gap()).max(0),
                        self.strip.height,
                    ),
                    Align::Left,
                    &format!("+{}", crate::regional::integer(self.left_out)),
                    self.size,
                    theme::role_text_muted(),
                );
            }
        }
    }

    pub fn inspect(
        &self,
        nodes: &mut Hierarchy,
        x: f64,
        y: f64,
        names: &[&str],
        sources: &[WidgetSource],
    ) -> bool {
        let Some(index) = self.entry_at(x, y) else {
            return false;
        };
        let mut reported = sources.to_vec();
        reported.push(DRAW);
        nodes.push_rect(
            names.get(index).copied().unwrap_or_default(),
            ENTRY_ROLE,
            false,
            self.entries[index].area,
            &reported,
        );
        true
    }
}

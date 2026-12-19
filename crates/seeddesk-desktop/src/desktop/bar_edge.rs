use super::*;

// Top/bottom bars are rows and side bars are columns one chip wide plus margins; layouts work in
// along-bar spans rather than x/y.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum BarEdge {
    #[default]
    Bottom,
    Left,
    Top,
    Right,
}

impl BarEdge {
    /// Every edge, in the order Settings steps through them: once around the
    /// display from where a bar stands by default.
    pub(super) const ALL: [Self; 4] = [Self::Bottom, Self::Left, Self::Top, Self::Right];

    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(super) const fn is_side(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Bottom => ui_static("Bottom edge"),
            Self::Left => ui_static("Left edge"),
            Self::Top => ui_static("Top edge"),
            Self::Right => ui_static("Right edge"),
        }
    }

    /// Falls back to the bottom edge when a side bar would leave no room for Settings beside it,
    /// otherwise the user could not move the bar back.
    pub(super) fn fitted(self, output: Rect) -> Self {
        if !self.is_side() || Self::fits_side(output) {
            self
        } else {
            Self::Bottom
        }
    }

    fn fits_side(output: Rect) -> bool {
        output.width - side_bar_width() >= settings_min_width() + clock_margin() * 2
            && output.height >= side_bar_width() * 4
    }

    /// Which end of its list a panel opened on this bar shows first when it
    /// has room for only part of it: the one nearest the bar.
    pub(super) const fn panel_edge(self) -> PanelEdge {
        match self {
            Self::Bottom => PanelEdge::Bottom,
            Self::Left | Self::Top | Self::Right => PanelEdge::Top,
        }
    }

    pub(super) const fn along(self, point: Point) -> f64 {
        if self.is_side() {
            point.y
        } else {
            point.x
        }
    }

    pub(super) const fn start(self, rectangle: Rect) -> i32 {
        if self.is_side() {
            rectangle.y
        } else {
            rectangle.x
        }
    }

    pub(super) const fn length(self, rectangle: Rect) -> i32 {
        if self.is_side() {
            rectangle.height
        } else {
            rectangle.width
        }
    }

    pub(super) const fn end(self, rectangle: Rect) -> i32 {
        self.start(rectangle) + self.length(rectangle)
    }

    pub(super) const fn span(self, rectangle: Rect, start: i32, length: i32) -> Rect {
        if self.is_side() {
            Rect {
                y: start,
                height: length,
                ..rectangle
            }
        } else {
            Rect {
                x: start,
                width: length,
                ..rectangle
            }
        }
    }

    pub(super) const fn inset_across(self, rectangle: Rect, margin: i32) -> Rect {
        if self.is_side() {
            Rect {
                x: rectangle.x + margin,
                width: rectangle.width - margin * 2,
                ..rectangle
            }
        } else {
            Rect {
                y: rectangle.y + margin,
                height: rectangle.height - margin * 2,
                ..rectangle
            }
        }
    }

    /// `rectangle` reaching `by` further towards the edge of the display, so
    /// that a pointer pushed against that edge still meets it.
    pub(super) const fn reaching_out(self, rectangle: Rect, by: i32) -> Rect {
        match self {
            Self::Bottom => Rect {
                height: rectangle.height + by,
                ..rectangle
            },
            Self::Top => Rect {
                y: rectangle.y - by,
                height: rectangle.height + by,
                ..rectangle
            },
            Self::Left => Rect {
                x: rectangle.x - by,
                width: rectangle.width + by,
                ..rectangle
            },
            Self::Right => Rect {
                width: rectangle.width + by,
                ..rectangle
            },
        }
    }

    pub(super) const fn strip(self, rectangle: Rect, thickness: i32) -> Rect {
        match self {
            Self::Bottom => Rect {
                y: rectangle.bottom() - thickness,
                height: thickness,
                ..rectangle
            },
            Self::Top => Rect {
                height: thickness,
                ..rectangle
            },
            Self::Left => Rect {
                width: thickness,
                ..rectangle
            },
            Self::Right => Rect {
                x: rectangle.right() - thickness,
                width: thickness,
                ..rectangle
            },
        }
    }

    /// The bar between `control` and the panels standing on the bar's inner
    /// edge: what a pointer crosses on the way from one to the other.
    pub(super) const fn bridge(self, bar: Rect, control: Rect) -> Rect {
        match self {
            Self::Bottom => Rect {
                y: bar.y,
                height: max(control.y - bar.y, 0),
                ..control
            },
            Self::Top => Rect {
                y: control.bottom(),
                height: max(bar.bottom() - control.bottom(), 0),
                ..control
            },
            Self::Left => Rect {
                x: control.right(),
                width: max(bar.right() - control.right(), 0),
                ..control
            },
            Self::Right => Rect {
                x: bar.x,
                width: max(control.x - bar.x, 0),
                ..control
            },
        }
    }

    pub(super) const fn without_strip(self, rectangle: Rect, thickness: i32) -> Rect {
        match self {
            Self::Bottom => Rect {
                height: rectangle.height - thickness,
                ..rectangle
            },
            Self::Top => Rect {
                y: rectangle.y + thickness,
                height: rectangle.height - thickness,
                ..rectangle
            },
            Self::Left => Rect {
                x: rectangle.x + thickness,
                width: rectangle.width - thickness,
                ..rectangle
            },
            Self::Right => Rect {
                width: rectangle.width - thickness,
                ..rectangle
            },
        }
    }
}

const fn max(left: i32, right: i32) -> i32 {
    if left > right {
        left
    } else {
        right
    }
}

/// How wide a bar down one side is: one resting program chip and the margin
/// that keeps it off both edges. Keep room for the built-in status marks
/// even in a theme with very small chips.
pub(super) fn side_bar_width() -> i32 {
    let pitch = seeddesk_ui::appearance::theme::shell::ShellSpacing::ORIGINAL.tray_item_width;
    (window_button_mark_width() + window_button_margin() * 2).max(shell_px(pitch))
}

pub(super) fn bar_thickness(edge: BarEdge) -> i32 {
    if edge.is_side() {
        side_bar_width()
    } else {
        bar_height()
    }
}

pub(super) fn window_button_resting_length(edge: BarEdge) -> i32 {
    if edge.is_side() {
        bar_height() - window_button_margin() * 2
    } else {
        window_button_mark_width()
    }
}

pub(super) fn side_bar_text_width() -> i32 {
    side_bar_width() - 2
}

/// Which end of a control on the bar a panel opened by it lines up with, by
/// where that end is along the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PanelAlong {
    Start(i32),
    End(i32),
}

/// The display less the strip its bar stands on, whatever else reserves room
/// there: where the panels a bar opens stand.
pub(super) fn clear_of_bar(output: ShellOutput) -> Rect {
    output
        .edge
        .without_strip(output.rectangle, bar_thickness(output.edge))
}

pub(super) fn clear_of_shown_bar(output: ShellOutput) -> Rect {
    if output.shows_bar() {
        clear_of_bar(output)
    } else {
        output.rectangle
    }
}

pub(super) fn panel_on_bar(
    output: ShellOutput,
    width: i32,
    height: i32,
    along: PanelAlong,
) -> Rect {
    let area = clear_of_bar(output);
    let within = |low: i32, high: i32, length: i32| {
        let start = match along {
            PanelAlong::Start(start) => start,
            PanelAlong::End(end) => end - length,
        };
        start.clamp(low, (high - length).max(low))
    };
    let (x, y) = match output.edge {
        BarEdge::Bottom => (within(area.x, area.right(), width), area.bottom() - height),
        BarEdge::Top => (within(area.x, area.right(), width), area.y),
        BarEdge::Left => (area.x, within(area.y, area.bottom(), height)),
        BarEdge::Right => (area.right() - width, within(area.y, area.bottom(), height)),
    };
    Rect {
        x,
        y,
        width,
        height,
    }
}

/// Wraps label to width; splits spaceless clock/date strings before new numbers and drops trailing
/// separators so each line centers cleanly, cutting pieces wider than width.
pub(super) fn column_lines(font: ShellFont, label: &str, width: i32) -> Vec<String> {
    let fits = |text: &str| text_width(font, trimmed_line(text)) <= width;
    let mut lines: Vec<String> = Vec::new();
    let mut open = String::new();
    let close = |open: &mut String, lines: &mut Vec<String>| {
        let line = trimmed_line(open);
        if !line.is_empty() {
            lines.push(fitted_text(font, line, width));
        }
        open.clear();
    };
    for word in label.split_whitespace() {
        let joined = if open.is_empty() {
            word.to_owned()
        } else {
            format!("{open} {word}")
        };
        if fits(&joined) {
            open = joined;
            continue;
        }
        close(&mut open, &mut lines);
        for piece in number_pieces(word) {
            let joined = format!("{open}{piece}");
            if !open.is_empty() && !fits(&joined) {
                close(&mut open, &mut lines);
                open = piece.to_owned();
            } else {
                open = joined;
            }
        }
    }
    close(&mut open, &mut lines);
    lines
}

fn trimmed_line(line: &str) -> &str {
    line.trim_matches(|character: char| {
        character.is_whitespace() || matches!(character, ':' | '/' | '-' | ',' | '.')
    })
}

/// One word split in front of every number in it but the first character.
fn number_pieces(word: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut previous_is_digit = true;
    for (at, character) in word.char_indices() {
        let digit = character.is_ascii_digit();
        if digit && !previous_is_digit && at > start {
            pieces.push(&word[start..at]);
            start = at;
        }
        previous_is_digit = digit;
    }
    pieces.push(&word[start..]);
    pieces
}

pub(super) fn bar_edges(state: &DesktopState) -> BTreeMap<String, BarEdge> {
    if matches!(state.display_change, DisplayChange::Pending { .. }) {
        if let Some(edges) = &generation_state(state).display_trial_edges {
            return edges.clone();
        }
    }
    persistent_state(state).bar_edges.clone()
}

/// The edges the pending edit stands for. A bar at its ordinary place is not
/// stored, and the choice made for a display that is away is left standing.
pub(super) fn pending_bar_edges(
    state: &DesktopState,
    settings: &DisplaySettings,
) -> BTreeMap<String, BarEdge> {
    let mut edges = persistent_state(state).bar_edges.clone();
    for (name, pending) in settings.connectors.iter().zip(&settings.displays) {
        if pending.bar_edge.is_default() {
            edges.remove(name);
        } else {
            edges.insert(name.clone(), pending.bar_edge);
        }
    }
    edges
}

impl PendingDisplay {
    pub(super) fn bar_edge_choices(self) -> Vec<BarEdge> {
        BarEdge::ALL
            .into_iter()
            .filter(|edge| edge.fitted(self.rectangle()) == *edge)
            .collect()
    }

    pub(super) fn shown_bar_edge(self) -> BarEdge {
        self.bar_edge.fitted(self.rectangle())
    }

    pub(super) fn shell_output(self) -> ShellOutput {
        ShellOutput::sized_on(self.rectangle(), self.bar_edge)
    }
}

/// Adjusts windows only when a display's bar edge actually changes (preserving user-dragged
/// positions later): tiled windows remap to the new work area, and free windows overlapping the new
/// bar step clear so title bars are not hidden.
pub(super) fn settle_bar_edges(state: &mut DesktopState) {
    let outputs = shell_outputs(state);
    // Only the edges that are not the ordinary one are kept, so a desktop
    // whose bars were never moved carries nothing for this.
    let now = outputs
        .iter()
        .enumerate()
        .filter(|(_, output)| !output.edge.is_default())
        .filter_map(|(index, output)| Some((bar_output_name(state, index)?, output.edge)))
        .collect::<BTreeMap<_, _>>();
    let before = generation_state(state).settled_bar_edges.clone();
    if now == before {
        return;
    }
    for (index, output) in outputs.iter().copied().enumerate() {
        let moved_from = bar_output_name(state, index)
            .map(|name| before.get(&name).copied().unwrap_or_default())
            .filter(|edge| output.bar && *edge != output.edge);
        if let Some(edge) = moved_from {
            carry_windows_to_bar_edge(state, output, edge);
        }
    }
    update_generation_state(state, |generation| generation.settled_bar_edges = now);
}

fn carry_windows_to_bar_edge(state: &mut DesktopState, output: ShellOutput, from: BarEdge) {
    let old = work_area(ShellOutput {
        edge: from,
        ..output
    });
    let new = work_area(output);
    let bar = bar_rect(output);
    let carried = generation_state(state).drag.map(|drag| drag.window);
    for index in 0..state.windows.len() {
        let window = &state.windows[index];
        let (id, rectangle) = (window.id, window.rectangle);
        if window.presentation.fullscreen
            || window.presentation.maximized
            || carried == Some(id)
            || !output.rectangle.contains(rectangle_middle(rectangle))
        {
            continue;
        }
        let divided = divided_area(state, window_desktop(state, id), old);
        if let Some((_, slot)) = window_arrangement(&[divided], rectangle) {
            // The dividers of the old area do not describe the new one, so
            // the window takes its slot of the new area divided evenly.
            if let Some(rectangle) = DividedArea::even(new).slot(slot) {
                state.windows[index].rectangle = rectangle;
            }
            continue;
        }
        if rectangle_intersection(rectangle, bar).is_none() {
            continue;
        }
        let place = |at: i32, length: i32, low: i32, high: i32| at.min(high - length).max(low);
        let moved = match output.edge {
            BarEdge::Top => Rect {
                y: place(
                    rectangle.y.max(new.y),
                    rectangle.height,
                    new.y,
                    new.bottom(),
                ),
                ..rectangle
            },
            BarEdge::Left => Rect {
                x: place(rectangle.x.max(new.x), rectangle.width, new.x, new.right()),
                ..rectangle
            },
            BarEdge::Right => Rect {
                x: place(rectangle.x, rectangle.width, new.x, new.right()),
                ..rectangle
            },
            BarEdge::Bottom => Rect {
                y: place(rectangle.y, rectangle.height, new.y, new.bottom()),
                ..rectangle
            },
        };
        state.windows[index].rectangle = moved;
    }
}

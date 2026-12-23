use super::*;

// Display settings model: every edit maintains a complete broker-valid pending configuration, so
// Apply never has to explain a refusal.

pub(super) fn settings_state(state: &DesktopState) -> Option<DisplaySettings> {
    generation_state(state).settings.clone()
}

pub(super) fn connected_displays(state: &DesktopState) -> Vec<&DesktopDisplay> {
    state
        .displays
        .iter()
        .chain(&state.disabled_displays)
        .collect()
}

/// Resolve by connector identity, not active output index; disabled displays have no output index.
pub(super) fn settings_display<'a>(
    state: &'a DesktopState,
    settings: &DisplaySettings,
    index: usize,
) -> Option<&'a DesktopDisplay> {
    let name = settings.connectors.get(index)?;
    state
        .displays
        .iter()
        .chain(&state.disabled_displays)
        .find(|display| &display.name == name)
}

/// Where one display stands against another, along the edge they share.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DisplaySide {
    Left,
    Right,
    Above,
    Below,
}

impl DisplaySide {
    pub(super) const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Above, Self::Below];

    /// `moved` standing on this side of `beside`, their top or left edges in line.
    fn place(self, moved: Rect, beside: Rect) -> Rect {
        let (x, y) = match self {
            Self::Left => (beside.x - moved.width, beside.y),
            Self::Right => (beside.right(), beside.y),
            Self::Above => (beside.x, beside.y - moved.height),
            Self::Below => (beside.x, beside.bottom()),
        };
        Rect { x, y, ..moved }
    }

    /// `other` further out by the size of `moved` where it lies beyond `beside` on this side.
    fn make_room(self, other: Rect, moved: Rect, beside: Rect) -> Rect {
        let Rect { mut x, mut y, .. } = other;
        match self {
            Self::Left if other.right() <= beside.x => x -= moved.width,
            Self::Right if other.x >= beside.right() => x += moved.width,
            Self::Above if other.bottom() <= beside.y => y -= moved.height,
            Self::Below if other.y >= beside.bottom() => y += moved.height,
            _ => {}
        }
        Rect { x, y, ..other }
    }

    /// The side of `other` on which `display` stands, if they share an edge there.
    pub(super) fn between(display: Rect, other: Rect) -> Option<Self> {
        let beside = display.y < other.bottom() && other.y < display.bottom();
        let stacked = display.x < other.right() && other.x < display.right();
        Self::ALL.into_iter().find(|side| match side {
            Self::Left => beside && display.right() == other.x,
            Self::Right => beside && display.x == other.right(),
            Self::Above => stacked && display.bottom() == other.y,
            Self::Below => stacked && display.y == other.bottom(),
        })
    }
}

/// One choice about one display of a staged arrangement, or about all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DisplayEdit {
    Enabled(bool),
    Primary,
    /// Show the primary display's picture on every enabled display, or extend the desktop again.
    Mirror(bool),
    Place {
        side: DisplaySide,
        beside: usize,
    },
    Mode(DisplayMode),
    Orientation(DisplayOrientation),
    Scale(u32),
    Bar(bool),
    BarEdge(BarEdge),
    AdaptiveSync(bool),
}

/// The mode as `pending` shows it: turned with the display.
pub(super) fn turned_mode(pending: PendingDisplay) -> DisplayMode {
    let (width, height) = pending
        .orientation
        .size(pending.mode.width, pending.mode.height);
    DisplayMode {
        width,
        height,
        ..pending.mode
    }
}

/// Makes one choice in a staged arrangement and leaves the whole of it one the broker takes.
/// Nothing reaches the hardware before Apply. Answers whether the choice could be made, which it
/// cannot where the display does not offer it.
pub(super) fn edit_display(
    state: &DesktopState,
    settings: &mut DisplaySettings,
    index: usize,
    edit: DisplayEdit,
) -> bool {
    let (Some(display), Some(pending)) = (
        settings_display(state, settings, index),
        settings.displays.get(index).copied(),
    ) else {
        return false;
    };
    let displays = &mut settings.displays;
    match edit {
        DisplayEdit::Enabled(enabled) => {
            let last = displays.iter().filter(|display| display.enabled).count() <= 1;
            if pending.enabled == enabled || (!enabled && last) {
                return false;
            }
            displays[index].enabled = enabled;
            if !enabled {
                displays[index].primary = false;
                displays[index].mirrored = false;
            }
            if !displays
                .iter()
                .any(|display| display.enabled && display.primary)
            {
                if let Some(primary) = displays.iter_mut().find(|display| display.enabled) {
                    primary.primary = true;
                    primary.mirrored = false;
                    primary.bar = true;
                }
            }
            repack_pending(displays);
        }
        DisplayEdit::Primary => {
            if !pending.enabled {
                return false;
            }
            let mirror = displays.iter().any(|display| display.mirrored);
            for (other, display) in displays.iter_mut().enumerate() {
                display.primary = other == index;
                display.mirrored = display.enabled && mirror && !display.primary;
            }
            // The display that takes the primary mark takes back its bar with
            // it, so the mark alone can never leave the desktop barless.
            displays[index].bar = true;
        }
        DisplayEdit::Mirror(mirror) => {
            if displays.len() < 2 {
                return false;
            }
            if !displays.iter().any(|display| display.mirrored) {
                settings.extend_positions = displays
                    .iter()
                    .map(|display| (display.x, display.y))
                    .collect();
            }
            for (other, display) in displays.iter_mut().enumerate() {
                display.mirrored = display.enabled && mirror && !display.primary;
                if !mirror {
                    if let Some((x, y)) = settings.extend_positions.get(other).copied() {
                        display.x = x;
                        display.y = y;
                    }
                }
            }
        }
        DisplayEdit::Place { side, beside } => {
            let Some(placed) = placed_beside(displays, index, side, beside) else {
                return false;
            };
            for (index, rectangle) in placed {
                displays[index].x = rectangle.x;
                displays[index].y = rectangle.y;
            }
        }
        DisplayEdit::Mode(mode) => {
            if !display.modes.contains(&mode) {
                return false;
            }
            displays[index].mode = mode;
        }
        DisplayEdit::Orientation(orientation) => displays[index].orientation = orientation,
        DisplayEdit::Scale(scale) => {
            if pending.mirrored || scale != clamped_scale_percent(turned_mode(pending), scale) {
                return false;
            }
            displays[index].scale_percent = scale;
        }
        DisplayEdit::Bar(bar) => {
            // The primary display's bar is the one every other bar may be hidden against.
            if pending.primary {
                return false;
            }
            displays[index].bar = bar;
        }
        DisplayEdit::BarEdge(edge) => {
            if !bar_edge_offered(pending) || !pending.bar_edge_choices().contains(&edge) {
                return false;
            }
            displays[index].bar_edge = edge;
        }
        DisplayEdit::AdaptiveSync(on) => {
            if !pending.enabled || pending.mirrored || !adaptive_sync_available(display) {
                return false;
            }
            displays[index].adaptive_sync = if on {
                DisplayAdaptiveSync::Fullscreen
            } else {
                DisplayAdaptiveSync::Off
            };
        }
    }
    let changed = &mut displays[index];
    changed.scale_percent = clamped_scale_percent(turned_mode(*changed), changed.scale_percent);
    settle_pending(displays);
    true
}

/// Every enabled display's place once `moved` stands on `side` of `beside`. The others keep their
/// places as far as they can: those in the way move out, and the hole `moved` leaves closes.
fn placed_beside(
    displays: &[PendingDisplay],
    moved: usize,
    side: DisplaySide,
    beside: usize,
) -> Option<Vec<(usize, Rect)>> {
    let standing = enabled_pending_rectangles(displays);
    if moved == beside || displays.iter().any(|display| display.mirrored) {
        return None;
    }
    let of = |wanted| {
        standing
            .iter()
            .find_map(|(index, rectangle)| (*index == wanted).then_some(*rectangle))
    };
    let (from, _) = (of(moved)?, of(beside)?);
    let closed = |rectangle: Rect, across: bool, down: bool| Rect {
        x: rectangle.x - i32::from(across && rectangle.x >= from.right()) * from.width,
        y: rectangle.y - i32::from(down && rectangle.y >= from.bottom()) * from.height,
        ..rectangle
    };
    [(false, false), (true, false), (false, true)]
        .into_iter()
        .flat_map(|(across, down)| [(across, down, false), (across, down, true)])
        .find_map(|(across, down, make_room)| {
            let anchor = closed(of(beside)?, across, down);
            let placed: Vec<_> = standing
                .iter()
                .map(|&(index, rectangle)| {
                    let rectangle = if index == moved {
                        side.place(rectangle, anchor)
                    } else {
                        let rectangle = closed(rectangle, across, down);
                        if make_room {
                            side.make_room(rectangle, from, anchor)
                        } else {
                            rectangle
                        }
                    };
                    (index, rectangle)
                })
                .collect();
            let rectangles: Vec<_> = placed.iter().map(|(_, rectangle)| *rectangle).collect();
            validate_display_layout(&rectangles).ok().map(|()| placed)
        })
}

/// Makes one choice in the open panel's staged arrangement.
pub(super) fn edit_open_settings(
    state: &mut DesktopState,
    index: usize,
    edit: DisplayEdit,
) -> bool {
    if matches!(
        state.display_change,
        DisplayChange::Pending { .. } | DisplayChange::Saving { .. }
    ) {
        return false;
    }
    let Some(mut settings) = settings_state(state) else {
        return false;
    };
    let edited = edit_display(state, &mut settings, index, edit);
    if edited {
        settings.drag = None;
        settings.scale_drag = None;
        update_generation_state(state, |generation| generation.settings = Some(settings));
    }
    edited
}

/// The output the panel stands on, if it is open and that output can still
/// show it.
pub(super) fn settings_output(state: &DesktopState) -> Option<(usize, ShellOutput)> {
    let settings = settings_state(state)?;
    let output = shell_outputs(state).get(settings.output).copied()?;
    settings_layout(output).map(|_| (settings.output, output))
}

/// The panel's opening state for one output: every display's configuration
/// exactly as it is running, with that output's own display selected.
pub(super) fn open_settings(state: &DesktopState, output: usize) -> Option<DisplaySettings> {
    if state.displays.is_empty() || state.displays.len() != state.outputs.len() {
        return None;
    }
    let persistent = persistent_state(state);
    let hidden = &persistent.hidden_bars;
    let bar_edge_of = |name: &String| persistent.bar_edges.get(name).copied().unwrap_or_default();
    let mut displays = state
        .displays
        .iter()
        .zip(state.outputs.iter().copied())
        .map(|(display, rectangle)| PendingDisplay {
            enabled: true,
            x: rectangle.x,
            y: rectangle.y,
            mode: display.mode,
            orientation: display.orientation,
            mirrored: display.mirror_of.is_some(),
            scale_percent: display.scale_percent,
            primary: display.primary,
            // The panel opens on the bars that are really up, which for the
            // primary display is one whatever the stored choice reads.
            bar: display.primary || !hidden.contains(&display.name),
            bar_edge: bar_edge_of(&display.name),
            adaptive_sync: display.adaptive_sync,
        })
        .collect::<Vec<_>>();
    displays.extend(
        state
            .disabled_displays
            .iter()
            .map(|display| PendingDisplay {
                enabled: false,
                x: 0,
                y: 0,
                mode: display.mode,
                orientation: display.orientation,
                mirrored: false,
                scale_percent: display.scale_percent,
                primary: false,
                bar: !hidden.contains(&display.name),
                bar_edge: bar_edge_of(&display.name),
                adaptive_sync: display.adaptive_sync,
            }),
    );
    Some(DisplaySettings {
        identity: SurfaceIdentity::new(),
        connectors: connected_displays(state)
            .into_iter()
            .map(|display| display.name.clone())
            .collect(),
        extend_positions: state
            .displays
            .iter()
            .zip(&state.outputs)
            .map(|(display, rectangle)| {
                persistent
                    .extend_positions
                    .get(&display.name)
                    .copied()
                    .unwrap_or((rectangle.x, rectangle.y))
            })
            .chain(state.disabled_displays.iter().map(|display| {
                persistent
                    .extend_positions
                    .get(&display.name)
                    .copied()
                    .unwrap_or((0, 0))
            }))
            .collect(),
        output,
        selected: output.min(displays.len() - 1),
        displays,
        drag: None,
        scale_drag: None,
    })
}

#[cfg(test)]
pub(super) fn pending_rectangles(displays: &[PendingDisplay]) -> Vec<Rect> {
    displays
        .iter()
        .copied()
        .map(PendingDisplay::rectangle)
        .collect()
}

/// Preview geometry with its complete draft index retained explicitly.
pub(super) fn enabled_pending_rectangles(displays: &[PendingDisplay]) -> Vec<(usize, Rect)> {
    displays
        .iter()
        .enumerate()
        .filter(|(_, display)| display.enabled)
        .map(|(index, display)| (index, display.rectangle()))
        .collect()
}

/// Translates a pending layout so its smallest corner is the origin, which is
/// what the broker does with the layout it accepts.
pub(super) fn normalize_pending(displays: &mut [PendingDisplay]) {
    let (Some(origin_x), Some(origin_y)) = (
        displays
            .iter()
            .filter(|display| display.enabled)
            .map(|display| display.x)
            .min(),
        displays
            .iter()
            .filter(|display| display.enabled)
            .map(|display| display.y)
            .min(),
    ) else {
        return;
    };
    for display in displays.iter_mut().filter(|display| display.enabled) {
        display.x -= origin_x;
        display.y -= origin_y;
    }
}

/// Re-packs enabled unmirrored displays into a top-aligned left-to-right row preserving current
/// order; avoids leaving an invalid torn layout after refresh or scale resizes.
pub(super) fn repack_pending(displays: &mut [PendingDisplay]) {
    let mut order = (0..displays.len())
        .filter(|index| displays[*index].enabled && !displays[*index].mirrored)
        .collect::<Vec<_>>();
    order.sort_by_key(|index| (displays[*index].x, displays[*index].y, *index));
    let mut x = 0;
    for index in order {
        let (width, _) = displays[index].size();
        displays[index].x = x;
        displays[index].y = 0;
        x += width;
    }
    if let Some(source) = displays
        .iter()
        .find(|display| display.enabled && display.primary)
        .copied()
    {
        for display in displays
            .iter_mut()
            .filter(|display| display.enabled && display.mirrored)
        {
            display.x = source.x;
            display.y = source.y;
        }
    }
}

pub(super) fn settle_pending(displays: &mut [PendingDisplay]) {
    if displays.iter().any(|display| display.mirrored)
        || validate_display_layout(
            &displays
                .iter()
                .filter(|display| display.enabled)
                .copied()
                .map(PendingDisplay::rectangle)
                .collect::<Vec<_>>(),
        )
        .is_err()
    {
        repack_pending(displays);
    }
    normalize_pending(displays);
}

pub(super) struct PreviewMap {
    pub(super) bounds: Rect,
    pub(super) factor: f64,
    pub(super) origin_x: i32,
    pub(super) origin_y: i32,
}

pub(super) fn preview_map(area: Rect, rectangles: &[Rect]) -> Option<PreviewMap> {
    let first = *rectangles.first()?;
    let bounds = rectangles.iter().copied().fold(first, |bounds, rectangle| {
        let x = bounds.x.min(rectangle.x);
        let y = bounds.y.min(rectangle.y);
        Rect {
            x,
            y,
            width: bounds.right().max(rectangle.right()) - x,
            height: bounds.bottom().max(rectangle.bottom()) - y,
        }
    });
    if bounds.width <= 0 || bounds.height <= 0 {
        return None;
    }
    let inset = shell_metric(|s| s.settings_preview_inset);
    let room_width = area.width - inset * 2;
    let room_height = area.height - inset * 2;
    if room_width <= 0 || room_height <= 0 {
        return None;
    }
    let factor = (f64::from(room_width) / f64::from(bounds.width))
        .min(f64::from(room_height) / f64::from(bounds.height));
    if !factor.is_finite() || factor <= 0.0 {
        return None;
    }
    let drawn_width = (f64::from(bounds.width) * factor).round() as i32;
    let drawn_height = (f64::from(bounds.height) * factor).round() as i32;
    Some(PreviewMap {
        bounds,
        factor,
        origin_x: area.x + (area.width - drawn_width) / 2,
        origin_y: area.y + (area.height - drawn_height) / 2,
    })
}

impl PreviewMap {
    pub(super) fn tile(&self, rectangle: Rect) -> Rect {
        let x = self.to_preview_x(rectangle.x);
        let y = self.to_preview_y(rectangle.y);
        Rect {
            x,
            y,
            width: (self.to_preview_x(rectangle.right()) - x).max(1),
            height: (self.to_preview_y(rectangle.bottom()) - y).max(1),
        }
    }

    pub(super) fn to_preview_x(&self, value: i32) -> i32 {
        self.origin_x + (f64::from(value - self.bounds.x) * self.factor).round() as i32
    }

    pub(super) fn to_preview_y(&self, value: i32) -> i32 {
        self.origin_y + (f64::from(value - self.bounds.y) * self.factor).round() as i32
    }

    pub(super) fn to_desktop(&self, point: Point) -> Point {
        Point {
            x: f64::from(self.bounds.x) + (point.x - f64::from(self.origin_x)) / self.factor,
            y: f64::from(self.bounds.y) + (point.y - f64::from(self.origin_y)) / self.factor,
        }
    }

    pub(super) fn to_desktop_distance(&self, preview_pixels: i32) -> i32 {
        (f64::from(preview_pixels) / self.factor).round() as i32
    }
}

/// Places a dragged display flush against a neighbour where the full layout remains gapless and
/// non-overlapping (always broker-valid), snapping near top, bottom, or centre alignments.
pub(super) fn snapped_position(
    rectangles: &[Rect],
    moved: usize,
    raw: Point,
    snap: i32,
) -> Option<(i32, i32)> {
    let target = *rectangles.get(moved)?;
    let (width, height) = (target.width, target.height);
    let raw_x = raw.x.round() as i32;
    let raw_y = raw.y.round() as i32;
    let align = |value: i32, low: i32, high: i32, preferred: [i32; 3]| {
        preferred
            .into_iter()
            .filter(|candidate| (low..=high).contains(candidate))
            .min_by_key(|candidate| (candidate - value).abs())
            .filter(|candidate| (candidate - value).abs() <= snap)
            .unwrap_or_else(|| value.clamp(low, high))
    };
    let mut best: Option<((i32, i32), i64)> = None;
    for (index, other) in rectangles.iter().copied().enumerate() {
        if index == moved {
            continue;
        }
        // Require >=1px span overlap so neighbours share an edge segment, not just a corner.
        let along_y = align(
            raw_y,
            other.y - height + 1,
            other.bottom() - 1,
            [
                other.y,
                other.bottom() - height,
                other.y + (other.height - height) / 2,
            ],
        );
        let along_x = align(
            raw_x,
            other.x - width + 1,
            other.right() - 1,
            [
                other.x,
                other.right() - width,
                other.x + (other.width - width) / 2,
            ],
        );
        for (x, y) in [
            (other.right(), along_y),
            (other.x - width, along_y),
            (along_x, other.bottom()),
            (along_x, other.y - height),
        ] {
            let mut candidate = rectangles.to_vec();
            candidate[moved] = Rect { x, y, ..target };
            if validate_display_layout(&candidate).is_err() {
                continue;
            }
            let distance = i64::from(x - raw_x).pow(2) + i64::from(y - raw_y).pow(2);
            if best.is_none_or(|(_, best_distance)| distance < best_distance) {
                best = Some(((x, y), distance));
            }
        }
    }
    best.map(|(position, _)| position)
}

pub(super) fn continue_tile_drag(state: &mut DesktopState) {
    let Some(settings) = settings_state(state) else {
        return;
    };
    let (Some(drag), Some(layout)) = (
        settings.drag,
        settings_output(state).and_then(|(_, output)| settings_layout(output)),
    ) else {
        return;
    };
    let enabled = enabled_pending_rectangles(&settings.displays);
    let Some(moved) = enabled.iter().position(|(index, _)| *index == drag.display) else {
        return;
    };
    let rectangles = enabled
        .iter()
        .map(|(_, rectangle)| *rectangle)
        .collect::<Vec<_>>();
    let Some(map) = preview_map(layout.preview, &rectangles) else {
        return;
    };
    let pointer = map.to_desktop(state.pointer);
    let raw = Point {
        x: pointer.x - drag.offset_x,
        y: pointer.y - drag.offset_y,
    };
    let snap = map.to_desktop_distance(SETTINGS_SNAP);
    let Some((x, y)) = snapped_position(&rectangles, moved, raw, snap) else {
        return;
    };
    update_settings(state, |settings| {
        settings.displays[drag.display].x = x;
        settings.displays[drag.display].y = y;
        normalize_pending(&mut settings.displays);
    });
}

/// Carries the pointer's travel since the press into the dragged display's
/// render scale. The scale is continuous, so this walks it one whole percent
/// at a time and never snaps to a preset.
pub(super) fn continue_scale_drag(state: &mut DesktopState) {
    let Some(settings) = settings_state(state) else {
        return;
    };
    let Some(drag) = settings.scale_drag else {
        return;
    };
    let Some(pending) = settings.displays.get(drag.display).copied() else {
        return;
    };
    let travel = (state.pointer.x - drag.start_pointer_x) * SETTINGS_SCALE_PERCENT_PER_PIXEL;
    // A pointer that has run far past either end of the range, or a coordinate
    // that is not a number at all, saturates in the narrowing cast and is then
    // bounded like any other scale.
    let reached = clamped_scale_percent(
        turned_mode(pending),
        (f64::from(drag.start_scale_percent) + travel).round() as u32,
    );
    if reached == pending.scale_percent {
        return;
    }
    update_settings(state, |settings| {
        settings.displays[drag.display].scale_percent = reached;
        settle_pending(&mut settings.displays);
    });
}

pub(super) fn update_settings(state: &mut DesktopState, update: impl FnOnce(&mut DisplaySettings)) {
    update_generation_state(state, |generation| {
        if let Some(settings) = generation.settings.as_mut() {
            update(settings);
        }
    });
}

/// The refresh rates one display offers at the resolution it is set to,
/// lowest first. Resolution selection is a separate control.
pub(super) fn refresh_choices(display: &DesktopDisplay, mode: DisplayMode) -> Vec<DisplayMode> {
    let mut choices = display
        .modes
        .iter()
        .copied()
        .filter(|candidate| candidate.width == mode.width && candidate.height == mode.height)
        .collect::<Vec<_>>();
    choices.sort_by_key(|candidate| candidate.refresh_mhz);
    choices
}

/// One mode per supported resolution, preferring the current refresh rate
/// and otherwise the closest advertised rate. Changing resolution never invents
/// timings or silently selects a different refresh when the old one is offered.
pub(super) fn resolution_choices(display: &DesktopDisplay, mode: DisplayMode) -> Vec<DisplayMode> {
    let mut modes = display.modes.clone();
    modes.sort_by_key(|candidate| {
        (
            candidate.width,
            candidate.height,
            (i64::from(candidate.refresh_mhz) - i64::from(mode.refresh_mhz)).abs(),
        )
    });
    modes.dedup_by_key(|candidate| (candidate.width, candidate.height));
    modes
}

pub(super) const ORIENTATIONS: [DisplayOrientation; 4] = [
    DisplayOrientation::Landscape,
    DisplayOrientation::Portrait,
    DisplayOrientation::Inverted,
    DisplayOrientation::PortraitLeft,
];
pub(super) fn orientation_label(orientation: DisplayOrientation) -> &'static str {
    match orientation {
        DisplayOrientation::Landscape => "Landscape",
        DisplayOrientation::Portrait => "Portrait right",
        DisplayOrientation::Inverted => "Upside down",
        DisplayOrientation::PortraitLeft => "Portrait left",
    }
}

/// Largest render scale `mode` can carry; scaling only shrinks the logical desktop, so valid scales
/// form an unbroken range from `MIN_DISPLAY_SCALE_PERCENT` up to this maximum.
pub(super) fn max_scale_percent(mode: DisplayMode) -> u32 {
    (MIN_DISPLAY_SCALE_PERCENT..=MAX_DISPLAY_SCALE_PERCENT)
        .take_while(|scale| {
            oriented_display_size(mode, *scale, DisplayOrientation::Landscape).is_some()
        })
        .last()
        .unwrap_or(MIN_DISPLAY_SCALE_PERCENT)
}

pub(super) fn clamped_scale_percent(mode: DisplayMode, scale_percent: u32) -> u32 {
    scale_percent.clamp(MIN_DISPLAY_SCALE_PERCENT, max_scale_percent(mode))
}

/// The render scale one arrow press away, or `None` at either end of what the
/// mode can carry. The arrows move by the finest scale the protocol expresses,
/// so between them and the value box's drag every scale is reachable exactly.
pub(super) fn stepped_scale(mode: DisplayMode, scale_percent: u32, forward: bool) -> Option<u32> {
    let stepped = if forward {
        scale_percent.checked_add(1)?
    } else {
        scale_percent.checked_sub(1)?
    };
    (stepped >= MIN_DISPLAY_SCALE_PERCENT && stepped <= max_scale_percent(mode)).then_some(stepped)
}

pub(super) fn stepped<T: Copy + PartialEq>(choices: &[T], current: T, forward: bool) -> Option<T> {
    let index = choices.iter().position(|choice| *choice == current)?;
    let next = if forward {
        index.checked_add(1)?
    } else {
        index.checked_sub(1)?
    };
    choices.get(next).copied()
}

pub(super) fn cycled<T: Copy + PartialEq>(choices: &[T], current: T, forward: bool) -> Option<T> {
    let index = choices.iter().position(|choice| *choice == current)?;
    let step = if forward { 1 } else { choices.len() - 1 };
    choices
        .get((index + step) % choices.len())
        .copied()
        .filter(|choice| *choice != current)
}

/// Whether a display carries a bar of its own, which can stand on another of its edges.
pub(super) fn bar_edge_offered(pending: PendingDisplay) -> bool {
    pending.enabled && !pending.mirrored && pending.bar
}

/// The edge one press of the bar position's arrows away, or `None` where the
/// display carries no bar to move. The edges stand around the display, so the
/// arrows go around it and never come to an end.
pub(super) fn stepped_bar_edge(pending: PendingDisplay, forward: bool) -> Option<BarEdge> {
    if !bar_edge_offered(pending) {
        return None;
    }
    cycled(
        &pending.bar_edge_choices(),
        pending.shown_bar_edge(),
        forward,
    )
}

pub(super) fn stepped_lock_after(current: u64, forward: bool) -> Option<u64> {
    if forward {
        LOCK_AFTER_CHOICES_SECONDS
            .iter()
            .copied()
            .find(|choice| *choice > current)
    } else {
        LOCK_AFTER_CHOICES_SECONDS
            .iter()
            .copied()
            .rev()
            .find(|choice| *choice < current)
    }
}

pub(super) fn lock_after_label(seconds: u64) -> String {
    match seconds {
        0 => "Never".to_owned(),
        1 => "1 second".to_owned(),
        seconds if seconds < 60 => format!("{seconds} seconds"),
        60 => "1 minute".to_owned(),
        seconds if seconds % 60 == 0 => format!("{} minutes", seconds / 60),
        seconds => format!("{seconds} seconds"),
    }
}

/// Whether a display can vary its refresh rate without a modeset, which is the
/// only way the broker ever switches it. Anything else, including a failed
/// query, offers no choice.
pub(super) fn adaptive_sync_available(display: &DesktopDisplay) -> bool {
    use seeddesk_core::desktop_protocol::{DisplayHardwareFact, DisplayVrrSupport};
    display.physical.as_ref().is_some_and(|physical| {
        physical.capabilities.vrr
            == DisplayHardwareFact::Known {
                value: DisplayVrrSupport::Advertised,
            }
    })
}

pub(super) fn refresh_label(mode: DisplayMode) -> String {
    let whole = mode.refresh_mhz / 1000;
    let hundredths = (mode.refresh_mhz % 1000) / 10;
    format!("{whole}.{hundredths:02} Hz")
}

pub(super) fn pending_scale_label(pending: PendingDisplay) -> String {
    if pending.mirrored {
        ui_static("From primary").to_owned()
    } else {
        scale_label(pending.scale_percent)
    }
}

pub(super) fn scale_label(scale_percent: u32) -> String {
    format!("{}.{:02}", scale_percent / 100, scale_percent % 100)
}

pub(super) fn resolution_label(mode: DisplayMode) -> String {
    format!("{}x{}", mode.width, mode.height)
}

/// The configuration the panel would hand the broker, if the broker would
/// take it. Apply is offered only while this answers `Some`.
pub(super) fn applicable_configuration(
    state: &DesktopState,
    settings: &DisplaySettings,
) -> Option<Vec<DisplayConfiguration>> {
    if matches!(
        state.display_change,
        DisplayChange::Pending { .. } | DisplayChange::Saving { .. }
    ) || settings.displays.len() != state.displays.len() + state.disabled_displays.len()
        || settings.connectors.len() != settings.displays.len()
    {
        return None;
    }
    // Keeping a mode must leave a way to open this panel again. Small
    // secondary/projector modes can still share a usable primary desktop.
    let primary = settings
        .displays
        .iter()
        .find(|display| display.enabled && display.primary)?;
    settings_layout(primary.shell_output())?;
    let requested = settings
        .connectors
        .iter()
        .zip(settings.displays.iter().copied())
        .map(|(name, pending)| DisplayConfiguration {
            enabled: pending.enabled,
            orientation: pending.orientation,
            mirror_of: pending.mirrored.then(|| {
                settings.connectors[settings
                    .displays
                    .iter()
                    .position(|display| display.primary)
                    .unwrap_or(0)]
                .clone()
            }),
            name: name.clone(),
            x: pending.x,
            y: pending.y,
            mode: pending.mode,
            scale_percent: pending.scale_percent,
            primary: pending.primary,
            adaptive_sync: pending.adaptive_sync,
        })
        .collect::<Vec<_>>();
    validate_display_configuration(
        &connected_displays(state)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>(),
        &requested,
    )
    .ok()
    .map(|_| requested)
}

/// Preserves hidden_bars entries for disconnected displays instead of dropping them on apply.
pub(super) fn hidden_bars(state: &DesktopState, settings: &DisplaySettings) -> BTreeSet<String> {
    let connected = settings
        .connectors
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut hidden = persistent_state(state)
        .hidden_bars
        .iter()
        .filter(|name| !connected.contains(name.as_str()))
        .cloned()
        .collect::<BTreeSet<_>>();
    hidden.extend(
        settings
            .connectors
            .iter()
            .zip(settings.displays.iter())
            .filter(|(_, pending)| !pending.bar)
            .map(|(name, _)| name.clone()),
    );
    hidden
}

/// Hands a staged arrangement to the broker, which tries it until the person keeps it, and
/// answers nothing where the broker would not take it. The panel makes way for the question.
pub(super) fn apply_display_settings(
    state: &mut DesktopState,
    settings: &DisplaySettings,
) -> Option<DesktopAction> {
    let requested = applicable_configuration(state, settings)?;
    let hidden = hidden_bars(state, settings);
    let edges = pending_bar_edges(state, settings);
    // Stage the opaque preferences with the hardware transaction. Neither
    // half is durable until the person keeps the result.
    let mut proposed = state.clone();
    update_persistent_state(&mut proposed, |persistent| {
        persistent.hidden_bars = hidden.clone();
        persistent.bar_edges = edges.clone();
        // Where each independent connector stood, so returning from Mirror
        // primary can put the desktop back the way it was arranged rather
        // than in a row. A mirrored edit keeps whatever was already stored.
        for (index, (display, pending)) in settings
            .connectors
            .iter()
            .zip(&settings.displays)
            .enumerate()
        {
            let position = if settings.displays.iter().any(|display| display.mirrored) {
                settings.extend_positions.get(index).copied()
            } else {
                Some((pending.x, pending.y))
            };
            if let Some(position) = position {
                persistent
                    .extend_positions
                    .insert(display.clone(), position);
            }
        }
    });
    if let Err(error) = validate_saved_settings(&persistent_state(&proposed)) {
        eprintln!("display_settings_not_proposed reason={error:#}");
        return None;
    }
    update_generation_state(state, |generation| {
        generation.settings = None;
        generation.display_trial_bars = Some(hidden);
        generation.display_trial_edges = Some(edges);
    });
    Some(DesktopAction::ConfigureDisplays {
        output_colors: None,
        displays: requested,
        timeout_seconds: DISPLAY_CONFIRMATION_SECONDS,
        persistent_state: proposed.persistent_state.encode(),
    })
}

pub(super) fn handle_settings_press(state: &mut DesktopState, button: u32) -> DesktopAction {
    let (Some(settings), Some((_, output))) = (settings_state(state), settings_output(state))
    else {
        return DesktopAction::None;
    };
    let Some(layout) = settings_layout(output) else {
        return DesktopAction::None;
    };
    let pointer = state.pointer;
    if color_tab(&layout).contains(pointer) {
        update_generation_state(state, |generation| {
            generation.display_color.settings_page = !generation.display_color.settings_page;
            generation.power.settings_page = false;
        });
        return cancel_color_import(state);
    }
    if power_tab(&layout).contains(pointer) {
        update_generation_state(state, |g| {
            g.power.settings_page = !g.power.settings_page;
            g.display_color.settings_page = false;
        });
        return cancel_color_import(state);
    }
    if generation_state(state).power.settings_page {
        return handle_power_settings(state, &layout);
    }
    let color_page = generation_state(state).display_color.settings_page;
    if open_settings_button(&layout).is_some_and(|button| button.contains(pointer)) {
        return open_section_in_settings(
            state,
            if color_page {
                activation::SECTION_DISPLAY_COLOR
            } else {
                activation::SECTION_DISPLAYS
            },
        );
    }
    if color_page {
        return handle_color_settings_press(state, &layout, &settings);
    }
    if layout.apply.contains(pointer) {
        return apply_display_settings(state, &settings).unwrap_or(DesktopAction::None);
    }

    if layout.close.contains(pointer) {
        update_generation_state(state, |generation| generation.settings = None);
        return DesktopAction::None;
    }
    if layout.preview.contains(pointer) && !settings.displays.iter().any(|display| display.mirrored)
    {
        let enabled = enabled_pending_rectangles(&settings.displays);
        let rectangles = enabled
            .iter()
            .map(|(_, rectangle)| *rectangle)
            .collect::<Vec<_>>();
        if let Some(map) = preview_map(layout.preview, &rectangles) {
            let desktop = map.to_desktop(pointer);
            if let Some((index, rectangle)) = enabled
                .iter()
                .rev()
                .find(|(_, rectangle)| rectangle.contains(desktop))
            {
                let index = *index;
                // A lone display has nowhere to go, so it is only selected.
                let drag = (enabled.len() > 1).then_some(TileDrag {
                    display: index,
                    button,
                    offset_x: desktop.x - f64::from(rectangle.x),
                    offset_y: desktop.y - f64::from(rectangle.y),
                });
                update_settings(state, |settings| {
                    settings.selected = index;
                    settings.drag = drag;
                });
            }
        }
        return DesktopAction::None;
    }
    let lock_after = persistent_state(state).lock_after_seconds.0;
    let (decrement, _, increment) = stepper_boxes(layout.lock_after);
    for (box_rectangle, forward) in [(decrement, false), (increment, true)] {
        if box_rectangle.contains(pointer) {
            if let Some(seconds) = stepped_lock_after(lock_after, forward) {
                choose_lock_after(state, seconds);
            }
            return DesktopAction::None;
        }
    }
    let selected = settings.selected;
    let Some(display) = settings_display(state, &settings, selected) else {
        return DesktopAction::None;
    };
    let Some(pending) = settings.displays.get(selected).copied() else {
        return DesktopAction::None;
    };
    if layout.enabled.contains(pointer) {
        if display_enable_available(state, &settings) {
            edit_open_settings(state, selected, DisplayEdit::Enabled(!pending.enabled));
        }
        return DesktopAction::None;
    }
    let (decrement, _, increment) = stepper_boxes(layout.selected);
    for (rectangle, forward) in [(decrement, false), (increment, true)] {
        if rectangle.contains(pointer) {
            let choices = (0..settings.displays.len()).collect::<Vec<_>>();
            if let Some(index) = stepped(&choices, selected, forward) {
                update_settings(state, |settings| settings.selected = index);
            }
            return DesktopAction::None;
        }
    }
    let (extend, _, mirror) = stepper_boxes(layout.arrangement);
    if (extend.contains(pointer) || mirror.contains(pointer)) && settings.displays.len() > 1 {
        let edit = DisplayEdit::Mirror(mirror.contains(pointer));
        edit_open_settings(state, selected, edit);
        return DesktopAction::None;
    }
    let steps = [
        (
            layout.resolution,
            [false, true].map(|forward| {
                stepped(
                    &resolution_choices(display, pending.mode),
                    pending.mode,
                    forward,
                )
                .map(DisplayEdit::Mode)
            }),
        ),
        (
            layout.orientation,
            [false, true].map(|forward| {
                stepped(&ORIENTATIONS, pending.orientation, forward).map(DisplayEdit::Orientation)
            }),
        ),
        (
            layout.bar_edge,
            [false, true]
                .map(|forward| stepped_bar_edge(pending, forward).map(DisplayEdit::BarEdge)),
        ),
        (
            layout.refresh,
            [false, true].map(|forward| {
                stepped(
                    &refresh_choices(display, pending.mode),
                    pending.mode,
                    forward,
                )
                .map(DisplayEdit::Mode)
            }),
        ),
        (
            layout.scale,
            [false, true].map(|forward| {
                stepped_scale(turned_mode(pending), pending.scale_percent, forward)
                    .map(DisplayEdit::Scale)
            }),
        ),
    ];
    for (row, [back, forward]) in steps {
        let (decrement, _, increment) = stepper_boxes(row);
        for (rectangle, edit) in [(decrement, back), (increment, forward)] {
            if rectangle.contains(pointer) {
                if let Some(edit) = edit {
                    edit_open_settings(state, selected, edit);
                }
                return DesktopAction::None;
            }
        }
    }
    for (row, edit) in [
        (layout.primary, DisplayEdit::Primary),
        (layout.display_bar, DisplayEdit::Bar(!pending.bar)),
        (
            layout.adaptive_sync,
            DisplayEdit::AdaptiveSync(pending.adaptive_sync == DisplayAdaptiveSync::Off),
        ),
    ] {
        if row.contains(pointer) {
            edit_open_settings(state, selected, edit);
            return DesktopAction::None;
        }
    }
    if pending.mirrored {
        return DesktopAction::None;
    }
    let (_, value, _) = stepper_boxes(layout.scale);
    if value.contains(pointer) {
        // The scale is continuous, so its value box is a control of its own:
        // dragging it sweeps the whole range the arrows walk one percent at a
        // time.
        let drag = ScaleDrag {
            display: selected,
            button,
            start_scale_percent: pending.scale_percent,
            start_pointer_x: pointer.x,
        };
        update_settings(state, |settings| settings.scale_drag = Some(drag));
        return DesktopAction::None;
    }
    DesktopAction::None
}

// Calendar model: read-only month view over the bar clock's civil time; only month navigation is
// supported.

/// Proleptic Gregorian year range (`1..=9999`, matching 4-digit titles and `weekday_index`'s
/// congruence); stored views outside it are dropped rather than drawn.
pub(super) const CALENDAR_MIN_YEAR: i32 = 1;
pub(super) const CALENDAR_MAX_YEAR: i32 = 9999;

pub(super) const CALENDAR_WEEKDAY_NAMES: [&str; 7] =
    ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

pub(super) fn is_calendar_month(year: i32, month: u8) -> bool {
    (CALENDAR_MIN_YEAR..=CALENDAR_MAX_YEAR).contains(&year) && (1..=12).contains(&month)
}

pub(super) fn month_label(year: i32, month: u8) -> String {
    format!("{} {year}", month_name(month))
}

pub(super) fn is_leap_year(year: i32) -> bool {
    year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
}

pub(super) fn days_in_month(year: i32, month: u8) -> i32 {
    match month {
        2 if is_leap_year(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Weekday index (0 = Mon..6 = Sun) via Sakamoto's algorithm.
pub(super) fn weekday_index(year: i32, month: u8, day: i32) -> i32 {
    // Leap day is the year's last day for this congruence, so January and
    // February are counted against the year before.
    let shifted = if month <= 2 { year - 1 } else { year };
    let month_shift = match month {
        1 => 0,
        2 => 3,
        3 => 2,
        4 => 5,
        5 => 0,
        6 => 3,
        7 => 5,
        8 => 1,
        9 => 4,
        10 => 6,
        11 => 2,
        _ => 4,
    };
    let sunday_first =
        (shifted + shifted / 4 - shifted / 100 + shifted / 400 + month_shift + day).rem_euclid(7);
    (sunday_first + 6).rem_euclid(7)
}

pub(super) fn stepped_month(year: i32, month: u8, forward: bool) -> Option<(i32, u8)> {
    let (year, month) = match (forward, month) {
        (true, 12) => (year.saturating_add(1), 1),
        (true, month) => (year, month.saturating_add(1)),
        (false, 1) => (year.saturating_sub(1), 12),
        (false, month) => (year, month.saturating_sub(1)),
    };
    is_calendar_month(year, month).then_some((year, month))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CalendarDay {
    pub(super) year: i32,
    pub(super) month: u8,
    pub(super) day: u8,
    pub(super) inside: bool,
}

/// 6-row Monday-first month grid padded with neighbouring months' days; cells are `None` only at
/// the `1..=9999` year boundaries where no neighbour exists.
#[cfg(test)]
pub(super) fn calendar_days(year: i32, month: u8) -> Vec<Option<CalendarDay>> {
    calendar_days_from(year, month, 0)
}

pub(super) fn calendar_days_from(year: i32, month: u8, first_day: u8) -> Vec<Option<CalendarDay>> {
    let leading = (weekday_index(year, month, 1) - i32::from(first_day)).rem_euclid(7);
    let length = days_in_month(year, month);
    let previous = stepped_month(year, month, false);
    let next = stepped_month(year, month, true);
    (0..CALENDAR_COLUMNS * CALENDAR_ROWS)
        .map(|cell| {
            let offset = cell - leading;
            if offset < 0 {
                previous.map(|(year, month)| {
                    calendar_day(year, month, days_in_month(year, month) + offset + 1, false)
                })
            } else if offset < length {
                Some(calendar_day(year, month, offset + 1, true))
            } else {
                next.map(|(year, month)| calendar_day(year, month, offset - length + 1, false))
            }
        })
        .collect()
}

pub(super) fn calendar_day(year: i32, month: u8, day: i32, inside: bool) -> CalendarDay {
    CalendarDay {
        year,
        month,
        day: u8::try_from(day).expect("a day of a civil month fits u8"),
        inside,
    }
}

pub(super) fn calendar_state(state: &DesktopState) -> Option<Calendar> {
    generation_state(state).calendar
}

/// The output the calendar stands on, if it is open and that output can still
/// show it.
pub(super) fn calendar_output(state: &DesktopState) -> Option<(usize, ShellOutput)> {
    let calendar = calendar_state(state)?;
    let output = shell_outputs(state).get(calendar.output).copied()?;
    calendar_layout(output).map(|_| (calendar.output, output))
}

pub(super) fn window_menu_state(state: &DesktopState) -> Option<WindowMenu> {
    generation_state(state).window_menu.clone()
}

/// Returns the open window menu and its output, closing if its window/display/bar disappears or a
/// bar button overflows off the narrowest strip; menus from a chip's window list anchor to the
/// press instead and close only with their window.
pub(super) fn open_window_menu(state: &DesktopState) -> Option<(usize, WindowMenuLayout)> {
    let (menu, layout) = window_menu_candidate(state)?;
    Some((menu.output, hold_window_menu_layout(state, menu, layout)))
}

pub(super) fn synchronize_window_menu(state: &DesktopState) {
    if let Some((menu, layout)) = window_menu_candidate(state) {
        synchronize_window_menu_layout(state, menu, layout);
    } else {
        forget_window_menu_layout();
    }
}

fn window_menu_candidate(state: &DesktopState) -> Option<(WindowMenu, WindowMenuLayout)> {
    let menu = window_menu_state(state)?;
    let output = shell_outputs(state).get(menu.output).copied()?;
    let items = window_menu_items(state, &menu);
    let layout = match menu.at {
        Some(at) => hung_menu_layout(
            output,
            at,
            &items,
            WINDOW_MENU_MIN_WIDTH,
            WINDOW_MENU_MAX_WIDTH,
        )?,
        None => {
            let button = displayed_window_buttons(state, menu.output)
                .into_iter()
                .find(|button| button.entry.stands_for(&menu.target))?;
            window_menu_layout_for_button(output, &items, &button)?
        }
    };
    if let Some(offset) = menu.scroll {
        PANEL_OFFSETS.with(|offsets| {
            let mut offsets = offsets.borrow_mut();
            if !offsets.iter().any(|(at, _)| *at == layout.panel) {
                offsets.push((layout.panel, f64::from(offset.max(0))));
            }
        });
        return open_window_menu_scrolled(state, menu, output, &items);
    }
    Some((menu, layout))
}

fn open_window_menu_scrolled(
    state: &DesktopState,
    menu: WindowMenu,
    output: ShellOutput,
    items: &[WindowMenuItem],
) -> Option<(WindowMenu, WindowMenuLayout)> {
    let layout = match menu.at {
        Some(at) => hung_menu_layout(
            output,
            at,
            items,
            WINDOW_MENU_MIN_WIDTH,
            WINDOW_MENU_MAX_WIDTH,
        )?,
        None => {
            let button = displayed_window_buttons(state, menu.output)
                .into_iter()
                .find(|button| button.entry.stands_for(&menu.target))?;
            window_menu_layout_for_button(output, items, &button)?
        }
    };
    Some((menu, layout))
}

pub(super) fn tray_menu_state() -> Option<TrayMenu> {
    TRAY_MENU.with(|menu| menu.borrow().clone())
}

pub(super) fn set_tray_menu(menu: Option<TrayMenu>) {
    reset_tray_menu_presentation();
    reset_panel_scroll();
    TRAY_MENU.with(|open| *open.borrow_mut() = menu);
}

/// Returns the open tray menu and its output, closing if the icon is withdrawn, the program exits,
/// or the display/bar disappears; geometric bar overflow does not close an already-opened anchor.
pub(super) fn open_tray_menu(state: &DesktopState) -> Option<(usize, TrayMenuLayout)> {
    tray_menu_presentation(state, false)
}

pub(super) fn synchronize_tray_menu(state: &DesktopState) {
    let _ = tray_menu_presentation(state, true);
}

fn tray_menu_presentation(
    state: &DesktopState,
    synchronize: bool,
) -> Option<(usize, TrayMenuLayout)> {
    let Some(menu) = tray_menu_state() else {
        reset_tray_menu_presentation();
        return None;
    };
    let Some(output) = shell_outputs(state)
        .get(menu.output)
        .copied()
        .filter(|output| output.shows_bar())
    else {
        set_tray_menu(None);
        return None;
    };
    let items = tray_items();
    let Some(icon) = items.iter().find(|icon| icon.key == menu.key) else {
        set_tray_menu(None);
        return None;
    };
    let mut layout = tray_menu_layout(output, menu.anchor, &icon.entries, &menu.path)?;
    for (depth, panel) in layout.panels.iter().enumerate() {
        if let Some((_, offset)) = menu
            .offsets
            .iter()
            .find(|(path, _)| *path == menu.path[..depth.min(menu.path.len())])
        {
            PANEL_OFFSETS.with(|offsets| {
                let mut offsets = offsets.borrow_mut();
                if !offsets.iter().any(|(at, _)| *at == panel.panel) {
                    offsets.push((panel.panel, *offset));
                }
            });
        }
    }
    if !menu.offsets.is_empty() {
        layout = tray_menu_layout(output, menu.anchor, &icon.entries, &menu.path)?;
    }
    let layout = if synchronize {
        synchronize_tray_menu_layout(state, &menu, output, layout, &icon.entries)
    } else {
        hold_tray_menu_layout(state, &menu, output, layout, &icon.entries)
    };
    Some((menu.output, layout))
}

/// Resolves a press in an open tray menu: submenu rows open lists, action rows run and close the
/// menu, and padding, separators, or disabled rows keep it open.
pub(super) fn handle_tray_menu_press(
    state: &mut DesktopState,
    layout: &TrayMenuLayout,
) -> DesktopAction {
    let Some(menu) = tray_menu_state() else {
        return DesktopAction::None;
    };
    let Some((depth, row)) = layout.panels.iter().enumerate().find_map(|(depth, panel)| {
        panel
            .rows
            .iter()
            .find(|row| row.rectangle.contains(state.pointer))
            .map(|row| (depth, row))
    }) else {
        return DesktopAction::None;
    };
    if !row.enabled {
        return DesktopAction::None;
    }
    dispatch_tray_menu_press(
        state,
        TrayMenuPress {
            key: menu.key,
            output: menu.output,
            path: menu.path[..depth.min(menu.path.len())].to_vec(),
            id: row.id,
            label: row.label.clone(),
            checked_kind: row.checked.is_some(),
            opens: row.opens,
            rectangle: row.rectangle,
        },
    )
}

/// Opens a tray icon's menu on its bar output and notifies the program so lazy updates arrive on a
/// later frame, showing the previously described menu in the meantime.
pub(super) fn open_tray_menu_for(state: &mut DesktopState, output: usize, key: &str) {
    let Some((_, anchor, _)) = tray_item_boxes_on(state)
        .into_iter()
        .find(|(index, _, item)| *index == output && item.key == key)
    else {
        return;
    };
    open_tray_menu_at(state, output, key, anchor);
}

/// The same live publisher menu, deliberately opened from a retained overflow
/// row. Its authority is the item key, independent of bar visibility.
pub(super) fn open_tray_menu_at(state: &mut DesktopState, output: usize, key: &str, anchor: Rect) {
    if !tray_items().iter().any(|item| item.key == key) {
        return;
    }
    update_generation_state(state, |generation| {
        generation.menu_output = None;
        generation.window_menu = None;
    });
    tray::opening_menu(key, TRAY_MENU_ROOT);
    set_tray_menu(Some(TrayMenu {
        output,
        key: key.to_owned(),
        anchor,
        path: Vec::new(),
        offsets: Vec::new(),
    }));
}

/// Resolves a press in an open window menu: action rows run and close the menu, while padding or
/// separators keep it open.
pub(super) fn handle_window_menu_press(
    state: &mut DesktopState,
    layout: &WindowMenuLayout,
) -> DesktopAction {
    let Some(menu) = window_menu_state(state) else {
        return DesktopAction::None;
    };
    let Some(action) = layout
        .rows
        .iter()
        .find(|row| row.rectangle.contains(state.pointer))
        .map(|row| row.action)
    else {
        return DesktopAction::None;
    };
    update_generation_state(state, |generation| generation.window_menu = None);
    // Must precede window lookup so pinned apps with no open windows still run.
    if let WindowMenuAction::Application { index } = action {
        let Some(output) = shell_outputs(state).get(menu.output).copied() else {
            return DesktopAction::None;
        };
        let Some(program) = menu_target_program(state, &menu.target) else {
            return DesktopAction::None;
        };
        let Some(action) = held_window_menu_action(&menu, index) else {
            return DesktopAction::None;
        };
        return launch_program_action(&program, &action, output);
    }
    // Pinning and unpinning are likewise answered before looking for the
    // window every remaining entry is about.
    match action {
        WindowMenuAction::Pin => {
            if let Some(program) = menu_target_program(state, &menu.target) {
                pin_program(state, program);
            }
            return DesktopAction::None;
        }
        WindowMenuAction::Unpin => {
            if let Some(program) = menu_target_program(state, &menu.target) {
                unpin_program(state, &program);
            }
            return DesktopAction::None;
        }
        _ => {}
    }
    // Chip-wide menu actions query the live strip at press time rather than a list saved at menu
    // open, so windows opened or closed while the menu was up are handled accurately.
    if matches!(
        action,
        WindowMenuAction::RaiseAll
            | WindowMenuAction::MinimizeAll
            | WindowMenuAction::CloseAll
            | WindowMenuAction::StartAllAutomatically
    ) {
        let Some(entry) = chip_entry(state, &menu.target) else {
            return DesktopAction::None;
        };
        return match action {
            WindowMenuAction::RaiseAll => {
                // Raises windows in strip order so stacking matches the bar, then raises the chip's
                // active window last so focus lands where clicking the chip would go.
                for window in &entry.windows {
                    reach_window(state, *window);
                }
                if let Some(active) = entry.window() {
                    reach_window(state, active);
                }
                DesktopAction::None
            }
            WindowMenuAction::MinimizeAll => {
                for window in &entry.windows {
                    minimize_window(state, *window);
                }
                DesktopAction::None
            }
            WindowMenuAction::StartAllAutomatically => {
                toggle_startup_windows(state, &entry.windows)
            }
            _ => close_chip_windows(state, &entry),
        };
    }
    let BarTarget::Window(target) = menu.target else {
        return DesktopAction::None;
    };
    match action {
        // Raise first because clients cannot self-raise when opening UI from a menu action.
        WindowMenuAction::Client { tag } => {
            reach_window(state, target);
            DesktopAction::RequestWindow {
                window: target,
                request: WindowRequest::ActivateMenuEntry { tag },
            }
        }
        WindowMenuAction::Close => DesktopAction::RequestWindow {
            window: target,
            request: WindowRequest::Close,
        },
        WindowMenuAction::CameraSmaller => resize_camera_inset(state, false),
        WindowMenuAction::CameraLarger => resize_camera_inset(state, true),
        WindowMenuAction::Minimize => {
            minimize_window(state, target);
            DesktopAction::None
        }
        WindowMenuAction::Restore => {
            reach_window(state, target);
            DesktopAction::None
        }
        WindowMenuAction::MoveDesktop { desktop } => {
            move_window_to_desktop(state, target, desktop);
            DesktopAction::None
        }
        WindowMenuAction::WindowRule => toggle_window_rule(state, target),
        WindowMenuAction::StartAutomatically => toggle_startup_window(state, target),
        WindowMenuAction::SetTabbed { enabled } => {
            if enabled {
                if let Some(host) = tab_host_for(state, target) {
                    join_tab_group(state, target, host);
                }
            } else {
                leave_tab_group(state, target);
            }
            DesktopAction::None
        }
        WindowMenuAction::SetScratchpad { enabled } => {
            if enabled {
                send_to_scratchpad(state, target);
            } else {
                take_out_of_scratchpad(state, target);
            }
            DesktopAction::None
        }
        WindowMenuAction::SetKeepAbove { enabled } => {
            set_window_keep_above(state, target, enabled);
            DesktopAction::None
        }
        WindowMenuAction::SetAllDesktops { enabled } => {
            set_window_all_desktops(state, target, enabled);
            DesktopAction::None
        }
        WindowMenuAction::SetFloating { enabled } => {
            set_window_floating(state, target, enabled);
            DesktopAction::None
        }
        // Filling the screen with a window that is currently put away means
        // bringing it back first: a window nobody can see cannot be the one
        // the screen is filled with.
        WindowMenuAction::Maximize => {
            reach_window(state, target);
            maximize_window(state, target);
            DesktopAction::None
        }
        WindowMenuAction::Unmaximize => {
            reach_window(state, target);
            unmaximize_window(state, target);
            DesktopAction::None
        }
        WindowMenuAction::Fullscreen => {
            reach_window(state, target);
            fullscreen_window(state, target);
            DesktopAction::None
        }
        WindowMenuAction::Unfullscreen => {
            reach_window(state, target);
            unfullscreen_window(state, target);
            DesktopAction::None
        }
        WindowMenuAction::Application { .. }
        | WindowMenuAction::Pin
        | WindowMenuAction::Unpin
        | WindowMenuAction::RaiseAll
        | WindowMenuAction::MinimizeAll
        | WindowMenuAction::CloseAll
        | WindowMenuAction::StartAllAutomatically => DesktopAction::None,
    }
}

/// Queues closes (one DesktopAction per broker round trip), snapshotted at press time so new
/// save/discard prompts are not closed.
pub(super) fn close_chip_windows(state: &mut DesktopState, entry: &BarEntry) -> DesktopAction {
    update_generation_state(state, |generation| {
        for window in &entry.windows {
            if generation.closing.len() >= MAX_CHIP_CLOSE_WINDOWS
                || generation.closing.contains(window)
            {
                continue;
            }
            generation.closing.push_back(*window);
        }
    });
    drive_chip_close(state, DesktopAction::None)
}

/// Dispatches the next queued 'Close all' request when no broker action is pending (dropping
/// vanished windows) and requests a near wake so progress never stalls without input.
pub(super) fn drive_chip_close(state: &mut DesktopState, action: DesktopAction) -> DesktopAction {
    if !matches!(action, DesktopAction::None) {
        return action;
    }
    let mut queued = generation_state(state).closing.clone();
    if queued.is_empty() {
        return DesktopAction::None;
    }
    let next = loop {
        match queued.pop_front() {
            Some(window) if state.windows.iter().any(|candidate| candidate.id == window) => {
                break Some(window);
            }
            Some(_) => {}
            None => break None,
        }
    };
    update_generation_state(state, |generation| generation.closing = queued);
    next.map_or(DesktopAction::None, |window| DesktopAction::RequestWindow {
        window,
        request: WindowRequest::Close,
    })
}

pub(super) fn menu_target_program(
    state: &DesktopState,
    target: &BarTarget,
) -> Option<PinnedProgram> {
    match target {
        BarTarget::Window(window) => state
            .windows
            .iter()
            .find(|candidate| candidate.id == *window)
            .and_then(window_program),
        BarTarget::Pinned(program) => Some(program.clone()),
    }
}

/// The calendar's opening state for one output: the month the bar clock reads.
/// A session that has not received its first tick has no month to open on, and
/// neither has one whose reading falls outside the range the panel shows.
pub(super) fn open_calendar(state: &DesktopState, output: usize) -> Option<Calendar> {
    let time = generation_state(state).clock?;
    is_calendar_month(time.year, time.month).then_some(Calendar {
        identity: SurfaceIdentity::new(),
        output,
        year: time.year,
        month: time.month,
    })
}

/// The output whose clock box the pointer is over, among the bars whose clock
/// has room to open a calendar. A clock that cannot show one is a readout
/// alone: it neither lights under the pointer nor answers a press.
pub(super) fn clock_box_at(state: &DesktopState) -> Option<usize> {
    let (index, output) = bar_at_pointer(state)?;
    (bar_status(output)
        .clock
        .is_some_and(|clock| clock.contains(state.pointer))
        && calendar_layout(output).is_some())
    .then_some(index)
}

/// Resolves one pointer press inside the open calendar. The month steps at the
/// two arrows; every other press lands on the view, which answers nothing.
pub(super) fn handle_calendar_press(state: &mut DesktopState) -> DesktopAction {
    let (Some(calendar), Some((_, output))) = (calendar_state(state), calendar_output(state))
    else {
        return DesktopAction::None;
    };
    let Some(layout) = calendar_layout(output) else {
        return DesktopAction::None;
    };
    if layout.settings.contains(state.pointer) {
        open_time_settings(state, calendar.output, true);
        return DesktopAction::None;
    }
    for (box_rectangle, forward) in [(layout.previous, false), (layout.next, true)] {
        if box_rectangle.contains(state.pointer) {
            update_generation_state(state, |g| g.calendar_focus = u8::from(forward));
            if let Some((year, month)) = stepped_month(calendar.year, calendar.month, forward) {
                update_generation_state(state, |generation| {
                    generation.calendar_follows_today = false;
                    generation.calendar = Some(Calendar {
                        year,
                        month,
                        ..calendar
                    });
                });
            }
            return DesktopAction::None;
        }
    }
    DesktopAction::None
}

pub(crate) use seeddesk_locale::formatting::english_month_name as month_name;

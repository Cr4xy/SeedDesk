use super::*;

/// Provider work is parallel but bounded: one noisy or stalled application
/// cannot fill either the desktop action batch or the provider's socket.
const MAX_OUTSTANDING_INVENTORY_QUERIES: usize = 8;
pub(super) const UI_INVENTORY_TIMEOUT_MICROS: u64 = 2_000_000;
/// A shell inventory is derived from the same scene primitives and point hit
/// tests the desktop already uses. A pathological scene is stopped here and
/// explicitly declared incomplete.
const MAX_SHELL_INVENTORY_PROBES: usize = 4096;

/// The order a probe point is visited in: lower first.
type ProbePriority = (i32, std::cmp::Reverse<i64>);
type InventoryCandidates = BTreeMap<(i64, i64), ProbePriority>;
type ProbeQueue = std::iter::Take<std::vec::IntoIter<((i64, i64), ProbePriority)>>;

/// Zero-allocation hash index over `WidgetInventoryNode` identities already
/// inserted into an inventory, matching the exact identity tuple
/// `(parent, label, role, sources, region, control_id, unidentified_interactive)`
/// without serializing every visited node to JSON on each probe.
#[derive(Default)]
pub(super) struct InventoryIndex {
    buckets: HashMap<u64, Vec<(usize, Option<bool>)>>,
}

impl InventoryIndex {
    fn hash_node(
        parent: Option<usize>,
        node: &WidgetNode,
        control_id: Option<&str>,
        unidentified_interactive: Option<bool>,
    ) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |bytes: &[u8]| {
            for &byte in bytes {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        match parent {
            Some(index) => {
                feed(&[1]);
                feed(&(index as u64).to_le_bytes());
            }
            None => feed(&[0]),
        }
        feed(&(node.label.len() as u64).to_le_bytes());
        feed(node.label.as_bytes());
        feed(&(node.role.len() as u64).to_le_bytes());
        feed(node.role.as_bytes());
        feed(&(node.sources.len() as u64).to_le_bytes());
        for source in &node.sources {
            feed(&(source.build_id.len() as u64).to_le_bytes());
            feed(source.build_id.as_bytes());
            feed(&(source.file.len() as u64).to_le_bytes());
            feed(source.file.as_bytes());
            feed(&source.line.to_le_bytes());
            feed(&source.column.to_le_bytes());
            let purpose = match source.purpose {
                WidgetSourcePurpose::Definition => 0u8,
                WidgetSourcePurpose::Draw => 1u8,
                WidgetSourcePurpose::HitTest => 2u8,
                WidgetSourcePurpose::Action => 3u8,
            };
            feed(&[purpose]);
        }
        feed(&(node.region.spans.len() as u64).to_le_bytes());
        for span in &node.region.spans {
            feed(&span.rectangle.x.to_le_bytes());
            feed(&span.rectangle.y.to_le_bytes());
            feed(&span.rectangle.width.to_le_bytes());
            feed(&span.rectangle.height.to_le_bytes());
            feed(&[span.coverage]);
        }
        match control_id {
            Some(id) => {
                feed(&[1]);
                feed(&(id.len() as u64).to_le_bytes());
                feed(id.as_bytes());
            }
            None => feed(&[0]),
        }
        match unidentified_interactive {
            Some(true) => feed(&[2]),
            Some(false) => feed(&[1]),
            None => feed(&[0]),
        }
        hash
    }

    fn find(
        &self,
        hash: u64,
        parent: Option<usize>,
        node: &WidgetNode,
        control_id: Option<&str>,
        unidentified_interactive: Option<bool>,
        inventory: &[WidgetInventoryNode],
    ) -> Option<usize> {
        let bucket = self.buckets.get(&hash)?;
        bucket.iter().find_map(|&(index, stored_interactive)| {
            let existing = &inventory[index];
            (existing.parent == parent
                && stored_interactive == unidentified_interactive
                && existing.label == node.label
                && existing.role == node.role
                && existing.control_id.as_deref() == control_id
                && existing.sources == node.sources
                && existing.region == node.region)
                .then_some(index)
        })
    }

    fn insert(&mut self, hash: u64, index: usize, unidentified_interactive: Option<bool>) {
        self.buckets
            .entry(hash)
            .or_default()
            .push((index, unidentified_interactive));
    }
}

/// Emits one probe point per nonempty region-membership equivalence class inside
/// `panel`. Because `pointer_widget_context` inside a closed rectangular layout
/// depends only on which rectangles in `regions` contain the probe point, every
/// distinct combination of overlapping/nested boxes is probed once instead of
/// expanding into a Cartesian grid over unrelated cuts.
fn partition_panel_points(panel: Rect, regions: &[Rect]) -> Vec<(i64, i64)> {
    let unit = i64::from(SCENE_UNITS_PER_PIXEL);
    let left = i64::from(panel.x);
    let top = i64::from(panel.y);
    let right = left + i64::from(panel.width);
    let bottom = top + i64::from(panel.height);
    if right <= left || bottom <= top {
        return Vec::new();
    }
    // Keep only rectangles that strictly subdivide `panel`; disjoint rectangles
    // are always false inside `panel` and rectangles covering all of `panel`
    // are always true, so neither distinguishes two points inside `panel`.
    let mut active = Vec::new();
    for rectangle in regions {
        let x0 = i64::from(rectangle.x).clamp(left, right);
        let x1 = (i64::from(rectangle.x) + i64::from(rectangle.width)).clamp(left, right);
        let y0 = i64::from(rectangle.y).clamp(top, bottom);
        let y1 = (i64::from(rectangle.y) + i64::from(rectangle.height)).clamp(top, bottom);
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        if x0 == left && x1 == right && y0 == top && y1 == bottom {
            continue;
        }
        active.push((x0, y0, x1, y1));
    }
    active.sort_unstable();
    active.dedup();
    if active.is_empty() {
        return vec![((left + right) * unit / 2, (top + bottom) * unit / 2)];
    }

    let mut xs = Vec::with_capacity(active.len() * 2 + 2);
    let mut ys = Vec::with_capacity(active.len() * 2 + 2);
    xs.push(left);
    xs.push(right);
    ys.push(top);
    ys.push(bottom);
    for &(x0, y0, x1, y1) in &active {
        xs.push(x0);
        xs.push(x1);
        ys.push(y0);
        ys.push(y1);
    }
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();

    // Sweep along the axis with more cuts so the inner active set is smallest
    // (e.g. X for horizontal bars, Y for vertical menus/lists).
    let sweep_x = xs.len() >= ys.len();
    let outer_cuts = if sweep_x { &xs } else { &ys };
    let (inner_min, inner_max) = if sweep_x {
        (top, bottom)
    } else {
        (left, right)
    };

    let mut points = Vec::new();
    let mut outer_active = Vec::new();
    let mut inner_cuts = Vec::new();

    if active.len() <= 64 {
        let mut seen = std::collections::HashSet::<u64>::new();
        for outer in outer_cuts.windows(2) {
            let (o0, o1) = (outer[0], outer[1]);
            outer_active.clear();
            inner_cuts.clear();
            inner_cuts.push(inner_min);
            inner_cuts.push(inner_max);
            for (index, &(x0, y0, x1, y1)) in active.iter().enumerate() {
                let (ao0, ao1, ai0, ai1) = if sweep_x {
                    (x0, x1, y0, y1)
                } else {
                    (y0, y1, x0, x1)
                };
                if ao0 <= o0 && ao1 >= o1 {
                    outer_active.push((index, ai0, ai1));
                    inner_cuts.push(ai0);
                    inner_cuts.push(ai1);
                }
            }
            inner_cuts.sort_unstable();
            inner_cuts.dedup();
            for inner in inner_cuts.windows(2) {
                let (i0, i1) = (inner[0], inner[1]);
                let mut mask = 0u64;
                for &(index, ai0, ai1) in &outer_active {
                    if ai0 <= i0 && ai1 >= i1 {
                        mask |= 1u64 << index;
                    }
                }
                if seen.insert(mask) {
                    let point = if sweep_x {
                        ((o0 + o1) * unit / 2, (i0 + i1) * unit / 2)
                    } else {
                        ((i0 + i1) * unit / 2, (o0 + o1) * unit / 2)
                    };
                    points.push(point);
                    if points.len() > MAX_SHELL_INVENTORY_PROBES {
                        return points;
                    }
                }
            }
        }
    } else {
        let words = active.len().div_ceil(64);
        let mut seen = std::collections::HashSet::<Vec<u64>>::new();
        for outer in outer_cuts.windows(2) {
            let (o0, o1) = (outer[0], outer[1]);
            outer_active.clear();
            inner_cuts.clear();
            inner_cuts.push(inner_min);
            inner_cuts.push(inner_max);
            for (index, &(x0, y0, x1, y1)) in active.iter().enumerate() {
                let (ao0, ao1, ai0, ai1) = if sweep_x {
                    (x0, x1, y0, y1)
                } else {
                    (y0, y1, x0, x1)
                };
                if ao0 <= o0 && ao1 >= o1 {
                    outer_active.push((index, ai0, ai1));
                    inner_cuts.push(ai0);
                    inner_cuts.push(ai1);
                }
            }
            inner_cuts.sort_unstable();
            inner_cuts.dedup();
            for inner in inner_cuts.windows(2) {
                let (i0, i1) = (inner[0], inner[1]);
                let mut mask = vec![0u64; words];
                for &(index, ai0, ai1) in &outer_active {
                    if ai0 <= i0 && ai1 >= i1 {
                        mask[index / 64] |= 1u64 << (index % 64);
                    }
                }
                if seen.insert(mask) {
                    let point = if sweep_x {
                        ((o0 + o1) * unit / 2, (i0 + i1) * unit / 2)
                    } else {
                        ((i0 + i1) * unit / 2, (o0 + o1) * unit / 2)
                    };
                    points.push(point);
                    if points.len() > MAX_SHELL_INVENTORY_PROBES {
                        return points;
                    }
                }
            }
        }
    }
    points
}

fn panel_fits_an_output(state: &DesktopState, panel: Rect) -> bool {
    state.outputs.iter().any(|output| {
        i64::from(panel.x) >= i64::from(output.x)
            && i64::from(panel.y) >= i64::from(output.y)
            && i64::from(panel.x) + i64::from(panel.width)
                <= i64::from(output.x) + i64::from(output.width)
            && i64::from(panel.y) + i64::from(panel.height)
                <= i64::from(output.y) + i64::from(output.height)
    })
}

fn replace_panel_candidates(panel: Rect, regions: &[Rect], candidates: &mut InventoryCandidates) {
    let unit = i64::from(SCENE_UNITS_PER_PIXEL);
    let min_x = i64::from(panel.x) * unit;
    let max_x = (i64::from(panel.x) + i64::from(panel.width)) * unit;
    let min_y = i64::from(panel.y) * unit;
    let max_y = (i64::from(panel.y) + i64::from(panel.height)) * unit;
    candidates.retain(|&(x, y), _| x < min_x || x >= max_x || y < min_y || y >= max_y);
    for point in partition_panel_points(panel, regions) {
        candidates.insert(point, (-1, std::cmp::Reverse(0)));
    }
}

/// A point in every nonempty cell covers every rectangular membership test
/// of a closed layout region, including overlaps and the surrounding gaps.
/// These are probes of the real provider, never manufactured semantic nodes.
fn inventory_region_points(bounds: &[Rect], regions: &[Rect]) -> Vec<(i64, i64)> {
    let mut points = BTreeSet::new();
    for output in bounds {
        let left = i64::from(output.x);
        let top = i64::from(output.y);
        let right = left + i64::from(output.width);
        let bottom = top + i64::from(output.height);
        let mut xs = BTreeSet::from([left, right]);
        let mut ys = BTreeSet::from([top, bottom]);
        for rectangle in regions {
            let x = i64::from(rectangle.x);
            let y = i64::from(rectangle.y);
            xs.extend([
                x.clamp(left, right),
                (x + i64::from(rectangle.width)).clamp(left, right),
            ]);
            ys.extend([
                y.clamp(top, bottom),
                (y + i64::from(rectangle.height)).clamp(top, bottom),
            ]);
        }
        let xs = xs.into_iter().collect::<Vec<_>>();
        let ys = ys.into_iter().collect::<Vec<_>>();
        for x in xs.windows(2) {
            for y in ys.windows(2) {
                points.insert((
                    (x[0] + x[1]) * i64::from(SCENE_UNITS_PER_PIXEL) / 2,
                    (y[0] + y[1]) * i64::from(SCENE_UNITS_PER_PIXEL) / 2,
                ));
                if points.len() > MAX_SHELL_INVENTORY_PROBES {
                    return points.into_iter().collect();
                }
            }
        }
    }
    points.into_iter().collect()
}

/// Replace only the interior of a closed hit-test panel. Unrelated paint
/// retains its original sampling cost, and invalid layouts remain incomplete.
fn partition_inventory_panel(
    state: &DesktopState,
    panel: Rect,
    regions: &[Rect],
    candidates: &mut InventoryCandidates,
) -> bool {
    let complete = !state.outputs.is_empty()
        && std::iter::once(&panel)
            .chain(regions)
            .all(|rectangle| rectangle.width > 0 && rectangle.height > 0)
        && panel_fits_an_output(state, panel);
    if complete {
        replace_panel_candidates(panel, regions, candidates);
    }
    complete
}

/// Partition a base desktop surface (bar, title bar, or desktop icon tile) when
/// it lies wholly within an output; straddling or offscreen surfaces fall back
/// to raw paint candidates without falsely marking the inventory incomplete.
fn try_partition_inventory_surface(
    state: &DesktopState,
    panel: Rect,
    regions: &[Rect],
    candidates: &mut InventoryCandidates,
) -> bool {
    if state.outputs.is_empty()
        || panel.width <= 0
        || panel.height <= 0
        || !panel_fits_an_output(state, panel)
    {
        return false;
    }
    let valid_regions = regions
        .iter()
        .copied()
        .filter(|rectangle| rectangle.width > 0 && rectangle.height > 0)
        .collect::<Vec<_>>();
    replace_panel_candidates(panel, &valid_regions, candidates);
    true
}

/// Whether any full-output modal or curtain surface precedes ordinary shell
/// bars, title bars, and desktop icons in `shell_widget_inspection`.
fn fullscreen_curtain_active(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    generation.locked()
        || display_confirmation_visible(state)
        || generation.authentication.is_some()
        || matches!(generation.shutdown, Some(ShutdownState::Confirmation(_)))
        || generation.portal_picker.is_some()
        || generation.portal_wallpaper.is_some()
        || any_consent_pending(state)
        || shortcut_prompt_layout(state).is_some()
        || color_inventory_regions(state).is_some()
        || (generation.portal_print.is_some() && print_pointer_region(state).is_none())
}

/// Bounding rectangles of every non-curtain shell surface that precedes the
/// bar / title-bar / desktop-grid layer in `shell_widget_inspection`.
fn higher_surfaces_above_bars(state: &DesktopState, sharing: &[WidgetInventoryNode]) -> Vec<Rect> {
    let generation = generation_state(state);
    let mut surfaces = Vec::new();
    if let Some(map) = current_dwell_controller(state) {
        surfaces.push(map.panel);
    }
    if let Some((panel, _)) = color_panel_inventory_regions(state) {
        surfaces.push(panel);
    }
    if let Some(row) = capture_indicator(state) {
        surfaces.push(row.rectangle);
    }
    if camera_awareness_overlay_visible(state) {
        let camera = camera_awareness_layout(state);
        if let Some(panel) = camera.panel {
            surfaces.push(panel.panel);
        }
        surfaces.extend(camera.indicators.into_iter().map(|row| row.rectangle));
    }
    if portal_indicators_active() {
        surfaces.extend(
            portal_indicator_rows(state)
                .into_iter()
                .map(|row| row.rectangle),
        );
    }
    for stop in sharing {
        if let Some(bounds) = widget_region_bounds(&stop.region) {
            let unit = SCENE_UNITS_PER_PIXEL;
            let left = bounds.x.div_euclid(unit);
            let top = bounds.y.div_euclid(unit);
            let right = (bounds.x + bounds.width + unit - 1).div_euclid(unit);
            let bottom = (bounds.y + bounds.height + unit - 1).div_euclid(unit);
            if right > left && bottom > top {
                surfaces.push(Rect {
                    x: left,
                    y: top,
                    width: right - left,
                    height: bottom - top,
                });
            }
        }
    }
    if let Some(print_rect) = print_pointer_region(state) {
        surfaces.push(print_rect);
    }
    surfaces.extend(
        onscreen_keyboard_inventory_bands(state)
            .into_iter()
            .map(|(band, _)| band),
    );
    if let Some(ShutdownState::Running(transaction)) = generation.shutdown.as_ref() {
        let index = shutdown_output_index(state, transaction.output);
        if let Some(layout) = state
            .outputs
            .get(index)
            .and_then(|output| shutdown_progress_layout(*output, transaction.stage))
        {
            surfaces.push(layout.panel);
        }
    }
    if let Some(panel) = switcher_panel(state) {
        surfaces.push(panel);
    }
    if let Some((_, layout)) = open_bar_menu(state) {
        surfaces.push(layout.panel);
    }
    if let Some((_, layout)) = open_desktop_menu(state) {
        surfaces.push(layout.panel);
    }
    if let Some((_, layout)) = open_status_menu(state) {
        surfaces.push(layout.panel);
    }
    if let Some((_, layout)) = open_window_menu(state) {
        surfaces.push(layout.panel);
    }
    if let Some((_, layout)) = open_tray_menu(state) {
        surfaces.extend(layout.panels.into_iter().map(|panel| panel.panel));
    }
    if let Some((_, layout)) = open_window_list(state) {
        surfaces.push(layout.panel);
    }
    if let Some((_, output)) = open_menu_output(state) {
        surfaces.push(menu_panel_rect(output));
    }
    if let Some((_, layout)) = open_tray_overflow(state) {
        surfaces.push(layout.panel);
    }
    if let Some((_, layout)) = open_warning_window(state) {
        surfaces.push(layout.panel);
    }
    if let Some((_, output)) = settings_output(state) {
        if let Some(layout) = settings_layout(output) {
            surfaces.push(layout.panel);
        }
    }
    if let Some((_, panel, _)) = time_settings_layout(state) {
        surfaces.push(panel);
    }
    if let Some((_, output)) = calendar_output(state) {
        if let Some(layout) = calendar_layout(output) {
            surfaces.push(layout.panel);
        }
    }
    if let Some(layout) = open_notification_detail(state) {
        surfaces.push(layout.panel);
    }
    if let Some(layout) = notification_center_layout(state) {
        surfaces.push(layout.panel);
    }
    surfaces.extend(
        notification_popup_layouts(state)
            .into_iter()
            .map(|popup| popup.card.panel),
    );
    surfaces.extend(
        window_recovery_cards(state)
            .into_iter()
            .map(|card| card.panel),
    );
    surfaces
}

fn all_bar_rects(outputs: &[ShellOutput]) -> Vec<Rect> {
    outputs
        .iter()
        .copied()
        .filter(|output| output.bar)
        .map(bar_rect)
        .collect()
}

/// Partition each visible menu bar whose rectangle is not overlapped by any
/// higher shell surface, matching every branch of `shell_widget_inspection`'s
/// bar hit-test path.
fn partition_bar_inventories(
    state: &DesktopState,
    outputs: &[ShellOutput],
    all_bars: &[Rect],
    higher_surfaces: &[Rect],
    candidates: &mut InventoryCandidates,
) {
    let built_in_tray = built_in_tray_items();
    let overflow_button = tray_overflow_button(state);
    let tray_boxes = tray_item_boxes_on(state);
    for (index, &output) in outputs.iter().enumerate() {
        if !output.shows_bar() {
            continue;
        }
        let bar = bar_rect(output);
        if higher_surfaces
            .iter()
            .any(|surface| overlaps(bar, *surface))
        {
            continue;
        }
        let mut regions = Vec::with_capacity(32);
        regions.extend_from_slice(&state.outputs);
        regions.extend_from_slice(all_bars);
        regions.push(menu_button_rect(output));
        regions.extend(
            virtual_desktop_buttons(output, output.desktops)
                .into_iter()
                .map(|(_, rectangle)| rectangle),
        );
        if let Some(view) = displayed_bar_projection(state, index) {
            if let Some((track, _)) = view.scrollbar {
                let reach = if output.edge.is_side() {
                    Rect {
                        x: track.x - 2,
                        width: 7,
                        ..track
                    }
                } else {
                    Rect {
                        y: track.y - 2,
                        height: 7,
                        ..track
                    }
                };
                regions.push(reach);
            }
            regions.extend(view.buttons.into_iter().map(|button| button.hitbox()));
        }
        let status = bar_status(output);
        if let Some(clock) = status.clock {
            regions.push(clock);
        }
        if let Some(area) = status.status {
            match area {
                StatusArea::Overflow(rectangle) => regions.push(rectangle),
                StatusArea::Group(group) => {
                    regions.push(group);
                    regions.extend(
                        status_button_rects(output.edge, group, output.status)
                            .into_iter()
                            .map(|(_, rectangle)| rectangle),
                    );
                }
            }
        }
        if let Some(tray) = status.tray {
            regions.push(tray);
            for item_index in 0..built_in_tray.len() {
                regions.push(tray_item_rect(output.edge, tray, item_index));
            }
            if let Some((owner, rectangle)) = overflow_button {
                if owner == index {
                    regions.push(rectangle);
                }
            }
            for &(owner, rectangle, _) in &tray_boxes {
                if owner == index {
                    regions.push(rectangle);
                }
            }
        }
        if let Some(frame_rate) = status.frame_rate {
            regions.push(frame_rate);
        }
        try_partition_inventory_surface(state, bar, &regions, candidates);
    }
}

/// Classify mapped, shown windows' server-side title bars into eligible
/// (partitionable) vs blocked (cannot be partitioned because they straddle
/// outputs or overlap a higher surface or blocked higher title bar).
fn classify_title_bar_inventories(
    state: &DesktopState,
    all_bars: &[Rect],
    higher_surfaces: &[Rect],
    rename_rects: &[Rect],
    placeholder_rects: &[Rect],
) -> (Vec<bool>, Vec<Rect>) {
    let mut blocked_title_bars: Vec<Rect> = Vec::new();
    let mut eligible = vec![false; state.windows.len()];
    for (index, window) in state.windows.iter().enumerate().rev() {
        if !(window.mapped && window.presentation.shown) {
            continue;
        }
        let Some(bar) = window_title_bar(window) else {
            continue;
        };
        let blocked = bar.width <= 0
            || bar.height <= 0
            || !panel_fits_an_output(state, bar)
            || higher_surfaces.iter().any(|r| overlaps(bar, *r))
            || all_bars.iter().any(|r| overlaps(bar, *r))
            || rename_rects.iter().any(|r| overlaps(bar, *r))
            || placeholder_rects.iter().any(|r| overlaps(bar, *r))
            || blocked_title_bars.iter().any(|r| overlaps(bar, *r));
        if blocked {
            blocked_title_bars.push(bar);
        } else {
            eligible[index] = true;
        }
    }
    (eligible, blocked_title_bars)
}

/// Partition each eligible server-side title bar in back-to-front stacking
/// order, including higher window bodies and resize bands so clipped spans and
/// corner resize rims retain exact point-provider semantics.
fn partition_title_bar_inventories(
    state: &DesktopState,
    all_bars: &[Rect],
    eligible: &[bool],
    candidates: &mut InventoryCandidates,
) {
    for (index, window) in state.windows.iter().enumerate() {
        if !eligible[index] {
            continue;
        }
        let Some(bar) = window_title_bar(window) else {
            continue;
        };
        let mut regions = Vec::with_capacity(16);
        regions.extend_from_slice(&state.outputs);
        regions.extend_from_slice(all_bars);
        let controls = title_controls(bar);
        regions.extend(controls.iter().map(|(_, rectangle)| *rectangle));
        regions.extend(
            tab_rects(state, window)
                .into_iter()
                .map(|(_, rectangle)| rectangle),
        );
        if let Some(label) = title_bar_label(bar, &controls) {
            regions.push(label);
        }
        let push_resize_regions = |regions: &mut Vec<Rect>,
                                   w: &DesktopWindow,
                                   include_outer: bool| {
            if w.presentation.maximized || w.presentation.fullscreen || is_camera_inset(state, w.id)
            {
                return;
            }
            let r = w.rectangle;
            if include_outer {
                let band = Rect {
                    x: r.x - RESIZE_BAND_OUTSIDE,
                    y: r.y - RESIZE_BAND_OUTSIDE,
                    width: r.width + 2 * RESIZE_BAND_OUTSIDE,
                    height: r.height + 2 * RESIZE_BAND_OUTSIDE,
                };
                if overlaps(bar, band) {
                    regions.push(band);
                }
            }
            let inner = Rect {
                x: r.x + RESIZE_BAND_INSIDE,
                y: r.y + RESIZE_BAND_INSIDE,
                width: r.width - 2 * RESIZE_BAND_INSIDE,
                height: r.height - 2 * RESIZE_BAND_INSIDE,
            };
            if inner.width > 0 && inner.height > 0 && overlaps(bar, inner) {
                regions.push(inner);
            }
        };
        push_resize_regions(&mut regions, window, false);
        for above in state
            .windows
            .iter()
            .skip(index + 1)
            .filter(|w| w.mapped && w.presentation.shown)
        {
            if overlaps(bar, above.rectangle) {
                regions.push(above.rectangle);
            }
            push_resize_regions(&mut regions, above, true);
        }
        try_partition_inventory_surface(state, bar, &regions, candidates);
    }
}

/// Partition unoccluded desktop icon tiles so icon artwork and filename glyph
/// fragments inside each tile collapse to one probe (or one per uncovered/covered
/// split when a window edge partially overlaps the tile).
fn partition_desktop_tile_inventories(
    state: &DesktopState,
    all_bars: &[Rect],
    higher_surfaces: &[Rect],
    rename_rects: &[Rect],
    placeholder_rects: &[Rect],
    title_bars: &[Rect],
    candidates: &mut InventoryCandidates,
) -> Vec<Rect> {
    let Some((_, output)) = desktop_output(state) else {
        return Vec::new();
    };
    let (entries, total) = desktop_listing();
    let tiles = desktop_grid(output, &entries, total);
    let mut tile_rects = Vec::with_capacity(tiles.len());
    for tile in tiles {
        let rect = tile.rectangle;
        tile_rects.push(rect);
        if higher_surfaces.iter().any(|r| overlaps(rect, *r))
            || all_bars.iter().any(|r| overlaps(rect, *r))
            || rename_rects.iter().any(|r| overlaps(rect, *r))
            || placeholder_rects.iter().any(|r| overlaps(rect, *r))
            || title_bars.iter().any(|r| overlaps(rect, *r))
        {
            continue;
        }
        let mut regions = Vec::with_capacity(state.outputs.len() + all_bars.len() + 4);
        regions.extend_from_slice(&state.outputs);
        regions.extend_from_slice(all_bars);
        for window in state
            .windows
            .iter()
            .filter(|w| w.mapped && w.presentation.shown && overlaps(rect, w.rectangle))
        {
            regions.push(window.rectangle);
        }
        try_partition_inventory_surface(state, rect, &regions, candidates);
    }
    tile_rects
}

fn popup_menu_inventory_panel(
    state: &DesktopState,
    panel: Rect,
    has_scrollbar: bool,
    rows: impl Iterator<Item = Rect>,
) -> (Rect, Vec<Rect>) {
    let mut regions = state.outputs.clone();
    if has_scrollbar && panel.width > PANEL_SCROLL_GUTTER {
        regions.push(Rect {
            x: panel.right() - PANEL_SCROLL_GUTTER,
            width: PANEL_SCROLL_GUTTER,
            ..panel
        });
    }
    regions.extend(rows);
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    (panel, regions)
}

fn switcher_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if any_modal_active(state, &generation) {
        return None;
    }
    let switcher = generation.switcher.as_ref()?;
    let view = switcher_view(state, switcher)?;
    let layout = switcher_layout(view.shell, view.slots.len(), view.index, view.first)?;
    let camera = camera_awareness_layout(state);
    if current_dwell_controller(state).is_some_and(|map| overlaps(layout.panel, map.panel))
        || capture_indicator(state).is_some_and(|row| overlaps(layout.panel, row.rectangle))
        || camera
            .panel
            .as_ref()
            .is_some_and(|p| overlaps(layout.panel, p.panel))
        || camera
            .indicators
            .iter()
            .any(|row| overlaps(layout.panel, row.rectangle))
        || portal_indicator_rows(state)
            .iter()
            .any(|row| overlaps(layout.panel, row.rectangle))
    {
        return None;
    }
    let mut regions = state.outputs.clone();
    regions.extend(layout.rows.into_iter().map(|row| row.row));
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    Some((layout.panel, regions))
}

fn bar_desktop_status_menu_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if any_modal_active(state, &generation) || switcher_state(state).is_some() {
        return None;
    }
    let (panel, has_scrollbar, rows): (Rect, bool, Vec<Rect>) =
        if let Some((_, layout)) = open_bar_menu(state) {
            (
                layout.panel,
                layout.viewport.scrollbar.is_some(),
                layout.rows.into_iter().map(|row| row.rectangle).collect(),
            )
        } else if let Some((_, layout)) = open_desktop_menu(state) {
            (
                layout.panel,
                layout.viewport.scrollbar.is_some(),
                layout.rows.into_iter().map(|row| row.rectangle).collect(),
            )
        } else if let Some((_, layout)) = open_status_menu(state) {
            (
                layout.panel,
                layout.viewport.scrollbar.is_some(),
                layout.rows.into_iter().map(|row| row.rectangle).collect(),
            )
        } else {
            return None;
        };
    let camera = camera_awareness_layout(state);
    if current_dwell_controller(state).is_some_and(|map| overlaps(panel, map.panel))
        || capture_indicator(state).is_some_and(|row| overlaps(panel, row.rectangle))
        || camera
            .panel
            .as_ref()
            .is_some_and(|p| overlaps(panel, p.panel))
        || camera
            .indicators
            .iter()
            .any(|row| overlaps(panel, row.rectangle))
        || portal_indicator_rows(state)
            .iter()
            .any(|row| overlaps(panel, row.rectangle))
    {
        return None;
    }
    Some(popup_menu_inventory_panel(
        state,
        panel,
        has_scrollbar,
        rows.into_iter(),
    ))
}

fn window_list_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if any_modal_active(state, &generation)
        || switcher_state(state).is_some()
        || bar_or_desktop_menu_open(state)
        || open_status_menu(state).is_some()
        || open_window_menu(state).is_some()
        || open_tray_menu(state).is_some()
    {
        return None;
    }
    let (_, layout) = open_window_list(state)?;
    let camera = camera_awareness_layout(state);
    if current_dwell_controller(state).is_some_and(|map| overlaps(layout.panel, map.panel))
        || capture_indicator(state).is_some_and(|row| overlaps(layout.panel, row.rectangle))
        || camera
            .panel
            .as_ref()
            .is_some_and(|p| overlaps(layout.panel, p.panel))
        || camera
            .indicators
            .iter()
            .any(|row| overlaps(layout.panel, row.rectangle))
        || portal_indicator_rows(state)
            .iter()
            .any(|row| overlaps(layout.panel, row.rectangle))
    {
        return None;
    }
    Some(popup_menu_inventory_panel(
        state,
        layout.panel,
        layout.viewport.scrollbar.is_some(),
        layout.rows.into_iter().map(|row| row.rectangle),
    ))
}

fn time_settings_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if any_modal_active(state, &generation)
        || switcher_state(state).is_some()
        || popup_menu_open(state)
        || open_menu_output(state).is_some()
        || open_tray_overflow(state).is_some()
        || open_warning_window(state).is_some()
        || settings_output(state).is_some()
    {
        return None;
    }
    let (_, panel, rows) = time_settings_layout(state)?;
    let camera = camera_awareness_layout(state);
    if current_dwell_controller(state).is_some_and(|map| overlaps(panel, map.panel))
        || capture_indicator(state).is_some_and(|row| overlaps(panel, row.rectangle))
        || camera
            .panel
            .as_ref()
            .is_some_and(|p| overlaps(panel, p.panel))
        || camera
            .indicators
            .iter()
            .any(|row| overlaps(panel, row.rectangle))
        || portal_indicator_rows(state)
            .iter()
            .any(|row| overlaps(panel, row.rectangle))
    {
        return None;
    }
    let mut regions = state.outputs.clone();
    regions.push(Rect {
        y: panel.y + 28,
        height: 26,
        ..panel
    });
    regions.extend(rows);
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    Some((panel, regions))
}

fn calendar_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if any_modal_active(state, &generation)
        || switcher_state(state).is_some()
        || popup_menu_open(state)
        || open_menu_output(state).is_some()
        || open_tray_overflow(state).is_some()
        || open_warning_window(state).is_some()
        || settings_output(state).is_some()
        || time_settings_layout(state).is_some()
    {
        return None;
    }
    let (_, output) = calendar_output(state)?;
    let layout = calendar_layout(output)?;
    let camera = camera_awareness_layout(state);
    if current_dwell_controller(state).is_some_and(|map| overlaps(layout.panel, map.panel))
        || capture_indicator(state).is_some_and(|row| overlaps(layout.panel, row.rectangle))
        || camera
            .panel
            .as_ref()
            .is_some_and(|p| overlaps(layout.panel, p.panel))
        || camera
            .indicators
            .iter()
            .any(|row| overlaps(layout.panel, row.rectangle))
        || portal_indicator_rows(state)
            .iter()
            .any(|row| overlaps(layout.panel, row.rectangle))
    {
        return None;
    }
    let mut regions = state.outputs.clone();
    regions.extend([
        layout.previous,
        layout.next,
        layout.settings,
        layout.title,
        layout.weekdays,
        layout.grid,
    ]);
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    Some((layout.panel, regions))
}

fn notification_center_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if any_modal_active(state, &generation)
        || switcher_state(state).is_some()
        || popup_menu_open(state)
        || open_menu_output(state).is_some()
        || open_tray_overflow(state).is_some()
        || open_warning_window(state).is_some()
        || settings_output(state).is_some()
        || time_settings_layout(state).is_some()
        || calendar_output(state).is_some()
        || open_notification_detail(state).is_some()
    {
        return None;
    }
    let layout = notification_center_layout(state)?;
    let camera = camera_awareness_layout(state);
    if current_dwell_controller(state).is_some_and(|map| overlaps(layout.panel, map.panel))
        || capture_indicator(state).is_some_and(|row| overlaps(layout.panel, row.rectangle))
        || camera
            .panel
            .as_ref()
            .is_some_and(|p| overlaps(layout.panel, p.panel))
        || camera
            .indicators
            .iter()
            .any(|row| overlaps(layout.panel, row.rectangle))
        || portal_indicator_rows(state)
            .iter()
            .any(|row| overlaps(layout.panel, row.rectangle))
    {
        return None;
    }
    let mut regions = state.outputs.clone();
    regions.extend([layout.close, layout.clear, layout.do_not_disturb]);
    for row in &layout.rows {
        regions.extend([row.card.panel, row.card.close, row.detail]);
        regions.extend_from_slice(&row.card.actions);
    }
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    Some((layout.panel, regions))
}

/// Inside the Start panel, glyph fragments answer only the finite menu hit
/// regions. Keep unrelated discovery outside it and refuse to replace probes
/// beneath an earlier owner whose regions this partition does not describe.
fn start_menu_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let (_, output) = open_menu_output(state)?;
    let generation = generation_state(state);
    if any_modal_active(state, &generation) || popup_menu_open(state) {
        return None;
    }
    let panel = menu_panel_rect(output);
    let layout = menu_layout(output)?;
    // These surfaces precede the menu in the point provider. Preserve their
    // raw discovery if they overlap the panel; disjoint indicators do not
    // change the menu's hit regions.
    let camera = camera_awareness_layout(state);
    if current_dwell_controller(state).is_some_and(|map| overlaps(panel, map.panel))
        || capture_indicator(state).is_some_and(|row| overlaps(panel, row.rectangle))
        || camera
            .panel
            .as_ref()
            .is_some_and(|view| overlaps(panel, view.panel))
        || camera
            .indicators
            .iter()
            .any(|row| overlaps(panel, row.rectangle))
        || portal_indicator_rows(state)
            .iter()
            .any(|row| overlaps(panel, row.rectangle))
    {
        return None;
    }
    // Match the actual Start point-provider branches, including every shown
    // row rather than just the selected one. Names and actions still come
    // from that provider at each probe; this is not another semantic catalog.
    let mut regions = state.outputs.clone();
    regions.push(layout.search);
    regions.extend(layout.rail_rows.iter().map(|(rectangle, _)| *rectangle));
    regions.extend(layout.rows.iter().map(|row| row.rectangle));
    regions.extend(
        layout
            .footer_buttons
            .iter()
            .map(|(rectangle, _)| *rectangle),
    );
    regions.extend(layout.scrollbar_reach());
    // Preserve first-containing-output, overlapping settling-bar, and above-menu
    // switcher cuts; the switcher itself is partitioned after the menu below.
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    if let Some(switcher) = switcher_panel(state) {
        regions.push(switcher);
    }
    // The on-screen keyboard's actual bands are partitioned last, retaining
    // its independent controls wherever it covers this panel.
    Some((panel, regions))
}

/// Camera indicator text answers only its actual plate and Details control.
/// Keep earlier owners' discovery whenever they can cover part of that plate.
fn camera_indicator_inventory_panels(state: &DesktopState) -> Vec<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if InteractionRoute::of(state).pointer() != InteractionOwner::Shell
        || any_modal_active(state, &generation)
    {
        return Vec::new();
    }
    let layout = camera_awareness_layout(state);
    layout
        .indicators
        .iter()
        .filter_map(|row| {
            if current_dwell_controller(state).is_some_and(|map| overlaps(row.rectangle, map.panel))
                || capture_indicator(state)
                    .is_some_and(|capture| overlaps(row.rectangle, capture.rectangle))
                || layout
                    .panel
                    .as_ref()
                    .is_some_and(|panel| overlaps(row.rectangle, panel.panel))
            {
                return None;
            }
            let mut regions = state.outputs.clone();
            regions.push(row.details);
            regions.extend(
                shell_outputs(state)
                    .into_iter()
                    .filter(|output| output.bar)
                    .map(bar_rect),
            );
            Some((row.rectangle, regions))
        })
        .collect()
}

/// Notification glyphs add no targets inside their actual card rectangles.
/// Earlier point-provider owners keep their own discovery and completeness.
pub(super) fn notification_inventory_panels(state: &DesktopState) -> Vec<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if overlay_modal_active(state, &generation)
        || switcher_state(state).is_some()
        || popup_menu_open(state)
        || open_menu_output(state).is_some()
        || open_warning_window(state).is_some()
        || settings_output(state).is_some()
        || time_settings_layout(state).is_some()
        || calendar_output(state).is_some()
        || notification_center_layout(state).is_some()
    {
        return Vec::new();
    }
    notification_popup_layouts(state)
        .into_iter()
        .map(|popup| {
            let mut regions = state.outputs.clone();
            regions.push(popup.card.close);
            regions.extend(popup.card.actions);
            regions.extend(
                shell_outputs(state)
                    .into_iter()
                    .filter(|output| output.bar)
                    .map(bar_rect),
            );
            (popup.card.panel, regions)
        })
        .collect()
}

/// Validates generation-private correlation state after requests or hot reloads before policy uses
/// it; provider objects and canonical windows remain broker-owned.
pub(super) fn validate_ui_inventory_state(generation: &GenerationState) -> Result<()> {
    let Some(pending) = generation.ui_inventory.as_ref() else {
        return Ok(());
    };
    let carried_sources = pending.windows.len().saturating_add(1);
    if pending.request == 0
        || pending.sources_total < carried_sources
        || pending.sources_complete != (pending.sources_total == carried_sources)
        || pending.windows.len() > MAX_UI_INVENTORY_SOURCES.saturating_sub(1)
        || pending.remaining_micros == 0
        || pending.remaining_micros > UI_INVENTORY_TIMEOUT_MICROS
    {
        bail!("semantic UI inventory correlation or bounds are invalid");
    }
    let mut windows = BTreeSet::new();
    let mut queries = BTreeSet::new();
    let mut nodes = 0usize;
    for entry in &pending.windows {
        if entry.window == 0 || !windows.insert(entry.window) {
            bail!("semantic UI inventory repeats or misnames a canonical window");
        }
        match (entry.query, entry.reply.as_ref()) {
            (None, None) => {}
            (None, Some(_)) | (Some(0), _) => {
                bail!("semantic UI inventory carries a reply without a live query")
            }
            (Some(query), reply) => {
                if !queries.insert(query) {
                    bail!("semantic UI inventory repeats a provider query identity");
                }
                if let Some(WidgetInventoryProviderReply::Provided { inventory }) = reply {
                    validate_widget_inventory_payload(inventory)
                        .context("validate carried semantic UI provider reply")?;
                    nodes = nodes.saturating_add(inventory.nodes.len());
                }
            }
        }
    }
    if nodes > MAX_UI_INVENTORY_NODES
        || serde_json::to_vec(pending)?.len() > MAX_WIDGET_INSPECTION_BYTES
    {
        bail!("semantic UI inventory correlation state exceeds its combined bound");
    }
    Ok(())
}

pub(super) fn begin_ui_inventory(state: &mut DesktopState, request: u64) -> DesktopAction {
    // Only ignore duplicate request IDs; a new ID means the broker abandoned the prior collection,
    // so keeping it would wedge future inventories.
    if generation_state(state)
        .ui_inventory
        .as_ref()
        .is_some_and(|pending| pending.request == request)
    {
        return DesktopAction::None;
    }
    // Include transitioning windows still shown by the broker, which otherwise rejects the
    // inventory for missing them.
    let mut still_shown = minimising_windows();
    still_shown.extend(window_bend::windows_kept_by_desktop_switch());
    let visible = state
        .windows
        .iter()
        .filter(|window| {
            window.mapped && (window.presentation.shown || still_shown.contains(&window.id))
        })
        .map(|window| window.id)
        .collect::<Vec<_>>();
    let sources_total = visible.len().saturating_add(1);
    let limit = MAX_UI_INVENTORY_SOURCES.saturating_sub(1);
    let windows = visible
        .into_iter()
        .take(limit)
        .map(|window| PendingUiInventoryWindow {
            window,
            query: None,
            reply: None,
        })
        .collect::<Vec<_>>();
    update_generation_state(state, |generation| {
        generation.ui_inventory = Some(PendingUiInventory {
            request,
            sources_total,
            sources_complete: sources_total <= MAX_UI_INVENTORY_SOURCES,
            remaining_micros: UI_INVENTORY_TIMEOUT_MICROS,
            windows,
        });
    });
    drive_ui_inventory(state)
}

pub(super) fn accept_ui_inventory(
    state: &mut DesktopState,
    request: u64,
    query: u32,
    window: u64,
    reply: WidgetInventoryProviderReply,
) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let Some(pending) = generation.ui_inventory.as_mut() else {
        return DesktopAction::None;
    };
    if pending.request != request {
        return DesktopAction::None;
    }
    let Some(entry) = pending.windows.iter_mut().find(|entry| {
        entry.window == window && entry.query == Some(query) && entry.reply.is_none()
    }) else {
        return DesktopAction::None;
    };
    entry.reply = Some(reply);
    bound_pending_ui_inventory(pending);
    write_generation_state(state, generation);
    drive_ui_inventory(state)
}

/// Keep replies inside the combined public bound while they are still part of
/// generation state. Without this step, many individually valid 256 KiB
/// providers could inflate the next broker round trip long before final
/// aggregation got a chance to truncate them.
pub(super) fn bound_pending_ui_inventory(pending: &mut PendingUiInventory) {
    let mut remaining = MAX_UI_INVENTORY_NODES;
    for window in &mut pending.windows {
        let Some(WidgetInventoryProviderReply::Provided { inventory }) = window.reply.as_mut()
        else {
            continue;
        };
        if inventory.nodes.len() > remaining {
            inventory.nodes.truncate(remaining);
            inventory.nodes_complete = false;
        }
        remaining = remaining.saturating_sub(inventory.nodes.len());
    }
    while serde_json::to_vec(pending)
        .is_ok_and(|encoded| encoded.len() > MAX_WIDGET_INSPECTION_BYTES)
    {
        let Some(inventory) = pending.windows.iter_mut().rev().find_map(|window| {
            let WidgetInventoryProviderReply::Provided { inventory } = window.reply.as_mut()?
            else {
                return None;
            };
            (!inventory.nodes.is_empty()).then_some(inventory)
        }) else {
            // Bounded window/query metadata fits by construction. Retiring
            // provided build IDs as unavailable is a defensive last resort if
            // that contract changes without this code changing with it.
            for window in &mut pending.windows {
                if matches!(
                    window.reply.as_ref(),
                    Some(WidgetInventoryProviderReply::Provided { .. })
                ) {
                    window.reply = Some(WidgetInventoryProviderReply::Unavailable);
                }
            }
            break;
        };
        inventory.nodes.pop();
        inventory.nodes_complete = false;
    }
}

pub(super) fn advance_ui_inventory(state: &mut DesktopState, elapsed_micros: u64) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let Some(pending) = generation.ui_inventory.as_mut() else {
        return DesktopAction::None;
    };
    pending.remaining_micros = pending.remaining_micros.saturating_sub(elapsed_micros);
    if pending.remaining_micros == 0 {
        for window in &mut pending.windows {
            if window.reply.is_none() {
                window.reply = Some(WidgetInventoryProviderReply::Unavailable);
            }
        }
    }
    write_generation_state(state, generation);
    drive_ui_inventory(state)
}

fn drive_ui_inventory(state: &mut DesktopState) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let Some(mut pending) = generation.ui_inventory.take() else {
        return DesktopAction::None;
    };
    if pending.windows.iter().all(|window| window.reply.is_some()) {
        // Inventory is diagnostics-only and uncommon. Compose once here so
        // shell discovery reads the exact current primitives before response
        // shorthand can remove an unchanged scene from the wire.
        refresh_scene(state);
        let desktop = shell_ui_inventory(state);
        let windows = pending
            .windows
            .into_iter()
            .map(|window| WidgetInventoryWindowReply {
                window: window.window,
                reply: window.reply.expect("all inventory windows answered"),
            })
            .collect();
        write_generation_state(state, generation);
        return DesktopAction::CompleteUiInventory {
            request: pending.request,
            desktop,
            sources_total: pending.sources_total,
            sources_complete: pending.sources_complete,
            windows,
        };
    }

    let outstanding = pending
        .windows
        .iter()
        .filter(|window| window.query.is_some() && window.reply.is_none())
        .count();
    let mut room = MAX_OUTSTANDING_INVENTORY_QUERIES.saturating_sub(outstanding);
    let mut actions = Vec::new();
    for window in pending
        .windows
        .iter_mut()
        .filter(|window| window.query.is_none())
    {
        if room == 0 {
            break;
        }
        let query = generation.next_ui_inventory_query.wrapping_add(1).max(1);
        generation.next_ui_inventory_query = query;
        window.query = Some(query);
        actions.push(DesktopAction::QueryWidgetInventory {
            request: pending.request,
            query,
            window: window.window,
        });
        room -= 1;
    }
    let remaining = pending.remaining_micros.max(MIN_DESKTOP_WAKE_MICROS);
    generation.ui_inventory = Some(pending);
    write_generation_state(state, generation);
    request_wake(state, remaining);
    desktop_actions(actions)
}

/// Enumerate the semantic forest the shell's existing point provider can
/// prove from the exact primitives it just composed. Every primitive center
/// is a real hit test; common ancestors are de-duplicated into a forest.
pub(super) fn shell_ui_inventory(state: &DesktopState) -> WidgetInventoryPayload {
    shell_ui_inventory_within(state, MAX_WIDGET_INVENTORY_NODES, true)
}

/// Borrows remembered composition geometry only when pipe lists are omitted and names match
/// (supplied lists/splices remain authoritative); ends the borrow before point-provider
/// composition.
pub(super) fn inventory_paint_candidates(
    state: &DesktopState,
    candidates: &mut InventoryCandidates,
) {
    REMEMBERED_COMPOSITIONS.with(|remembered| {
        let remembered = remembered.borrow();
        let scene = remembered.scene.as_ref().filter(|held| {
            held.identity == state.scene_id
                && state.scene.is_empty()
                && state.scene_rasters.is_empty()
                && state.scene_splice.is_none()
                && state.scene_raster_splice.is_none()
        });
        let background = remembered.background.as_ref().filter(|held| {
            held.identity == state.background_id
                && state.background.is_empty()
                && state.background_rasters.is_empty()
                && state.background_splice.is_none()
                && state.background_raster_splice.is_none()
        });
        let (solids, rasters) = scene.map_or(
            (state.scene.as_slice(), state.scene_rasters.as_slice()),
            |held| (held.solids.as_slice(), held.rasters.as_slice()),
        );
        let (background, background_rasters) = background.map_or(
            (
                state.background.as_slice(),
                state.background_rasters.as_slice(),
            ),
            |held| (held.solids.as_slice(), held.rasters.as_slice()),
        );
        // Foreground controls precede decorative backgrounds; larger rectangles
        // precede glyph fragments. A wallpaper must not spend the probe budget
        // ahead of every control standing on it.
        for (layer, rectangle) in solids
            .iter()
            .map(|element| (0, element.rectangle))
            .chain(rasters.iter().map(|element| (0, element.rectangle)))
            .chain(background.iter().map(|element| (1, element.rectangle)))
            .chain(
                background_rasters
                    .iter()
                    .map(|element| (1, element.rectangle)),
            )
        {
            let x = i64::from(rectangle.x) + i64::from(rectangle.width) / 2;
            let y = i64::from(rectangle.y) + i64::from(rectangle.height) / 2;
            let priority = (
                layer,
                std::cmp::Reverse(
                    i64::from(rectangle.width.max(0)) * i64::from(rectangle.height.max(0)),
                ),
            );
            candidates
                .entry((x, y))
                .and_modify(|old| *old = (*old).min(priority))
                .or_insert(priority);
        }
    });
}

/// Builds the same semantic forest under caller-specified `limit` and `bounded_bytes`: diagnostics
/// enforce protocol bounds, while an in-process screen reader can exceed one message.
pub(super) fn shell_ui_inventory_within(
    state: &DesktopState,
    limit: usize,
    bounded_bytes: bool,
) -> WidgetInventoryPayload {
    let mut collection = ShellInventoryCollection::start(state.clone(), limit, bounded_bytes);
    while collection.probe() {}
    collection.finish().1
}

/// Incremental shell inventory probed one point at a time so screen-reader collection yields
/// between broker requests; owns its initial `DesktopState` snapshot across refreshes.
pub(super) struct ShellInventoryCollection {
    /// The desktop being inventoried, its pointer moved to each probe in turn.
    state: DesktopState,
    /// Where the desktop's own pointer stands, restored around every probe.
    pointer: Point,
    limit: usize,
    bounded_bytes: bool,
    sharing: Vec<WidgetInventoryNode>,
    candidates: ProbeQueue,
    /// Active shell surface bounds when no fullscreen curtain is up, used to
    /// skip redundant fallback probes outside all shell surfaces that hit an
    /// already verified `(output, topmost_window)` pair.
    background_skip_bounds: Option<Vec<Rect>>,
    seen_background_hits: std::collections::HashSet<(usize, Option<u64>)>,
    nodes: Vec<WidgetInventoryNode>,
    identities: InventoryIndex,
    nodes_complete: bool,
    #[cfg(test)]
    probes_run: usize,
}

impl ShellInventoryCollection {
    pub(super) fn start(desktop: DesktopState, limit: usize, bounded_bytes: bool) -> Self {
        let state = &desktop;
        let mut candidates = InventoryCandidates::new();
        // Reuse the exact identities already exposed to the ring and reader.
        // Point inspection still determines whether another surface covers them.
        let sharing = portal_share_semantics::ring_stops(state);
        for stop in &sharing {
            for span in &stop.region.spans {
                let rectangle = span.rectangle;
                let x = i64::from(rectangle.x) + i64::from(rectangle.width) / 2;
                let y = i64::from(rectangle.y) + i64::from(rectangle.height) / 2;
                candidates.insert((x, y), (-1, std::cmp::Reverse(0)));
            }
        }
        for output in &state.outputs {
            let x = i64::from(output.x) * i64::from(SCENE_UNITS_PER_PIXEL)
                + i64::from(output.width) * i64::from(SCENE_UNITS_PER_PIXEL) / 2;
            let y = i64::from(output.y) * i64::from(SCENE_UNITS_PER_PIXEL)
                + i64::from(output.height) * i64::from(SCENE_UNITS_PER_PIXEL) / 2;
            // Ahead of every painted rectangle: a screen's own centre is the one
            // probe that answers even where nothing has been drawn.
            candidates.insert((x, y), (0, std::cmp::Reverse(i64::MAX)));
        }
        inventory_paint_candidates(state, &mut candidates);
        // The prompt's displayed text shares its layout with the point provider.
        // Probe these semantic regions ahead of glyph fragments, through the same
        // provider and occlusion path as every painted rectangle below.
        if let Some((_, panel, _)) = shortcut_prompt_layout(state) {
            for node in shortcut_prompt_text_nodes(state, panel) {
                for span in node.region.spans {
                    let rectangle = span.rectangle;
                    let x = i64::from(rectangle.x) + i64::from(rectangle.width) / 2;
                    let y = i64::from(rectangle.y) + i64::from(rectangle.height) / 2;
                    candidates.insert((x, y), (-1, std::cmp::Reverse(0)));
                }
            }
        }
        if let Some(node) = print_document_node(state) {
            for span in node.region.spans {
                let rectangle = span.rectangle;
                let x = i64::from(rectangle.x) + i64::from(rectangle.width) / 2;
                let y = i64::from(rectangle.y) + i64::from(rectangle.height) / 2;
                candidates.insert((x, y), (-1, std::cmp::Reverse(0)));
            }
        }
        if let Some((_, output)) = open_menu_output(state) {
            if let Some(layout) = menu_layout(output) {
                let rectangle = SceneRect::from_logical(layout.search);
                let x = i64::from(rectangle.x) + i64::from(rectangle.width) / 2;
                let y = i64::from(rectangle.y) + i64::from(rectangle.height) / 2;
                candidates.insert((x, y), (-1, std::cmp::Reverse(0)));
            }
        }
        if let Some(map) = current_dwell_controller(state) {
            for rectangle in [map.resume, map.cancel] {
                let rectangle = SceneRect::from_logical(rectangle);
                candidates.insert(
                    (
                        i64::from(rectangle.x) + i64::from(rectangle.width) / 2,
                        i64::from(rectangle.y) + i64::from(rectangle.height) / 2,
                    ),
                    (-1, std::cmp::Reverse(0)),
                );
            }
        }
        let mut layout_complete = true;
        let mut background_skip_bounds = None;
        if let Some(regions) = modal_inventory_regions(state) {
            // A closed full-output modal has finite rectangular hit-test regions.
            // Its text painting may contain thousands of fragments, all answering
            // the same region. Cover the partition instead, under the same bound.
            candidates.clear();
            layout_complete = !state.outputs.is_empty()
                && regions
                    .iter()
                    .all(|rectangle| rectangle.width > 0 && rectangle.height > 0);
            if layout_complete {
                for point in inventory_region_points(&state.outputs, &regions) {
                    candidates.insert(point, (-1, std::cmp::Reverse(0)));
                }
            }
        } else {
            // Partition ordinary desktop base surfaces (desktop icon tiles,
            // server title bars, and menu bars) first so glyph/icon/skin
            // fragments inside those closed rectangular layouts collapse to one
            // probe per region equivalence class before higher panels run.
            if !fullscreen_curtain_active(state) {
                let outputs = shell_outputs(state);
                let all_bars = all_bar_rects(&outputs);
                let higher_surfaces = higher_surfaces_above_bars(state, &sharing);
                let rename_rects = desktop_rename_field(state)
                    .map(|field| {
                        std::iter::once(field.rectangle)
                            .chain(field.reason)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let placeholder_rects = generation_state(state)
                    .launches
                    .waiting
                    .iter()
                    .filter(|placeholder| launch_frame_in_sight(state, placeholder))
                    .map(|placeholder| placeholder.rectangle)
                    .collect::<Vec<_>>();
                let title_bars = state
                    .windows
                    .iter()
                    .filter(|window| window.mapped && window.presentation.shown)
                    .filter_map(window_title_bar)
                    .collect::<Vec<_>>();
                let (eligible_title_bars, blocked_title_bars) = classify_title_bar_inventories(
                    state,
                    &all_bars,
                    &higher_surfaces,
                    &rename_rects,
                    &placeholder_rects,
                );
                let tile_rects = partition_desktop_tile_inventories(
                    state,
                    &all_bars,
                    &higher_surfaces,
                    &rename_rects,
                    &placeholder_rects,
                    &blocked_title_bars,
                    &mut candidates,
                );
                partition_title_bar_inventories(
                    state,
                    &all_bars,
                    &eligible_title_bars,
                    &mut candidates,
                );
                partition_bar_inventories(
                    state,
                    &outputs,
                    &all_bars,
                    &higher_surfaces,
                    &mut candidates,
                );
                let mut bounds = Vec::with_capacity(
                    higher_surfaces.len()
                        + all_bars.len()
                        + rename_rects.len()
                        + placeholder_rects.len()
                        + title_bars.len()
                        + tile_rects.len(),
                );
                bounds.extend_from_slice(&higher_surfaces);
                bounds.extend_from_slice(&all_bars);
                bounds.extend_from_slice(&rename_rects);
                bounds.extend_from_slice(&placeholder_rects);
                bounds.extend_from_slice(&title_bars);
                bounds.extend_from_slice(&tile_rects);
                background_skip_bounds = Some(bounds);
            }
            if let Some((panel, regions)) = bar_desktop_status_menu_inventory_regions(state)
                .or_else(|| window_menu_inventory_regions(state))
                .or_else(|| window_list_inventory_regions(state))
                .or_else(|| start_menu_inventory_regions(state))
                .or_else(|| {
                    let g = generation_state(state);
                    (!any_modal_active(state, &g) && open_tray_menu(state).is_none())
                        .then(|| tray_overflow_inventory_regions(state))
                        .flatten()
                })
                .or_else(|| warning_inventory_regions(state))
                .or_else(|| settings_inventory_regions(state))
                .or_else(|| time_settings_inventory_regions(state))
                .or_else(|| calendar_inventory_regions(state))
                .or_else(|| {
                    let g = generation_state(state);
                    (!any_modal_active(state, &g) && open_tray_menu(state).is_none())
                        .then(|| notification_detail_inventory_regions(state))
                        .flatten()
                })
                .or_else(|| notification_center_inventory_regions(state))
                .or_else(|| capture_indicator(state).map(|row| (row.rectangle, vec![row.button])))
            {
                layout_complete =
                    partition_inventory_panel(state, panel, &regions, &mut candidates);
            } else {
                for (panel, regions) in notification_inventory_panels(state) {
                    layout_complete &=
                        partition_inventory_panel(state, panel, &regions, &mut candidates);
                }
            }
            // The window switcher stands over an open Start menu, so partition
            // it after lower panels in back-to-front z-order.
            if let Some((panel, regions)) = switcher_inventory_regions(state) {
                layout_complete &=
                    partition_inventory_panel(state, panel, &regions, &mut candidates);
            }
            // A recovery card is nonmodal and can coexist with ordinary panels.
            // Partition its real controls too; point inspection still decides which
            // surface is actually in front at each candidate.
            if InteractionRoute::of(state).pointer() == InteractionOwner::Shell {
                for card in window_recovery_cards(state) {
                    let regions = std::iter::once(card.text)
                        .chain(card.dismiss)
                        .chain(card.buttons.iter().map(|(_, rectangle)| *rectangle))
                        .collect::<Vec<_>>();
                    layout_complete &=
                        partition_inventory_panel(state, card.panel, &regions, &mut candidates);
                }
            }
            for (panel, regions) in camera_indicator_inventory_panels(state) {
                layout_complete &=
                    partition_inventory_panel(state, panel, &regions, &mut candidates);
            }
            // Last among overlays below color panel and dwell, because the
            // keyboard stands over every panel partitioned above.
            for (band, regions) in onscreen_keyboard_inventory_bands(state) {
                layout_complete &=
                    partition_inventory_panel(state, band, &regions, &mut candidates);
            }
            if let Some((panel, regions)) = color_panel_inventory_regions(state) {
                layout_complete &=
                    partition_inventory_panel(state, panel, &regions, &mut candidates);
            }
            // Highest z-order in `shell_widget_inspection`: dwell recovery stands
            // above even the on-screen keyboard.
            if let Some(map) = current_dwell_controller(state) {
                let mut regions = state.outputs.clone();
                regions.extend([map.resume, map.cancel]);
                regions.extend(
                    shell_outputs(state)
                        .into_iter()
                        .filter(|output| output.bar)
                        .map(bar_rect),
                );
                layout_complete &=
                    partition_inventory_panel(state, map.panel, &regions, &mut candidates);
            }
        }
        let probes_complete = layout_complete && candidates.len() <= MAX_SHELL_INVENTORY_PROBES;
        // Sorts candidates so panel and control centres run before thousands of tiny glyph
        // fragments if the probe budget is exceeded; every candidate still uses full point-provider
        // occlusion.
        let mut candidates = candidates.into_iter().collect::<Vec<_>>();
        candidates.sort_unstable_by_key(|(point, priority)| (*priority, *point));
        let mut nodes = Vec::new();
        let mut identities = InventoryIndex::default();
        let mut nodes_complete = probes_complete;

        for output in &state.outputs {
            if !insert_inspection_path(
                state,
                std::slice::from_ref(&output_widget_node(*output)),
                &sharing,
                &mut nodes,
                &mut identities,
                limit,
            ) {
                nodes_complete = false;
                break;
            }
        }
        // Room to record, not completeness, is what decides whether to keep
        // probing: a truncated scene is exactly when the controls found so far are
        // worth having.
        let probes = if nodes.len() < limit {
            MAX_SHELL_INVENTORY_PROBES
        } else {
            0
        };
        let pointer = state.pointer;
        Self {
            state: desktop,
            pointer,
            limit,
            bounded_bytes,
            sharing,
            candidates: candidates.into_iter().take(probes),
            background_skip_bounds,
            seen_background_hits: std::collections::HashSet::new(),
            nodes,
            identities,
            nodes_complete,
            #[cfg(test)]
            probes_run: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn probes_run(&self) -> usize {
        self.probes_run
    }

    pub(super) fn probe(&mut self) -> bool {
        let point = loop {
            let Some(((x, y), _)) = self.candidates.next() else {
                return false;
            };
            let pt = Point {
                x: x as f64 / f64::from(SCENE_UNITS_PER_PIXEL),
                y: y as f64 / f64::from(SCENE_UNITS_PER_PIXEL),
            };
            // Points outside every active shell surface cannot hit
            // `shell_widget_inspection`, so `pointer_widget_context` depends
            // solely on `(output_index, topmost_visible_window)`. Probe the
            // first point of each pair through `pointer_widget_context` and
            // skip subsequent identical fallback hits.
            if let Some(bounds) = self.background_skip_bounds.as_deref() {
                if !bounds.iter().any(|rect| rect.contains(pt)) {
                    if let Some(output_index) = self
                        .state
                        .outputs
                        .iter()
                        .position(|output| output.contains(pt))
                    {
                        let window_id = self
                            .state
                            .windows
                            .iter()
                            .rev()
                            .find(|window| {
                                window.mapped
                                    && window.presentation.shown
                                    && window.rectangle.contains(pt)
                            })
                            .map(|window| window.id);
                        if !self.seen_background_hits.insert((output_index, window_id)) {
                            continue;
                        }
                    }
                }
            }
            break pt;
        };
        #[cfg(test)]
        {
            self.probes_run += 1;
        }
        self.state.set_pointer(point);
        // Use the point provider's complete context, including its
        // generation-owned desktop-background and canonical-window
        // fallbacks. Calling only the shell-overlay half would silently
        // omit an otherwise empty desktop while still claiming complete.
        let inspection = pointer_widget_context(&self.state).0;
        self.state.set_pointer(self.pointer);
        if insert_inspection_path(
            &self.state,
            &inspection.nodes,
            &self.sharing,
            &mut self.nodes,
            &mut self.identities,
            self.limit,
        ) {
            true
        } else {
            self.nodes_complete = false;
            self.candidates = Vec::new().into_iter().take(0);
            false
        }
    }

    pub(super) fn finish(self) -> (DesktopState, WidgetInventoryPayload) {
        let Self {
            state,
            limit,
            bounded_bytes,
            mut nodes,
            mut nodes_complete,
            ..
        } = self;
        append_settings_scale_value(&state, &mut nodes, &mut nodes_complete, limit);
        let mut inventory = WidgetInventoryPayload {
            authentication: Some(lock_authentication_observation(&state)),
            build_id: build_id().to_owned(),
            nodes_total: nodes_complete.then_some(nodes.len()),
            nodes_complete,
            nodes,
        };
        while bounded_bytes
            && serde_json::to_vec(&inventory)
                .expect("shell inventory serialization")
                .len()
                > MAX_WIDGET_INSPECTION_BYTES
        {
            inventory.nodes.pop();
            inventory.nodes_complete = false;
        }
        (state, inventory)
    }
}

/// A shared view belongs to its unique non-mirror source. Coincident geometry
/// alone never merges unrelated outputs or invents an owner for a mirror cycle.
fn observed_output_owner(
    state: &DesktopState,
    indices: impl Iterator<Item = usize>,
) -> Option<usize> {
    let indices = indices.collect::<Vec<_>>();
    let mut sources = indices.iter().copied().filter(|index| {
        state
            .displays
            .get(*index)
            .is_some_and(|display| display.mirror_of.is_none())
    });
    let source = sources.next()?;
    if sources.next().is_some() {
        return None;
    }
    let name = &state.displays.get(source)?.name;
    let rectangle = state.outputs.get(source)?;
    indices
        .iter()
        .all(|index| {
            state.outputs.get(*index) == Some(rectangle)
                && state.displays.get(*index).is_some_and(|display| {
                    *index == source || display.mirror_of.as_ref() == Some(name)
                })
        })
        .then_some(source)
}

/// The stable connector namespace shared by an output and controls repeated on it.
pub(super) fn shell_output_identity(state: &DesktopState, index: usize) -> Option<String> {
    let display = state.displays.get(index)?;
    let identity = format!("output:{}", display.name);
    if identity.len() > 128
        || display.name.is_empty()
        || identity.chars().any(char::is_control)
        || state
            .displays
            .iter()
            .filter(|d| d.name == display.name)
            .count()
            != 1
    {
        return None;
    }
    Some(identity)
}

/// A connector owns its modal observation even when scene sampling is partial.
/// Unknown modal owners make this facet incomplete, never an absent dialog.
fn shell_output_scope(state: &DesktopState, node: &WidgetNode) -> Option<(String, WidgetValue)> {
    let outputs = state
        .outputs
        .iter()
        .enumerate()
        .filter(|(_, output)| node == &output_widget_node(**output))
        .map(|(index, _)| index);
    let index = observed_output_owner(state, outputs)?;
    let identity = shell_output_identity(state, index)?;
    let g = generation_state(state);
    if let Some(prompt) = polkit_prompt_scope(state, index) {
        return Some((identity, with_display_work(state, prompt)));
    }
    if let Some(scope) = color_output_scope(state, index) {
        return Some((identity, with_display_work(state, scope)));
    }
    // The point picker observes the underlying surface without retiring it.
    // Every other unrepresented modal owner withholds an absence claim.
    let obscured = g.locked()
        || g.authentication.is_some()
        || g.shutdown.is_some()
        || g.portal_picker.is_some()
        || g.portal_file_chooser.is_some()
        || shortcut_prompt_layout(state).is_some()
        || g.snip.is_some()
        || g.menu_output.is_some()
        || g.bar_menu.is_some()
        || g.desktop_menu.is_some()
        || g.status_menu.is_some()
        || g.warning_window.is_some()
        || tray_overflow_output().is_some()
        || g.notification_center.is_some()
        || tray_menu_state().is_some()
        || desktop_rename_has_keys(state);
    if !obscured {
        if let Some(panel) = panel_surface_scope(state, index) {
            // A region-owned nonmodal print surface can coexist with another
            // panel. One Scope cannot claim that competing owners are one.
            let value = if g.portal_print.is_some() {
                WidgetValue::Scope {
                    complete: false,
                    modal: None,
                    work: None,
                }
            } else {
                panel
            };
            return Some((identity, with_display_work(state, value)));
        }
    }
    let mut complete = !obscured;
    let mut modal = None;
    if complete {
        if let Some(p) = g.portal_print.as_ref() {
            if let Some((owner, _)) = print_panel(state, p) {
                if owner == index {
                    complete = !print_is_isolated(state, p);
                    if complete {
                        modal = Some(seeddesk_core::widget_inspection::WidgetModalState {
                            identity: p.identity.as_str().to_owned(),
                            title: "Print document".to_owned(),
                        });
                    }
                }
            } else {
                complete = false;
            }
        }
    }
    Some((
        identity,
        with_display_work(
            state,
            WidgetValue::Scope {
                complete,
                modal,
                work: None,
            },
        ),
    ))
}

/// Display work is admitted and settled by the broker. Observing its existing
/// transaction never creates a receipt, and closing its prompt retains the
/// terminal result for the same identity on every participating output.
fn with_display_work(state: &DesktopState, mut value: WidgetValue) -> WidgetValue {
    use seeddesk_core::widget_inspection::{WidgetWorkSnapshot, WidgetWorkState};
    let WidgetValue::Scope {
        complete: true,
        work,
        ..
    } = &mut value
    else {
        return value;
    };
    let snapshot = match state.display_change {
        DisplayChange::Idle => None,
        DisplayChange::Pending { id, .. } | DisplayChange::Saving { id } => {
            Some((id, WidgetWorkState::Pending))
        }
        DisplayChange::Finished { id, outcome } => Some((
            id,
            if outcome == DisplayChangeOutcome::Kept {
                WidgetWorkState::Succeeded
            } else {
                WidgetWorkState::Failed
            },
        )),
    };
    if let Some((identity, status)) = snapshot {
        if identity == 0 {
            return WidgetValue::Scope {
                complete: false,
                modal: None,
                work: None,
            };
        }
        *work = Some(WidgetWorkSnapshot {
            identity: identity.to_string(),
            state: status,
        });
    }
    value
}

/// The broker's window ID stays unique for the current desktop session.
/// Resolve the displayed live slot, never its title or position in the stack.
pub(super) fn switcher_window_control_id(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<String> {
    if node.role != "list_item" || !node.sources.contains(&SWITCHER_DRAW.source()) {
        return None;
    }
    let switcher = switcher_state(state)?;
    let view = switcher_view(state, &switcher)?;
    let layout = switcher_layout(view.shell, view.slots.len(), view.index, view.first)?;
    layout
        .rows
        .iter()
        .zip(view.slots.iter().zip(&view.available).skip(layout.first))
        .find(|(row, (slot, available))| {
            **available
                && node.region == WidgetRegion::logical(row.row)
                && node.label
                    == widget_label_text(&slot.title)
                        .unwrap_or_else(|| UNNAMED_WINDOW_LABEL.to_owned())
        })
        .map(|(_, (slot, _))| format!("switcher-window-{}", slot.window))
}

pub(super) fn insert_inspection_path(
    state: &DesktopState,
    path: &[WidgetNode],
    sharing: &[WidgetInventoryNode],
    inventory: &mut Vec<WidgetInventoryNode>,
    identities: &mut InventoryIndex,
    limit: usize,
) -> bool {
    let mut parent = None;
    for node in path {
        let shared = sharing.iter().find(|stop| {
            stop.role == node.role
                && stop.label == node.label
                && stop.sources == node.sources
                && stop.region == node.region
        });
        let interaction = shared.map_or_else(
            || shell_widget_interaction(state, node),
            |stop| stop.interaction.clone(),
        );
        let search = start_menu_search_value(state, node);
        let appearance = appearance_background_value(state, node);
        let warning = warning_text_value(state, node);
        let scope = parent
            .is_none()
            .then(|| shell_output_scope(state, node))
            .flatten();
        let control_id = if search.is_some() {
            Some("start-menu-search".to_owned())
        } else {
            shortcut_prompt_text_control_id(state, node)
                .map(str::to_owned)
                .or_else(|| shared.and_then(|stop| stop.control_id.clone()))
                .or_else(|| polkit_prompt_control_id(state, node))
                .or_else(|| color_control_id(state, node))
                .or_else(|| camera_consent_control_id(state, node))
                .or_else(|| background_consent_control_id(state, node))
                .or_else(|| launcher_consent_control_id(state, node))
                .or_else(|| print_control_id(state, node))
                .or_else(|| power_settings_control_id(state, node))
                .or_else(|| panel_surface_control_id(state, node))
                .or_else(|| switcher_window_control_id(state, node))
                .or_else(|| dwell_controller_control_id(state, node))
                .or_else(|| onscreen_keyboard_control_id(state, node))
                .or_else(|| appearance.as_ref().map(|(identity, _)| identity.clone()))
                .or_else(|| scope.as_ref().map(|(identity, _)| identity.clone()))
                .or_else(|| warning.as_ref().map(|(identity, _)| identity.clone()))
        };
        // A stable control's readiness can settle between probes; retain only
        // agreed readiness for that identity. Unidentified paths can instead
        // describe different enabled areas of the same row, so keep both.
        let unidentified_interactive = control_id.is_none().then_some(node.interactive);
        let hash = InventoryIndex::hash_node(
            parent,
            node,
            control_id.as_deref(),
            unidentified_interactive,
        );
        let index = if let Some(index) = identities.find(
            hash,
            parent,
            node,
            control_id.as_deref(),
            unidentified_interactive,
            inventory,
        ) {
            let observed = &mut inventory[index].interaction;
            observed.interactive &= interaction.interactive;
            observed.enabled &= interaction.enabled;
            observed.supports_press &= interaction.supports_press;
            for (held, current) in [
                (&mut observed.focused, interaction.focused),
                (&mut observed.checked, interaction.checked),
                (&mut observed.selected, interaction.selected),
                (&mut observed.expanded, interaction.expanded),
            ] {
                if *held != current {
                    *held = None;
                }
            }
            index
        } else {
            if inventory.len() >= limit {
                return false;
            }
            let index = inventory.len();
            inventory.push(WidgetInventoryNode {
                control_id,
                value: search
                    .or_else(|| scope.map(|(_, value)| value))
                    .or_else(|| appearance.map(|(_, value)| value))
                    .or_else(|| warning.map(|(_, value)| value)),
                parent,
                label: node.label.clone(),
                role: node.role.clone(),
                interaction,
                sources: node.sources.clone(),
                region: node.region.clone(),
            });
            identities.insert(hash, index, unidentified_interactive);
            index
        };
        parent = Some(index);
    }
    true
}

/// Partition the warning panel's actual hit-test layout rather than spending
/// the inventory budget on each glyph in a long version or provenance line.
fn warning_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let generation = generation_state(state);
    if core_modal_active(state, &generation)
        || popup_menu_open(state)
        || open_menu_output(state).is_some()
    {
        return None;
    }
    let (_, layout) = open_warning_window(state)?;
    let mut regions = state.outputs.clone();
    regions.push(layout.title);
    for row in &layout.rows {
        regions.extend([row.rectangle, row.close]);
    }
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    Some((layout.panel, regions))
}

/// Only a positively observed row from the current warning panel carries its
/// text. Geometry, source and bounded label must all name that same row; the
/// generic Text value preserves the title and detail the panel actually draws.
pub(super) fn warning_text_value(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<(String, WidgetValue)> {
    if node.sources.first() != Some(&WARNINGS_DRAW.source()) {
        return None;
    }
    let (_, layout) = open_warning_window(state)?;
    let warnings = current_warnings();
    if node.role == "label"
        && node.label == "Warnings title"
        && node.region == WidgetRegion::logical(layout.title)
    {
        return Some((
            "warnings-title".to_owned(),
            WidgetValue::text(&format!("Warnings ({})", warnings.len()), None),
        ));
    }
    if node.role != "warning" {
        return None;
    }
    let row = layout
        .rows
        .iter()
        .find(|row| node.region == WidgetRegion::logical(row.rectangle))?;
    let warning = warnings.get(row.warning)?;
    if widget_label_text(&warning.title).as_deref() != Some(node.label.as_str()) {
        return None;
    }
    Some((
        format!("warning-{}", warning.identity().as_str()),
        WidgetValue::text(&format!("{}\n{}", warning.title, warning.detail), None),
    ))
}

/// Promote the shell's existing point-provider bit into inventory interaction
/// facts. Which shell roles remain recognizable while disabled is desktop
/// policy and therefore stays in this hot-reloadable generation.
fn shell_widget_interaction(state: &DesktopState, node: &WidgetNode) -> WidgetInteractionState {
    if let Some(interaction) = print_dialog_interaction(state, node) {
        return interaction;
    }
    let control_role = matches!(
        node.role.as_str(),
        "button"
            | "menu_item"
            | "list_item"
            | "checkbox_row"
            | "window_button"
            | "pinned_program_button"
            | "desktop_item"
            | "text_field"
            | "tab"
            | "text-field"
            | "list-item"
            | "scrollbar"
    );
    WidgetInteractionState {
        interactive: control_role || node.interactive,
        enabled: node.interactive,
        supports_press: (control_role || node.role == "warning") && node.interactive,
        focused: if start_menu_search_value(state, node).is_some() {
            Some(InteractionRoute::of(state).permits_repeat(state, RepeatPlace::Menu))
        } else {
            polkit_prompt_control_focus(state, node)
                .or_else(|| display_confirmation_control_focus(state, node))
                .or_else(|| shortcut_prompt_control_focus(state, node))
        },
        checked: display_settings_checked(state, node)
            .or_else(|| automatic_power_settings_checked(state, node)),
        selected: notification_row_selected(state, node)
            .or_else(|| onscreen_keyboard_selected(state, node)),
        expanded: onscreen_keyboard_expanded(state, node),
    }
}

/// Whether a notification center row is the one the center's keys act on:
/// the row Delete dismisses and Return opens. Every other node says nothing.
fn notification_row_selected(state: &DesktopState, node: &WidgetNode) -> Option<bool> {
    if node.role != "list_item" || node.sources.first() != Some(&NOTIFICATION_CENTER_DRAW.source())
    {
        return None;
    }
    let layout = notification_center_layout(state)?;
    let row = layout
        .rows
        .iter()
        .find(|row| node.region == WidgetRegion::logical(row.card.panel))?;
    Some(row.record == layout.selected)
}

/// Promote only the exact current Search field; point geometry and source
/// remain its independent placement evidence. The menu has one open output.
fn start_menu_search_value(state: &DesktopState, node: &WidgetNode) -> Option<WidgetValue> {
    if node.role != "text_field"
        || node.label != "Search programs"
        || node.sources.first() != Some(&MENU_SEARCH_DRAW.source())
    {
        return None;
    }
    let (_, output) = open_menu_output(state)?;
    let layout = menu_layout(output)?;
    if node.region != WidgetRegion::logical(layout.search) {
        return None;
    }
    let editor = menu_session().editor;
    let cursor = editor.caret();
    let anchor = editor.selection().map_or(cursor, |range| {
        if cursor == range.start {
            range.end
        } else {
            range.start
        }
    });
    Some(WidgetValue::text(
        editor.text(),
        Some(WidgetTextSelection { anchor, cursor }),
    ))
}

/// Add only the read-only value actually painted within a positively observed
/// Settings stepper. Point-provider leaves and scale-drag routing stay intact.
pub(super) fn append_settings_scale_value(
    state: &DesktopState,
    nodes: &mut Vec<WidgetInventoryNode>,
    complete: &mut bool,
    limit: usize,
) {
    if generation_state(state).power.settings_page {
        return;
    }
    let Some(settings) = settings_state(state) else {
        return;
    };
    let Some((_, output)) = settings_output(state) else {
        return;
    };
    let Some(layout) = settings_layout(output) else {
        return;
    };
    let Some(pending) = settings.displays.get(settings.selected).copied() else {
        return;
    };
    let mut parents = nodes.iter().enumerate().filter(|(_, node)| {
        node.role == "stepper"
            && node.label == ui_static("Render scale")
            && node.region == WidgetRegion::logical(layout.scale)
            && node.sources.first() == Some(&SETTINGS_DRAW.source())
    });
    let Some((parent, parent_node)) = parents.next() else {
        return;
    };
    let sources = parent_node.sources.clone();
    if parents.next().is_some() {
        *complete = false;
        return;
    }
    if nodes.len() >= limit {
        *complete = false;
        return;
    }
    let (_, area, _) = stepper_boxes(layout.scale);
    nodes.push(WidgetInventoryNode {
        control_id: Some(format!("{}:scale-value", settings.identity.as_str())),
        value: None,
        parent: Some(parent),
        label: pending_scale_label(pending),
        role: "text".to_owned(),
        interaction: WidgetInteractionState {
            interactive: false,
            enabled: false,
            supports_press: false,
            focused: None,
            checked: None,
            selected: None,
            expanded: None,
        },
        sources,
        region: WidgetRegion::logical(area),
    });
}

/// Orders represented ordinary panels to match point inspection after caller-handled owners; treats
/// multiple retained panels as conservatively unknown rather than merging competing input surfaces.
pub(super) fn panel_surface_scope(state: &DesktopState, output: usize) -> Option<WidgetValue> {
    let g = generation_state(state);
    if display_confirmation_visible(state) {
        return Some(WidgetValue::Scope {
            complete: g.display_surface.is_some(),
            modal: g.display_surface.map(|identity| {
                seeddesk_core::widget_inspection::WidgetModalState {
                    identity: identity.as_str().to_owned(),
                    title: "Display confirmation".to_owned(),
                }
            }),
            work: None,
        });
    }
    let count = usize::from(g.settings.is_some())
        + usize::from(g.time_settings.is_some())
        + usize::from(g.calendar.is_some());
    if count == 0 {
        return None;
    }
    let current = if count > 1 {
        None
    } else if let Some(settings) = g.settings.as_ref() {
        settings_output(state).map(|(owner, _)| {
            (
                owner,
                settings.identity,
                display_settings_title().to_owned(),
            )
        })
    } else if let Some(settings) = g.time_settings {
        time_settings_layout(state).map(|_| {
            (
                settings.output,
                settings.identity,
                ui_text(if settings.calendar {
                    "Calendar settings"
                } else {
                    "Clock settings"
                }),
            )
        })
    } else {
        g.calendar.and_then(|calendar| {
            calendar_output(state)
                .map(|(owner, _)| (owner, calendar.identity, "Calendar".to_owned()))
        })
    };
    Some(WidgetValue::Scope {
        complete: current.is_some(),
        modal: current.and_then(|(owner, identity, title)| {
            (owner == output).then(|| seeddesk_core::widget_inspection::WidgetModalState {
                identity: identity.as_str().to_owned(),
                title,
            })
        }),
        work: None,
    })
}

/// Bind existing point-provider panel/control nodes to their real creation.
/// Labels remain presentation; they cannot accidentally identify a reopened
/// panel with the same title and output as the one a caller retained.
pub(super) fn panel_surface_control_id(state: &DesktopState, node: &WidgetNode) -> Option<String> {
    let first = node.sources.first()?;
    if *first == DISPLAY_CONFIRMATION_DRAW.source() {
        let g = generation_state(state);
        if display_confirmation_visible(state)
            && node.role == "dialog"
            && node.label == "Display confirmation"
        {
            let lifetime = g.display_surface?;
            let outputs = state
                .outputs
                .iter()
                .enumerate()
                .filter(|(_, output)| {
                    node.region == WidgetRegion::logical(display_confirmation_layout(**output).0)
                })
                .map(|(index, _)| index);
            let index = observed_output_owner(state, outputs)?;
            let display = state.displays.get(index)?;
            let identity = format!("{}:output:{}", lifetime.as_str(), display.name);
            if identity.len() > 128
                || display.name.is_empty()
                || identity.chars().any(char::is_control)
                || state
                    .displays
                    .iter()
                    .filter(|other| other.name == display.name)
                    .count()
                    != 1
            {
                return None;
            }
            return Some(identity);
        }
        return None;
    }
    if *first == SETTINGS_DRAW.source() {
        if node.role == "panel" && node.label == display_settings_title() {
            if let Some((_, output)) = settings_output(state) {
                if let Some(layout) = settings_layout(output) {
                    if node.region == WidgetRegion::logical(layout.panel) {
                        return generation_state(state)
                            .settings
                            .as_ref()
                            .map(|settings| settings.identity.as_str().to_owned());
                    }
                }
            }
        }
        return None;
    }
    if *first == TIME_SETTINGS_DRAW.source() {
        if let Some((settings, panel, rows)) = time_settings_layout(state) {
            if node.role == "panel" && node.region == WidgetRegion::logical(panel) {
                return Some(settings.identity.as_str().to_owned());
            }
            if node.role == "button" {
                if let Some(index) = rows
                    .iter()
                    .position(|r| node.region == WidgetRegion::logical(*r))
                {
                    return Some(format!("{}:row:{index}", settings.identity.as_str()));
                }
            }
        }
        return None;
    }
    if *first == CALENDAR_DRAW.source() {
        if node.role == "panel" && node.label == "Calendar" {
            if let Some((_, output)) = calendar_output(state) {
                if let Some(layout) = calendar_layout(output) {
                    if node.region == WidgetRegion::logical(layout.panel) {
                        return generation_state(state)
                            .calendar
                            .map(|calendar| calendar.identity.as_str().to_owned());
                    }
                }
            }
        }
        return None;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_paint_candidates_require_exact_ids_and_never_replace_supplied_lists() {
        fn solid(x: i32) -> SolidSceneElement {
            SolidSceneElement {
                rectangle: SceneRect {
                    x,
                    y: 10,
                    width: 4,
                    height: 4,
                },
                rgba: [1, 1, 1, 255],
                pointer_opaque: true,
            }
        }
        fn raster(x: i32) -> RasterSceneElement {
            RasterSceneElement {
                solid_elements_before: 1,
                rectangle: solid(x).rectangle,
                image: Arc::new(RasterImage {
                    id: "inventory-geometry-fixture".into(),
                    width: 1,
                    height: 1,
                    pixels: Arc::from([1, 1, 1, 255]),
                }),
                pointer_opaque: true,
            }
        }
        fn probes(state: &DesktopState) -> BTreeSet<(i32, i64, i64)> {
            let mut candidates = InventoryCandidates::new();
            inventory_paint_candidates(state, &mut candidates);
            candidates
                .into_iter()
                .map(|((x, y), (layer, area))| {
                    assert_eq!(area, std::cmp::Reverse(16));
                    (layer, x, y)
                })
                .collect()
        }
        let mut state = crate::desktop::tests::click_focus_state().for_generation();
        state.scene_id = 11;
        state.background_id = 22;
        REMEMBERED_COMPOSITIONS.with(|held| {
            *held.borrow_mut() = RememberedCompositions {
                scene: Some(RememberedComposition {
                    identity: 11,
                    solids: vec![solid(10)],
                    rasters: vec![raster(30)],
                }),
                background: Some(RememberedComposition {
                    identity: 22,
                    solids: vec![solid(50)],
                    rasters: vec![raster(70)],
                }),
                capture_scene: None,
            };
        });
        let background = BTreeSet::from([(1, 52, 12), (1, 72, 12)]);
        assert_eq!(
            probes(&state),
            BTreeSet::from([(0, 12, 12), (0, 32, 12), (1, 52, 12), (1, 72, 12),])
        );
        assert!(state.scene.is_empty() && state.scene_rasters.is_empty());
        assert!(state.background.is_empty() && state.background_rasters.is_empty());
        state.scene_id = 12;
        assert_eq!(probes(&state), background);
        state.background_id = 23;
        assert!(
            probes(&state).is_empty(),
            "a different identity cannot borrow paint"
        );
        state.scene_id = 11;
        assert_eq!(probes(&state), BTreeSet::from([(0, 12, 12), (0, 32, 12)]));
        state.background_id = 22;
        state.scene.push(solid(90));
        assert_eq!(
            probes(&state),
            background
                .union(&BTreeSet::from([(0, 92, 12)]))
                .copied()
                .collect::<BTreeSet<_>>()
        );
        state.scene.clear();
        state.scene_rasters.push(raster(110));
        assert_eq!(
            probes(&state),
            background
                .union(&BTreeSet::from([(0, 112, 12)]))
                .copied()
                .collect::<BTreeSet<_>>()
        );
        state.scene_rasters.clear();
        for splice in 0..4 {
            let empty_stretch = Some(CompositionSplice {
                kept_prefix: 1,
                kept_suffix: 0,
            });
            state.scene_splice = if splice == 0 { empty_stretch } else { None };
            state.scene_raster_splice = if splice == 1 { empty_stretch } else { None };
            state.background_splice = if splice == 2 { empty_stretch } else { None };
            state.background_raster_splice = if splice == 3 { empty_stretch } else { None };
            assert_eq!(
                probes(&state),
                if splice < 2 {
                    background.clone()
                } else {
                    BTreeSet::from([(0, 12, 12), (0, 32, 12)])
                },
                "an empty splice is supplied, not omitted paint"
            );
        }
        state.background_raster_splice = None;
        state.background.push(solid(90));
        assert_eq!(
            probes(&state),
            BTreeSet::from([(0, 12, 12), (0, 32, 12), (1, 92, 12)])
        );
        state.background.clear();
        state.background_rasters.push(raster(110));
        assert_eq!(
            probes(&state),
            BTreeSet::from([(0, 12, 12), (0, 32, 12), (1, 112, 12)])
        );
        state.background_rasters.clear();
        REMEMBERED_COMPOSITIONS.with(|held| {
            let remembered = &mut *held.borrow_mut();
            assert_eq!(remembered.scene.as_ref().unwrap().solids, vec![solid(10)]);
            assert_eq!(
                remembered.background.as_ref().unwrap().rasters,
                vec![raster(70)]
            );
            *remembered = RememberedCompositions::default();
        });
        assert!(
            probes(&state).is_empty(),
            "a missing cache cannot invent paint"
        );
    }
}

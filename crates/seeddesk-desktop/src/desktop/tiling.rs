use super::*;

pub(super) fn desktop_arrangement(state: &DesktopState, desktop: usize) -> DesktopArrangement {
    let persistent = persistent_state(state);
    match desktop.checked_sub(ORIGINAL_DESKTOP_COUNT) {
        None => persistent.desktop_arrangements.get(desktop).copied(),
        Some(more) => persistent.more_desktop_arrangements.get(more).copied(),
    }
    .unwrap_or_default()
}

fn output_name(state: &DesktopState, index: usize) -> String {
    state
        .displays
        .get(index)
        .map_or_else(|| format!("output-{index}"), |display| display.name.clone())
}

pub(super) fn window_is_tiled(state: &DesktopState, window: u64) -> bool {
    let generation = generation_state(state);
    generation
        .tiles
        .iter()
        .any(|tree| tree.root.contains(window))
        || generation
            .strips
            .iter()
            .any(|strip| strip.columns.iter().any(|column| column.window == window))
}

fn column_of(state: &DesktopState, window: u64) -> Option<(usize, usize)> {
    generation_state(state)
        .strips
        .iter()
        .enumerate()
        .find_map(|(index, strip)| {
            strip
                .columns
                .iter()
                .position(|column| column.window == window)
                .map(|column| (index, column))
        })
}

pub(super) fn window_in_strip(state: &DesktopState, window: u64) -> bool {
    column_of(state, window).is_some()
}

fn tileable(state: &DesktopState, window: &DesktopWindow, desktop: usize) -> bool {
    let generation = generation_state(state);
    let Some(membership) = generation.desktops.windows.get(&window.id) else {
        return false;
    };
    let fixed_size =
        window.size_limits.min.is_some() && window.size_limits.min == window.size_limits.max;
    window.mapped
        && usize::from(membership.desktop) == desktop
        && !membership.all_desktops
        && !membership.keep_above
        && !membership.minimized
        && window.parent.is_none()
        && !fixed_size
        && !generation.floating.contains(&window.id)
        // A tab behind its group's front window shares the front one's place.
        && !is_hidden_tab(&generation, window.id)
}

fn tile_minimum(window: &DesktopWindow) -> (i32, i32) {
    let fallback = Rect {
        x: 0,
        y: 0,
        width: RESIZE_MIN_WIDTH,
        height: RESIZE_MIN_HEIGHT,
    };
    let ((min_width, _), (min_height, _)) =
        window_size_bounds(window.size_limits, window.presentation.frame, fallback);
    (min_width, min_height)
}

fn node_minimum(state: &DesktopState, node: &TileNode, across: bool) -> i32 {
    match node {
        TileNode::Window(id) => {
            state
                .windows
                .iter()
                .find(|window| window.id == *id)
                .map_or(0, |window| {
                    let (width, height) = tile_minimum(window);
                    if across {
                        width
                    } else {
                        height
                    }
                })
        }
        TileNode::Split {
            across: split_across,
            first,
            second,
            ..
        } => {
            let one = node_minimum(state, first, across);
            let two = node_minimum(state, second, across);
            if *split_across == across {
                one.saturating_add(two)
            } else {
                one.max(two)
            }
        }
    }
}

fn insert_window(
    state: &DesktopState,
    tree: &mut TileTree,
    area: Rect,
    added: &DesktopWindow,
) -> bool {
    let (added_width, added_height) = tile_minimum(added);
    let mut tiles = Vec::new();
    tree.root.tiles(area, &mut tiles);
    let focused = focused_window_place(state);
    let mut candidates = tiles
        .iter()
        .enumerate()
        .map(|(order, (window, tile))| {
            let size = i64::from(tile.width) * i64::from(tile.height);
            (
                std::cmp::Reverse(size),
                Some(*window) != focused,
                order,
                *window,
                *tile,
            )
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|(size, unfocused, order, _, _)| (*size, *unfocused, *order));
    for (_, _, _, window, tile) in candidates {
        let Some(entry) = state.windows.iter().find(|entry| entry.id == window) else {
            continue;
        };
        let (width, height) = tile_minimum(entry);
        let across = tile.width >= tile.height;
        let (one, two) = split_area(tile, across, EVEN_SHARE);
        let fits = one.width >= width
            && one.height >= height
            && two.width >= added_width
            && two.height >= added_height;
        if !fits {
            continue;
        }
        let mut grown = tree.root.clone();
        grown.split_window(window, across, added.id);
        if grown.depth() > MAX_TILE_DEPTH {
            continue;
        }
        tree.root = grown;
        return true;
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TiledFrom {
    pub(super) rectangle: Rect,
    pub(super) maximized: bool,
    pub(super) restored: Option<Rect>,
}

fn placement_before(state: &DesktopState, window: &DesktopWindow) -> TiledFrom {
    TiledFrom {
        rectangle: window.rectangle,
        maximized: window.presentation.maximized,
        restored: generation_state(state).restored.get(&window.id).copied(),
    }
}

fn release_tile(state: &mut DesktopState, window: u64, from: &mut BTreeMap<u64, TiledFrom>) {
    let Some(before) = from.remove(&window) else {
        return;
    };
    let areas = work_areas(state);
    let Some(index) = state.windows.iter().position(|entry| entry.id == window) else {
        return;
    };
    if state.windows[index].presentation.fullscreen
        || !window_is_reachable(before.rectangle, &areas)
    {
        return;
    }
    state.windows[index].rectangle = before.rectangle;
    state.windows[index].presentation.maximized = before.maximized;
    if let Some(restored) = before.restored {
        update_generation_state(state, |generation| {
            generation.restored.insert(window, restored);
        });
    }
}

/// Surrenders a fullscreen window's reserved tile so leaving fullscreen returns to its pre-tile
/// placement until re-tiled.
pub(super) fn leave_tile_while_fullscreen(state: &mut DesktopState, window: u64) {
    if !window_is_tiled(state, window) {
        return;
    }
    update_generation_state(state, |generation| {
        generation
            .tiles
            .retain_mut(|tree| match tree.root.clone().without(window) {
                Some(root) => {
                    tree.root = root;
                    true
                }
                None => false,
            });
        for strip in &mut generation.strips {
            strip.columns.retain(|column| column.window != window);
        }
        if let Some(before) = generation.tiled_from.remove(&window) {
            generation
                .restored
                .insert(window, before.restored.unwrap_or(before.rectangle));
            if before.maximized {
                generation.refilled.insert(window);
            }
        }
    });
    settle_tiling(state);
}

/// Synchronizes split and scroll layouts with window state; runs on every request and immediately
/// after tile mutations so changes take effect in the same response.
pub(super) fn settle_tiling(state: &mut DesktopState) {
    if (0..VIRTUAL_DESKTOP_COUNT)
        .all(|desktop| desktop_arrangement(state, desktop) == DesktopArrangement::Free)
        && !generation_state(state).floating.is_empty()
    {
        update_generation_state(state, |generation| generation.floating.clear());
    }
    settle_split_tiles(state);
    settle_scroll_strips(state);
}

fn live_floating_windows(
    state: &DesktopState,
    generation: &GenerationState,
    live: &BTreeSet<u64>,
) -> BTreeSet<u64> {
    generation
        .floating
        .iter()
        .copied()
        .filter(|window| {
            live.contains(window)
                && generation
                    .desktops
                    .windows
                    .get(window)
                    .is_some_and(|membership| {
                        desktop_arrangement(state, usize::from(membership.desktop))
                            != DesktopArrangement::Free
                    })
        })
        .collect()
}

/// [`settle_tiling`] for split desktops.
fn settle_split_tiles(state: &mut DesktopState) {
    let generation = generation_state(state);
    if generation.tiles.is_empty()
        && (0..VIRTUAL_DESKTOP_COUNT)
            .all(|desktop| desktop_arrangement(state, desktop) != DesktopArrangement::Split)
    {
        return;
    }
    let mut trees = generation.tiles.clone();
    let mut free = generation.tiled_from.clone();
    let live = state
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    let mut floating = live_floating_windows(state, &generation, &live);
    free.retain(|window, _| live.contains(window));
    let outputs = shell_outputs(state)
        .into_iter()
        .enumerate()
        .map(|(index, output)| (output_name(state, index), work_area(output)))
        .collect::<Vec<_>>();
    let mut released = Vec::new();
    let mut orphans = Vec::new();
    trees.retain_mut(|tree| {
        let desktop = usize::from(tree.desktop);
        let splitting = desktop_arrangement(state, desktop) == DesktopArrangement::Split;
        let mut windows = Vec::new();
        tree.root.windows(&mut windows);
        // A window keeps its tile while its program holds a whole screen, so
        // leaving fullscreen does not shuffle the others.
        let keeps = |window: u64| {
            splitting
                && state.windows.iter().any(|entry| {
                    entry.id == window
                        && (tileable(state, entry, desktop)
                            || (entry.presentation.fullscreen && !floating.contains(&window)))
                })
        };
        let mut root = Some(tree.root.clone());
        for window in windows {
            if !keeps(window) {
                released.push(window);
                root = root.and_then(|node| node.without(window));
            }
        }
        let Some(root) = root else {
            return false;
        };
        tree.root = root;
        if !outputs.iter().any(|(name, _)| *name == tree.output) {
            let mut windows = Vec::new();
            tree.root.windows(&mut windows);
            orphans.extend(windows.into_iter().map(|window| (tree.desktop, window)));
            return false;
        }
        true
    });
    for window in released {
        release_tile(state, window, &mut free);
    }
    // Windows waiting for a tile: those a display took away first, then every
    // other tileable window, back to front, so the newest splits last.
    let mut waiting = orphans;
    for window in &state.windows {
        let Some(desktop) = generation
            .desktops
            .windows
            .get(&window.id)
            .map(|membership| membership.desktop)
        else {
            continue;
        };
        if desktop_arrangement(state, usize::from(desktop)) == DesktopArrangement::Split
            && !window.presentation.fullscreen
            && tileable(state, window, usize::from(desktop))
            && !trees.iter().any(|tree| tree.root.contains(window.id))
            && !waiting.iter().any(|(_, id)| *id == window.id)
        {
            waiting.push((desktop, window.id));
        }
    }
    for (desktop, id) in waiting {
        let Some(window) = state.windows.iter().find(|entry| entry.id == id).cloned() else {
            continue;
        };
        let tiled = trees
            .iter()
            .map(|tree| {
                let mut windows = Vec::new();
                tree.root.windows(&mut windows);
                windows.len()
            })
            .sum::<usize>()
            + generation
                .strips
                .iter()
                .map(|strip| strip.columns.len())
                .sum::<usize>();
        if tiled >= MAX_TILED_WINDOWS || outputs.is_empty() {
            floating.insert(id);
            continue;
        }
        let centre = Point {
            x: f64::from(window.rectangle.x) + f64::from(window.rectangle.width) / 2.0,
            y: f64::from(window.rectangle.y) + f64::from(window.rectangle.height) / 2.0,
        };
        let (output, area) = outputs
            .iter()
            .find(|(_, area)| area.contains(centre))
            .or_else(|| {
                outputs
                    .iter()
                    .find(|(_, area)| area.contains(state.pointer))
            })
            .unwrap_or(&outputs[0])
            .clone();
        let placed = match trees
            .iter_mut()
            .find(|tree| tree.desktop == desktop && tree.output == output)
        {
            Some(tree) => insert_window(state, tree, area, &window),
            None => {
                trees.push(TileTree {
                    desktop,
                    output,
                    root: TileNode::Window(id),
                });
                true
            }
        };
        if placed {
            free.entry(id)
                .or_insert_with(|| placement_before(state, &window));
        } else {
            // No tile has room for it; it opens standing free instead of
            // squeezing a window below the size its program needs.
            floating.insert(id);
        }
    }
    // Every tiled window stands in its tile, centred in it when its program
    // allows less than the whole tile. A window the pointer is carrying is
    // put back when it is let go.
    let generation = generation_state(state);
    let carried = |window: u64| {
        generation.drag.is_some_and(|drag| drag.window == window)
            || generation
                .pending_drag
                .is_some_and(|drag| drag.window == window)
    };
    for tree in &trees {
        let Some((_, area)) = outputs.iter().find(|(name, _)| *name == tree.output) else {
            continue;
        };
        let mut tiles = Vec::new();
        tree.root.tiles(*area, &mut tiles);
        for (window, tile) in tiles {
            if carried(window) {
                continue;
            }
            let Some(index) = state.windows.iter().position(|entry| entry.id == window) else {
                continue;
            };
            let entry = &state.windows[index];
            if entry.presentation.fullscreen {
                continue;
            }
            let (_, (_, max_height)) =
                window_size_bounds(entry.size_limits, entry.presentation.frame, tile);
            let ((_, max_width), _) =
                window_size_bounds(entry.size_limits, entry.presentation.frame, tile);
            let width = tile.width.min(max_width);
            let height = tile.height.min(max_height);
            state.windows[index].rectangle = Rect {
                x: tile.x + (tile.width - width) / 2,
                y: tile.y + (tile.height - height) / 2,
                width,
                height,
            };
            state.windows[index].presentation.maximized = false;
        }
    }
    let generation = generation_state(state);
    if generation.tiles != trees || generation.tiled_from != free || generation.floating != floating
    {
        update_generation_state(state, |generation| {
            generation.tiles = trees;
            generation.tiled_from = free;
            generation.floating = floating;
        });
    }
}

fn tile_of(state: &DesktopState, window: u64) -> Option<(usize, Rect)> {
    let generation = generation_state(state);
    let outputs = shell_outputs(state);
    generation
        .tiles
        .iter()
        .enumerate()
        .find_map(|(index, tree)| {
            if !tree.root.contains(window) {
                return None;
            }
            let output =
                (0..outputs.len()).find(|output| output_name(state, *output) == tree.output)?;
            Some((index, work_area(outputs[output])))
        })
}

pub(super) fn cycle_desktop_arrangement(state: &mut DesktopState) {
    let desktop = active_virtual_desktop(state);
    let next = match desktop_arrangement(state, desktop) {
        DesktopArrangement::Free => DesktopArrangement::Split,
        DesktopArrangement::Split => DesktopArrangement::Scroll,
        DesktopArrangement::Scroll => DesktopArrangement::Free,
    };
    set_desktop_arrangement(state, desktop, next);
}

pub(super) fn set_desktop_arrangement(
    state: &mut DesktopState,
    desktop: usize,
    arrangement: DesktopArrangement,
) {
    if desktop >= desktop_count(state) || generation_state(state).locked() {
        return;
    }
    end_keyboard_resize(state, false);
    update_persistent_state(state, |persistent| {
        match desktop.checked_sub(ORIGINAL_DESKTOP_COUNT) {
            None => persistent.desktop_arrangements[desktop] = arrangement,
            Some(more) => {
                let more_arrangements = &mut persistent.more_desktop_arrangements;
                if more_arrangements.len() <= more {
                    more_arrangements.resize(more + 1, DesktopArrangement::Free);
                }
                more_arrangements[more] = arrangement;
                while more_arrangements.last() == Some(&DesktopArrangement::Free) {
                    more_arrangements.pop();
                }
            }
        }
    });
    settle_tiling(state);
}

pub(super) fn toggle_window_floating(state: &mut DesktopState) {
    let Some(window) = focused_window_place(state) else {
        return;
    };
    set_window_floating(state, window, window_is_tiled(state, window));
}

pub(super) fn set_window_floating(state: &mut DesktopState, window: u64, floating: bool) {
    let desktop = window_desktop(state, window);
    if generation_state(state).locked()
        || desktop_arrangement(state, desktop) == DesktopArrangement::Free
    {
        return;
    }
    end_keyboard_resize(state, false);
    let tiled = window_is_tiled(state, window);
    if floating && tiled {
        update_generation_state(state, |generation| {
            generation.floating.insert(window);
        });
    } else if !floating && generation_state(state).floating.contains(&window) {
        update_generation_state(state, |generation| {
            generation.floating.remove(&window);
        });
    } else {
        return;
    }
    settle_tiling(state);
    focus_and_raise(state, window);
}

pub(super) fn window_floating_offer(state: &DesktopState, window: u64) -> Option<bool> {
    let desktop = window_desktop(state, window);
    if desktop_arrangement(state, desktop) == DesktopArrangement::Free {
        return None;
    }
    if window_is_tiled(state, window) {
        Some(true)
    } else if generation_state(state).floating.contains(&window) {
        Some(false)
    } else {
        None
    }
}

pub(super) fn swap_tiles(state: &mut DesktopState, one: u64, two: u64) {
    update_generation_state(state, |generation| {
        let holding = |window: u64| {
            generation
                .tiles
                .iter()
                .position(|tree| tree.root.contains(window))
        };
        match (holding(one), holding(two)) {
            (Some(first), Some(second)) if first == second => {
                generation.tiles[first].root.exchange(one, two);
            }
            (Some(first), Some(second)) => {
                generation.tiles[first].root.replace(one, two);
                generation.tiles[second].root.replace(two, one);
            }
            _ => {}
        }
        // Columns trade places, each window taking its column's width along.
        let column = |window: u64| {
            generation
                .strips
                .iter()
                .enumerate()
                .find_map(|(index, strip)| {
                    strip
                        .columns
                        .iter()
                        .position(|column| column.window == window)
                        .map(|column| (index, column))
                })
        };
        if let (Some((a, i)), Some((b, j))) = (column(one), column(two)) {
            let first = generation.strips[a].columns[i];
            let second = generation.strips[b].columns[j];
            generation.strips[a].columns[i] = second;
            generation.strips[b].columns[j] = first;
        }
    });
    settle_tiling(state);
}

pub(super) fn drop_tiled_window(state: &mut DesktopState, window: u64) {
    if !window_is_tiled(state, window) {
        return;
    }
    let pointer = state.pointer;
    let under = state
        .windows
        .iter()
        .rev()
        .find(|entry| {
            entry.id != window
                && entry.mapped
                && entry.presentation.shown
                && entry.rectangle.contains(pointer)
        })
        .map(|entry| entry.id);
    match under.filter(|other| window_is_tiled(state, *other)) {
        Some(other) => swap_tiles(state, window, other),
        None => settle_tiling(state),
    }
}

pub(super) fn tiled_edges(state: &DesktopState, window: u64) -> Option<ResizeEdges> {
    let (index, _) = tile_of(state, window)?;
    let tree = generation_state(state).tiles.get(index)?.root.clone();
    let mut edges = ResizeEdges {
        horizontal: None,
        vertical: None,
    };
    let mut node = &tree;
    // Walk down to the window; the deepest split each way is its own border.
    while let TileNode::Split {
        across,
        first,
        second,
        ..
    } = node
    {
        let in_first = first.contains(window);
        if *across {
            edges.horizontal = Some(if in_first {
                HorizontalResizeEdge::Right
            } else {
                HorizontalResizeEdge::Left
            });
        } else {
            edges.vertical = Some(if in_first {
                VerticalResizeEdge::Bottom
            } else {
                VerticalResizeEdge::Top
            });
        }
        node = if in_first { first } else { second };
    }
    Some(edges)
}

/// Moves window's shared border along across toward desktop coordinate wanted, clamped by both
/// sides' minimums; returns whether it moved.
pub(super) fn move_tile_border(
    state: &mut DesktopState,
    window: u64,
    across: bool,
    wanted: i32,
) -> bool {
    let Some((index, area)) = tile_of(state, window) else {
        return false;
    };
    let mut root = generation_state(state).tiles[index].root.clone();
    if !move_deepest_split(state, &mut root, area, window, across, wanted).unwrap_or(false) {
        return false;
    }
    update_generation_state(state, |generation| generation.tiles[index].root = root);
    settle_tiling(state);
    true
}

fn move_deepest_split(
    state: &DesktopState,
    node: &mut TileNode,
    area: Rect,
    window: u64,
    axis: bool,
    wanted: i32,
) -> Option<bool> {
    let TileNode::Split {
        across,
        share,
        first,
        second,
    } = node
    else {
        return None;
    };
    let (one, two) = split_area(area, *across, *share);
    let below = if first.contains(window) {
        move_deepest_split(state, first, one, window, axis, wanted)
    } else {
        move_deepest_split(state, second, two, window, axis, wanted)
    };
    if below.is_some() || *across != axis {
        return below;
    }
    let (start, length) = if axis {
        (area.x, area.width)
    } else {
        (area.y, area.height)
    };
    let low = node_minimum(state, first, axis).max(1);
    let high = length - node_minimum(state, second, axis).max(1);
    if length <= 0 || low > high {
        return Some(false);
    }
    let position = (wanted - start).clamp(low, high);
    // Rounded up, so laying the share back out over this length lands on
    // exactly this position for any display narrower than the scale.
    let (Ok(position), Ok(length)) = (u64::try_from(position), u64::try_from(length)) else {
        return Some(false);
    };
    let moved = u32::try_from(
        (position * u64::from(TILE_SHARE_SCALE))
            .div_ceil(length)
            .clamp(1, u64::from(TILE_SHARE_SCALE) - 1),
    )
    .unwrap_or(EVEN_SHARE);
    if moved == *share {
        return Some(false);
    }
    *share = moved;
    Some(true)
}

pub(super) fn tile_tree_of(state: &DesktopState, window: u64) -> Option<TileTree> {
    generation_state(state)
        .tiles
        .iter()
        .find(|tree| tree.root.contains(window))
        .cloned()
}

pub(super) fn restore_tile_tree(state: &mut DesktopState, saved: TileTree) {
    update_generation_state(state, |generation| {
        if let Some(tree) = generation
            .tiles
            .iter_mut()
            .find(|tree| tree.desktop == saved.desktop && tree.output == saved.output)
        {
            let mut now = Vec::new();
            tree.root.windows(&mut now);
            let mut then = Vec::new();
            saved.root.windows(&mut then);
            now.sort_unstable();
            then.sort_unstable();
            if now == then {
                tree.root = saved.root;
            }
        }
    });
    settle_tiling(state);
}

fn column_width(area: Rect, column: ScrollColumn) -> i32 {
    scaled_share(area.width, column.width).max(1)
}

/// The columns in sight: from `first`, as many as fit across the work area,
/// and always at least that one.
fn visible_columns(strip: &ScrollStrip, area: Rect) -> std::ops::Range<usize> {
    let first = strip.first.min(strip.columns.len().saturating_sub(1));
    let mut used = 0;
    let mut end = first;
    while end < strip.columns.len() {
        let width = column_width(area, strip.columns[end]);
        if end > first && used + width > area.width {
            break;
        }
        used += width;
        end += 1;
    }
    first..end
}

fn bring_into_view(strip: &mut ScrollStrip, area: Rect, column: usize) {
    if column < strip.first {
        strip.first = column;
    }
    while !visible_columns(strip, area).contains(&column) && strip.first < column {
        strip.first += 1;
    }
}

fn shows_when_in_sight(state: &DesktopState, window: u64) -> bool {
    let generation = generation_state(state);
    generation
        .desktops
        .windows
        .get(&window)
        .is_some_and(|membership| {
            generation.window_on_shown_desktop(window) && !membership.minimized
        })
}

fn settle_scroll_strips(state: &mut DesktopState) {
    let generation = generation_state(state);
    if generation.strips.is_empty()
        && (0..VIRTUAL_DESKTOP_COUNT)
            .all(|desktop| desktop_arrangement(state, desktop) != DesktopArrangement::Scroll)
    {
        return;
    }
    let mut strips = generation.strips.clone();
    let mut free = generation.tiled_from.clone();
    let live = state
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    let mut floating = live_floating_windows(state, &generation, &live);
    free.retain(|window, _| live.contains(window));
    let outputs = shell_outputs(state)
        .into_iter()
        .enumerate()
        .map(|(index, output)| (output_name(state, index), work_area(output)))
        .collect::<Vec<_>>();
    let mut released = Vec::new();
    let mut orphans = Vec::new();
    strips.retain_mut(|strip| {
        let desktop = usize::from(strip.desktop);
        let scrolling = desktop_arrangement(state, desktop) == DesktopArrangement::Scroll;
        strip.columns.retain(|column| {
            let keeps = scrolling
                && state.windows.iter().any(|entry| {
                    entry.id == column.window
                        && (tileable(state, entry, desktop)
                            || (entry.presentation.fullscreen
                                && !floating.contains(&column.window)))
                });
            if !keeps {
                released.push(column.window);
            }
            keeps
        });
        if strip.columns.is_empty() {
            return false;
        }
        strip.first = strip.first.min(strip.columns.len() - 1);
        if !outputs.iter().any(|(name, _)| *name == strip.output) {
            orphans.extend(strip.columns.iter().map(|column| (strip.desktop, *column)));
            return false;
        }
        true
    });
    for window in released {
        release_tile(state, window, &mut free);
        // A column hidden out of sight is shown again once it stands free.
        if shows_when_in_sight(state, window) {
            if let Some(entry) = state.windows.iter_mut().find(|entry| entry.id == window) {
                entry.presentation.shown = true;
            }
        }
    }
    let mut waiting = orphans;
    for window in &state.windows {
        let Some(desktop) = generation
            .desktops
            .windows
            .get(&window.id)
            .map(|membership| membership.desktop)
        else {
            continue;
        };
        if desktop_arrangement(state, usize::from(desktop)) == DesktopArrangement::Scroll
            && !window.presentation.fullscreen
            && tileable(state, window, usize::from(desktop))
            && !strips.iter().any(|strip| {
                strip
                    .columns
                    .iter()
                    .any(|column| column.window == window.id)
            })
            && !waiting.iter().any(|(_, column)| column.window == window.id)
        {
            waiting.push((
                desktop,
                ScrollColumn {
                    window: window.id,
                    width: EVEN_SHARE,
                },
            ));
        }
    }
    let focused = focused_window_place(state);
    let mut placed_after: BTreeMap<(u8, String), u64> = BTreeMap::new();
    for (desktop, column) in waiting {
        let Some(window) = state
            .windows
            .iter()
            .find(|entry| entry.id == column.window)
            .cloned()
        else {
            continue;
        };
        let held = generation
            .tiles
            .iter()
            .map(|tree| {
                let mut windows = Vec::new();
                tree.root.windows(&mut windows);
                windows.len()
            })
            .sum::<usize>()
            + strips
                .iter()
                .map(|strip| strip.columns.len())
                .sum::<usize>();
        if held >= MAX_TILED_WINDOWS || outputs.is_empty() {
            floating.insert(column.window);
            continue;
        }
        let centre = Point {
            x: f64::from(window.rectangle.x) + f64::from(window.rectangle.width) / 2.0,
            y: f64::from(window.rectangle.y) + f64::from(window.rectangle.height) / 2.0,
        };
        let (output, _) = outputs
            .iter()
            .find(|(_, area)| area.contains(centre))
            .or_else(|| {
                outputs
                    .iter()
                    .find(|(_, area)| area.contains(state.pointer))
            })
            .unwrap_or(&outputs[0])
            .clone();
        // Beside the window placed just before it in this same answer, so a
        // desktop switched to scrolling keeps its windows' order; otherwise
        // beside the focused window, where the person is working.
        let after = placed_after
            .get(&(desktop, output.clone()))
            .copied()
            .or(focused);
        match strips
            .iter_mut()
            .find(|strip| strip.desktop == desktop && strip.output == output)
        {
            Some(strip) => {
                let at = after
                    .and_then(|after| {
                        strip
                            .columns
                            .iter()
                            .position(|column| column.window == after)
                    })
                    .map_or(strip.columns.len(), |index| index + 1);
                strip.columns.insert(at, column);
            }
            None => strips.push(ScrollStrip {
                desktop,
                output: output.clone(),
                columns: vec![column],
                first: 0,
            }),
        }
        placed_after.insert((desktop, output), column.window);
        free.entry(column.window)
            .or_insert_with(|| placement_before(state, &window));
    }
    let generation = generation_state(state);
    let carried = |window: u64| {
        generation.drag.is_some_and(|drag| drag.window == window)
            || generation
                .pending_drag
                .is_some_and(|drag| drag.window == window)
    };
    for strip in &mut strips {
        let Some((_, area)) = outputs.iter().find(|(name, _)| *name == strip.output) else {
            continue;
        };
        let area = *area;
        if let Some(column) = focused.and_then(|focused| {
            strip
                .columns
                .iter()
                .position(|column| column.window == focused)
        }) {
            bring_into_view(strip, area, column);
        }
        let visible = visible_columns(strip, area);
        let mut x = area.x;
        for (index, column) in strip.columns.iter().enumerate() {
            let Some(entry_index) = state
                .windows
                .iter()
                .position(|entry| entry.id == column.window)
            else {
                continue;
            };
            let in_sight = visible.contains(&index);
            let shows = shows_when_in_sight(state, column.window);
            let entry = &mut state.windows[entry_index];
            // A preview from the bar shows what it shows until it ends.
            if shows && generation.peek.is_none() {
                entry.presentation.shown = in_sight;
            }
            if !in_sight {
                continue;
            }
            let width = column_width(area, *column);
            let tile = Rect {
                x,
                y: area.y,
                width,
                height: area.height,
            };
            x += width;
            if carried(column.window) || entry.presentation.fullscreen {
                continue;
            }
            let ((_, max_width), (_, max_height)) =
                window_size_bounds(entry.size_limits, entry.presentation.frame, tile);
            let fitted_width = tile.width.min(max_width);
            let fitted_height = tile.height.min(max_height);
            entry.rectangle = Rect {
                x: tile.x + (tile.width - fitted_width) / 2,
                y: tile.y + (tile.height - fitted_height) / 2,
                width: fitted_width,
                height: fitted_height,
            };
            entry.presentation.maximized = false;
        }
    }
    let generation = generation_state(state);
    if generation.strips != strips
        || generation.tiled_from != free
        || generation.floating != floating
    {
        update_generation_state(state, |generation| {
            generation.strips = strips;
            generation.tiled_from = free;
            generation.floating = floating;
        });
    }
}

pub(super) fn scroll_neighbour(
    state: &DesktopState,
    window: u64,
    direction: ArrowDirection,
) -> Option<u64> {
    let (strip, column) = column_of(state, window)?;
    let columns = &generation_state(state).strips[strip].columns;
    let next = match direction {
        ArrowDirection::Left => column.checked_sub(1)?,
        ArrowDirection::Right => column + 1,
        ArrowDirection::Up | ArrowDirection::Down => return None,
    };
    columns.get(next).map(|column| column.window)
}

pub(super) fn reach_column(state: &mut DesktopState, window: u64) {
    if let Some(entry) = state.windows.iter_mut().find(|entry| entry.id == window) {
        entry.presentation.shown = true;
    }
    focus_and_raise(state, window);
    settle_tiling(state);
}

/// A scrolling column's width, out of [`TILE_SHARE_SCALE`].
pub(super) fn column_share(state: &DesktopState, window: u64) -> Option<u32> {
    let (strip, column) = column_of(state, window)?;
    Some(generation_state(state).strips[strip].columns[column].width)
}

pub(super) fn set_column_share(state: &mut DesktopState, window: u64, width: u32) {
    let Some((strip, column)) = column_of(state, window) else {
        return;
    };
    update_generation_state(state, |generation| {
        generation.strips[strip].columns[column].width = width.clamp(1, TILE_SHARE_SCALE);
    });
    settle_tiling(state);
}

pub(super) fn step_column_share(current: u32, wider: bool) -> u32 {
    if wider {
        COLUMN_WIDTHS
            .iter()
            .copied()
            .find(|width| *width > current)
            .unwrap_or(current)
    } else {
        COLUMN_WIDTHS
            .iter()
            .rev()
            .copied()
            .find(|width| *width < current)
            .unwrap_or(current)
    }
}

pub(super) fn push_scroll_edge_marks(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let generation = generation_state(state);
    for strip in generation.strips.iter().filter(|strip| {
        usize::from(strip.desktop) == generation.desktop_shown_on(Some(&strip.output))
    }) {
        let Some(index) =
            (0..state.outputs.len()).find(|index| output_name(state, *index) == strip.output)
        else {
            continue;
        };
        let Some(output) = shell_outputs(state).get(index).copied() else {
            continue;
        };
        let area = work_area(output);
        let visible = visible_columns(strip, area);
        let grid = OutputGrid::of(state, index);
        let mark = SCROLL_EDGE_MARK.min(area.width);
        if visible.start > 0 {
            push_window_snap_preview_on(
                elements,
                grid,
                Rect {
                    width: mark,
                    ..area
                },
            );
        }
        if visible.end < strip.columns.len() {
            push_window_snap_preview_on(
                elements,
                grid,
                Rect {
                    x: area.right() - mark,
                    width: mark,
                    ..area
                },
            );
        }
    }
}

const SCROLL_EDGE_MARK: i32 = 4;

pub(super) fn validate_tiling(generation: &GenerationState) -> Result<()> {
    fn shares_valid(node: &TileNode) -> bool {
        match node {
            TileNode::Window(_) => true,
            TileNode::Split {
                share,
                first,
                second,
                ..
            } => {
                (1..TILE_SHARE_SCALE).contains(share) && shares_valid(first) && shares_valid(second)
            }
        }
    }
    if generation.tiles.len() > MAX_TILE_TREES {
        bail!("window tiles exceed their bound");
    }
    let mut seen = BTreeSet::new();
    for (index, tree) in generation.tiles.iter().enumerate() {
        if usize::from(tree.desktop) >= VIRTUAL_DESKTOP_COUNT
            || tree.root.depth() > MAX_TILE_DEPTH
            || !shares_valid(&tree.root)
            || generation.tiles[..index]
                .iter()
                .any(|other| other.desktop == tree.desktop && other.output == tree.output)
        {
            bail!("window tiles are malformed");
        }
        let mut windows = Vec::new();
        tree.root.windows(&mut windows);
        for window in windows {
            if !seen.insert(window) {
                bail!("a window stands in two tiles");
            }
        }
    }
    if generation.strips.len() > MAX_TILE_TREES {
        bail!("scrolling strips exceed their bound");
    }
    for (index, strip) in generation.strips.iter().enumerate() {
        if usize::from(strip.desktop) >= VIRTUAL_DESKTOP_COUNT
            || strip.columns.is_empty()
            || strip.first >= strip.columns.len()
            || strip
                .columns
                .iter()
                .any(|column| !(1..=TILE_SHARE_SCALE).contains(&column.width))
            || generation.strips[..index]
                .iter()
                .any(|other| other.desktop == strip.desktop && other.output == strip.output)
        {
            bail!("a scrolling strip is malformed");
        }
        for column in &strip.columns {
            if !seen.insert(column.window) {
                bail!("a window stands in two places at once");
            }
        }
    }
    if seen.len() > MAX_TILED_WINDOWS {
        bail!("window tiles exceed their bound");
    }
    Ok(())
}

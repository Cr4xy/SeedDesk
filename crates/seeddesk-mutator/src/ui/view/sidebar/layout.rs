use super::*;
#[cfg(test)]
use crate::themed_text;
use crate::{themed, themed_metric};

/// Minimum sidebar width that still fits a row's status disc, hover control, distinguishable title,
/// and rename field.
pub(crate) const MIN_SIDEBAR_WIDTH: i32 = 168;
pub(crate) const MAX_SIDEBAR_WIDTH: i32 = 560;
/// Minimum content width keeping conversation, header controls, and input on-screen; narrower
/// windows clamp the sidebar to MIN_SIDEBAR_WIDTH while preserving the user's preferred width
/// across resizes.
pub(in crate::ui::view) const MIN_CONTENT_WIDTH: i32 = 360;
/// How far either side of the divider a press takes hold of it. The line
/// itself is one pixel, which is nothing to aim at, so the band around it is
/// what the pointer actually reaches for.
const SIDEBAR_DIVIDER_GRAB: i32 = 4;
pub(crate) const SIDEBAR_PADDING: i32 = 14;
pub(crate) const NEW_CHAT_TOP: i32 = 18;
pub(crate) fn new_chat_height() -> i32 {
    themed_metric(|spacing| spacing.sidebar.new_chat_height)
}
pub(crate) const SIDEBAR_BUTTON_LABEL_INSET: i32 = 18;
pub(crate) fn new_app_top() -> i32 {
    NEW_CHAT_TOP + new_chat_height() + 8
}
pub(crate) fn new_app_height() -> i32 {
    themed_metric(|spacing| spacing.sidebar.new_app_height)
}
/// Trailing inset for the low-disk-space '!' inside New Chat/New App; matches
/// SIDEBAR_BUTTON_LABEL_INSET so the label and warning align symmetrically.
pub(in crate::ui::view) const WORKSPACE_SPACE_SIGN_INSET: i32 = SIDEBAR_BUTTON_LABEL_INSET;
/// Minimum gap kept between the button label (truncated if needed) and the low-disk '!' sign so the
/// '!' is not read as part of the label.
pub(in crate::ui::view) const WORKSPACE_SPACE_SIGN_GAP: i32 = 8;
/// Height of the pinned Flake hunt / Release Gate row; kept out of the scrollable chat list so
/// status rows are not mistaken for chats.
pub(crate) fn manager_row_height() -> i32 {
    themed_metric(|spacing| spacing.sidebar.manager_row_height)
}
pub(crate) const MANAGER_ROW_BOTTOM_GAP: i32 = 12;
pub(crate) const MANAGER_ROW_INSET: i32 = 12;
pub(crate) const MANAGER_ROW_END_GAP: i32 = 8;
pub(crate) const MANAGER_ROW_DISC: i32 = 9;
pub(crate) const MANAGER_ROW_DISC_GAP: i32 = 5;
#[cfg(test)]
pub(crate) fn manager_row_label_size() -> f32 {
    themed_text(|typography| typography.sidebar.manager_row_label)
}
#[cfg(test)]
pub(crate) fn manager_row_status_size() -> f32 {
    themed_text(|typography| typography.sidebar.manager_row_status)
}
pub(crate) fn manager_row_label_room(button: Area) -> i32 {
    button.width - MANAGER_ROW_INSET - MANAGER_ROW_END_GAP
}
pub(crate) fn manager_row_status_room(button: Area) -> i32 {
    manager_row_label_room(button) - MANAGER_ROW_DISC - MANAGER_ROW_DISC_GAP
}
/// What Merge Manager's button is called, longest first: its whole
/// name where the sidebar is wide enough, and the word a reader knows it by
/// where it is not, rather than a name cut off mid-word.
pub(crate) const MERGE_MANAGER_BUTTON_LABELS: [&str; 2] = ["Merge Manager", "Manager"];
pub(crate) fn chat_list_top(maintainer: bool) -> i32 {
    wishlist_top(maintainer) + wishlist_height() + 18
}
pub(crate) fn chat_row_height() -> i32 {
    themed_metric(|spacing| spacing.sidebar.chat_row_height)
}
pub(crate) const CHAT_ROW_GAP: i32 = 7;
const ARCHIVE_WORKSPACE_FILTER_INSET: i32 = 6;
/// Single source of truth for bottom-pinned height (usage panel, manager rows, Archive, gaps),
/// shared by row capacity, scrollbar, and pinned placement.
fn sidebar_bottom_furniture() -> i32 {
    let theme = mutator_theme();
    let spacing = &theme.spacing().sidebar;
    let manager_height = theme.metric(spacing.manager_row_height);
    base_usage_panel_height()
        + USAGE_PANEL_BOTTOM_GAP
        + manager_height
        + crate::RELEASE_GATE_ROW_GAP
        + manager_height
        + MANAGER_ROW_BOTTOM_GAP
        + theme.metric(spacing.archive_row_height)
        + CHAT_ROW_GAP
}
/// Outset of a group bracket painted behind rows so its color fills row gaps; omitted for sole
/// visible survivors and clipped to the list from true first to last row.
pub(crate) const CHAT_GROUP_INSET: i32 = 3;
/// Group bracket palette; deliberately avoids backend/model accent colors so brackets never imply
/// which model answers a chat.
pub(crate) fn chat_group_colors() -> [Color; 6] {
    let theme = mutator_theme();
    let sidebar = &theme.palette().sidebar;
    [
        theme.color(sidebar.group_1),
        theme.color(sidebar.group_2),
        theme.color(sidebar.group_3),
        theme.color(sidebar.group_4),
        theme.color(sidebar.group_5),
        theme.color(sidebar.group_6),
    ]
}
/// Lineage thread width in the left margin; unlike group brackets, lineage is purely visual and
/// does not couple dragging, ordering, archiving, or selection.
const CHAT_LINEAGE_THREAD: i32 = 3;
/// X offsets for the two left-margin lineage lanes; margin only fits two, so 3+ overlapping
/// descents share a lane and rely on row marks to disambiguate.
pub(crate) const CHAT_LINEAGE_LANES: [i32; 2] = [2, 9];
/// The mark a prepared chat carries at the left edge of its own row, where
/// the thread reaches it. It stands clear of the status disc, the rename
/// field, and the title, so a descent costs a row none of its room.
pub(crate) const CHAT_LINEAGE_TAB: i32 = 7;
/// How tall that mark grows on the row of the chat the others were prepared
/// from. One end of a thread being a bar and the others being dots is what
/// says which chat did the preparing, without a word or a color meaning it.
pub(crate) const CHAT_LINEAGE_TRUNK: i32 = 22;
/// Single pale neutral color used for all lineage threads; deliberately disjoint from
/// chat_group_colors() so threads are never mistaken for group brackets.
pub(crate) fn chat_lineage_color() -> Color {
    themed(|palette| palette.sidebar.chat_lineage)
}
pub(crate) fn sidebar_chat_capacity(height: u32, maintainer: bool) -> usize {
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let available = height
        .saturating_sub(chat_list_top(maintainer))
        .saturating_sub(SIDEBAR_PADDING)
        .saturating_sub(sidebar_bottom_furniture());
    usize::try_from(
        available
            .saturating_add(CHAT_ROW_GAP)
            .checked_div(chat_row_height() + CHAT_ROW_GAP)
            .unwrap_or(0)
            .max(0),
    )
    .unwrap_or(0)
}

/// Clamps first_visible to the max valid scroll offset; prevents an empty gap when a window
/// scrolled to the bottom is resized taller or maximized.
pub(crate) fn clamped_sidebar_first_visible(
    first_visible: usize,
    listed: usize,
    height: u32,
    maintainer: bool,
) -> usize {
    let maximum = listed.saturating_sub(sidebar_chat_capacity(height, maintainer));
    first_visible.min(maximum)
}

/// Computes the chat-list scrollbar rect over the row-capacity span, indexing the current view's
/// listed rows (matching first_visible) rather than all stored chats.
pub(crate) fn chat_list_scrollbar(
    sidebar: i32,
    height: i32,
    listed: usize,
    first_visible: usize,
    maintainer: bool,
) -> Scrollbar {
    Scrollbar {
        x: sidebar - scrollbar_width() - 4,
        track_top: chat_list_top(maintainer),
        track_height: height
            .saturating_sub(chat_list_top(maintainer))
            .saturating_sub(SIDEBAR_PADDING)
            .saturating_sub(sidebar_bottom_furniture()),
        total: i64::try_from(listed).unwrap_or(i64::MAX),
        visible: i64::try_from(sidebar_chat_capacity(
            u32::try_from(height).unwrap_or(u32::MAX),
            maintainer,
        ))
        .unwrap_or(i64::MAX),
        offset: i64::try_from(first_visible).unwrap_or(i64::MAX),
    }
}

/// Returns stable input positions for visible rows (tuple: archived, deleting, has_workspace,
/// created_at, id), excluding deleting chats; sorts Archive by (created_at, id) (filtered by
/// workspaces_only) and preserves order otherwise. Selection/rename index these positions, not
/// rows.
pub(crate) fn visible_chat_positions<'a>(
    states: impl Iterator<Item = (bool, bool, bool, u64, &'a str)>,
    archive_open: bool,
    workspaces_only: bool,
) -> Vec<usize> {
    let mut visible: Vec<_> = states
        .enumerate()
        .filter(|(_, (is_archived, deleting, workspace_present, _, _))| {
            !*deleting
                && *is_archived == archive_open
                && (!archive_open || !workspaces_only || *workspace_present)
        })
        .map(|(position, (_, _, _, created_unix_ms, identity))| {
            (position, created_unix_ms, identity)
        })
        .collect();
    if archive_open {
        visible.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.2.cmp(right.2)));
    }
    visible
        .into_iter()
        .map(|(position, _, _)| position)
        .collect()
}

/// Selects the next chat for Alt+Up/Down in drawn listed order (returning None at ends); if active
/// is hidden in the other view, enters from the end matching the direction.
pub(crate) fn stepped_chat_selection(listed: &[usize], active: usize, down: bool) -> Option<usize> {
    let row = match listed.iter().position(|position| *position == active) {
        Some(row) if down => row.saturating_add(1).min(listed.len().saturating_sub(1)),
        Some(row) => row.saturating_sub(1),
        None if down => 0,
        None => listed.len().saturating_sub(1),
    };
    listed
        .get(row)
        .copied()
        .filter(|position| *position != active)
}

pub(crate) fn closed_up_chat_count(listed: usize, carried: usize) -> usize {
    listed.saturating_sub(carried.max(1)).saturating_add(1)
}

/// Maps dragged top y to the target closed-up row index (which equals the final index for the first
/// carried chat), clamping to visible on-screen rows away from top buttons and bottom pinned rows.
pub(crate) fn chat_drop_row(
    top: f64,
    first_visible: usize,
    listed: usize,
    capacity: usize,
    maintainer: bool,
) -> usize {
    let stride = f64::from(chat_row_height() + CHAT_ROW_GAP);
    let slot = ((top - f64::from(chat_list_top(maintainer))) / stride).round();
    let row = if slot.is_finite() { slot } else { 0.0 };
    let row = usize::try_from(row.max(0.0) as i64)
        .unwrap_or(0)
        .min(capacity.saturating_sub(1));
    first_visible
        .saturating_add(row)
        .min(listed.saturating_sub(1))
}

/// Clamps the dragged stack's y coordinate within the visible chat-list span (rows visible rows) so
/// it never overlaps top buttons or pinned bottom rows.
pub(crate) fn dragged_row_top(top: f64, rows: usize, maintainer: bool) -> i32 {
    let last = i32::try_from(rows.saturating_sub(1))
        .unwrap_or(i32::MAX)
        .saturating_mul(chat_row_height() + CHAT_ROW_GAP)
        .saturating_add(chat_list_top(maintainer));
    let top = if top.is_finite() { top } else { 0.0 };
    (top.round() as i32).clamp(
        chat_list_top(maintainer),
        last.max(chat_list_top(maintainer)),
    )
}

/// Updates first_visible during a drag scroll; scrolling down never pulls back past rows already
/// scrolled off even when the closed-up list is shorter than capacity.
pub(crate) fn closed_up_scroll(first: usize, rows: i32, listed: usize, capacity: usize) -> usize {
    if rows.is_negative() {
        first.saturating_sub(rows.unsigned_abs() as usize)
    } else {
        first
            .saturating_add(rows as usize)
            .min(listed.saturating_sub(capacity))
            .max(first)
    }
}

/// Hashes group id deterministically so a group keeps the same arbitrary distinguishing color
/// across windows and restarts.
pub(crate) fn chat_group_color(group: &str) -> Color {
    let mixed = group.bytes().fold(0_u32, |mixed, byte| {
        mixed.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    chat_group_colors()[mixed as usize % chat_group_colors().len()]
}

/// Computes row ranges and colors for visible groups (short depths default to top level); spans
/// nested coordinator children under group members and omits single-row groups.
pub(crate) fn chat_group_runs(
    rows: &[Option<&str>],
    depths: &[usize],
) -> Vec<(Range<usize>, Color)> {
    let depth = |row: usize| depths.get(row).copied().unwrap_or(0);
    let mut runs: Vec<(Range<usize>, Color)> = Vec::new();
    let mut row = 0;
    while row < rows.len() {
        let Some(group) = rows[row] else {
            row += 1;
            continue;
        };
        let level = depth(row);
        let mut members = 1;
        let mut end = row + 1;
        while end < rows.len() {
            let under = depth(end) > level;
            let member = rows[end] == Some(group) && depth(end) == level;
            if !under && !member {
                break;
            }
            members += usize::from(member);
            end += 1;
        }
        if members > 1 {
            runs.push((row..end, chat_group_color(group)));
        }
        row = end;
    }
    runs
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatLineageRail {
    pub(crate) parent_row: usize,
    pub(crate) child_rows: Vec<usize>,
    pub(crate) lane: usize,
}

impl ChatLineageRail {
    /// Inclusive (min, max) row span; child chats may be dragged above their parent, so threads can
    /// run in either direction.
    pub(crate) fn span(&self) -> (usize, usize) {
        self.child_rows
            .iter()
            .fold((self.parent_row, self.parent_row), |(first, last), &row| {
                (first.min(row), last.max(row))
            })
    }
}

/// Builds lineage rails from visible rows (None = dragged slot); requires both parent and child
/// visible and assigns distinct lanes to overlapping chains up to the lane cap.
pub(in crate::ui::view) fn chat_lineage_rails(
    rows: &[Option<(&str, Option<&str>)>],
) -> Vec<ChatLineageRail> {
    let mut rails: Vec<ChatLineageRail> = Vec::new();
    for (row, listed) in rows.iter().enumerate() {
        let Some((_, Some(parent))) = listed else {
            continue;
        };
        let Some(parent_row) = rows
            .iter()
            .position(|listed| matches!(listed, Some((identity, _)) if identity == parent))
        else {
            continue;
        };
        // The store already refuses a marker naming its own chat. Refusing
        // it here as well is what lets the drawing below assume a thread has
        // two ends, whatever it is handed.
        if parent_row == row {
            continue;
        }
        match rails.iter_mut().find(|rail| rail.parent_row == parent_row) {
            Some(rail) => rail.child_rows.push(row),
            None => rails.push(ChatLineageRail {
                parent_row,
                child_rows: vec![row],
                lane: 0,
            }),
        }
    }
    rails.sort_by_key(ChatLineageRail::span);
    let mut lane_reached: [Option<usize>; CHAT_LINEAGE_LANES.len()] =
        [None; CHAT_LINEAGE_LANES.len()];
    for (index, rail) in rails.iter_mut().enumerate() {
        let (first, last) = rail.span();
        rail.lane = lane_reached
            .iter()
            .position(|reached| reached.is_none_or(|reached| reached < first))
            .unwrap_or(index % CHAT_LINEAGE_LANES.len());
        lane_reached[rail.lane] =
            Some(lane_reached[rail.lane].map_or(last, |reached| reached.max(last)));
    }
    rails
}

/// How much room a descent's bar leaves the triangle of a row that folds
/// chats away, above and below it, so the two never touch.
const CHAT_LINEAGE_TOGGLE_CLEARANCE: i32 = 2;

/// Renders lineage rails clipped to the chat list, extending arms across tree indents; draws marks
/// in passes so parent bars override dots and split around fold triangles (omitting dots on fold
/// rows).
pub(crate) fn render_chat_lineage_rails(
    canvas: &mut Canvas<'_>,
    height: i32,
    rails: &[ChatLineageRail],
    trees: &[ChatRowTree],
    first_visible: usize,
    maintainer: bool,
) {
    let capacity = i32::try_from(sidebar_chat_capacity(
        u32::try_from(height).unwrap_or(u32::MAX),
        maintainer,
    ))
    .unwrap_or(i32::MAX);
    let list_bottom = chat_list_top(maintainer)
        .saturating_add(capacity.saturating_mul(chat_row_height() + CHAT_ROW_GAP))
        .saturating_sub(CHAT_ROW_GAP);
    let center = |row: usize| {
        chat_list_row_top(row, first_visible, maintainer).saturating_add(chat_row_height() / 2)
    };
    let tree = |row: usize| trees.get(row).copied().unwrap_or_default();
    let edge = |row: usize| SIDEBAR_PADDING.saturating_add(tree(row).indent);
    let folds = |row: usize| tree(row).folds.is_some();
    let lineage_color = chat_lineage_color();
    let list_top = chat_list_top(maintainer);
    let mut piece = |x: i32, y: i32, width: i32, height: i32, radius: i32| {
        rounded_rect_clipped(
            canvas,
            x,
            y,
            width,
            height,
            radius,
            lineage_color,
            list_top,
            list_bottom,
        );
    };
    for rail in rails {
        let lane = CHAT_LINEAGE_LANES[rail.lane % CHAT_LINEAGE_LANES.len()];
        let (first, last) = rail.span();
        let (top, bottom) = (center(first), center(last));
        piece(
            lane,
            top.saturating_sub(CHAT_LINEAGE_THREAD / 2),
            CHAT_LINEAGE_THREAD,
            bottom
                .saturating_sub(top)
                .saturating_add(CHAT_LINEAGE_THREAD),
            0,
        );
        for row in rail.child_rows.iter().copied().chain([rail.parent_row]) {
            piece(
                lane,
                center(row).saturating_sub(CHAT_LINEAGE_THREAD / 2),
                edge(row).saturating_sub(lane),
                CHAT_LINEAGE_THREAD,
                0,
            );
        }
    }
    for row in rails.iter().flat_map(|rail| &rail.child_rows) {
        if folds(*row) {
            continue;
        }
        piece(
            edge(*row),
            center(*row).saturating_sub(CHAT_LINEAGE_TAB / 2),
            CHAT_LINEAGE_TAB,
            CHAT_LINEAGE_TAB,
            CHAT_LINEAGE_TAB / 2,
        );
    }
    for rail in rails {
        let (x, middle) = (edge(rail.parent_row), center(rail.parent_row));
        let top = middle.saturating_sub(CHAT_LINEAGE_TRUNK / 2);
        if !folds(rail.parent_row) {
            piece(
                x,
                top,
                CHAT_LINEAGE_TAB,
                CHAT_LINEAGE_TRUNK,
                CHAT_LINEAGE_TAB / 2,
            );
            continue;
        }
        let clear = chat_tree_toggle_reach().saturating_add(CHAT_LINEAGE_TOGGLE_CLEARANCE);
        let cap = (CHAT_LINEAGE_TRUNK / 2).saturating_sub(clear);
        if cap > 0 {
            for y in [top, middle.saturating_add(clear)] {
                piece(x, y, CHAT_LINEAGE_TAB, cap, CHAT_LINEAGE_TAB / 2);
            }
        }
    }
}

/// Right-margin inset (between rows and scrollbar, opposite lineage) for transient landing-wait
/// rails; all waits share one lane, with bars on parked chats and dots on targets clear of hover
/// controls.
pub(crate) const CHAT_WAIT_LANE_INSET: i32 = 1;
/// The lavender the status line of a waiting chat is written in, because a
/// wait is waiting on purpose rather than a fault.
#[cfg(test)]
pub(crate) fn chat_wait_color() -> Color {
    themed(|palette| palette.sidebar.chat_wait)
}

pub(crate) fn chat_wait_lane(sidebar_width: i32) -> i32 {
    sidebar_width - SIDEBAR_PADDING + CHAT_WAIT_LANE_INSET
}

/// One wait as the sidebar draws it: the row the chat whose agent is parked
/// stands on, and each row a chat it waits for stands on with whether that
/// chat's work has landed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatWaitRail {
    pub(crate) waiter_row: usize,
    pub(crate) waited_rows: Vec<(usize, bool)>,
}

impl ChatWaitRail {
    #[cfg(test)]
    pub(crate) fn span(&self) -> (usize, usize) {
        self.waited_rows.iter().fold(
            (self.waiter_row, self.waiter_row),
            |(first, last), &(row, _)| (first.min(row), last.max(row)),
        )
    }
}

/// Builds landing-wait rails for parked waits where both waiter and waited chats are visible in
/// rows (None = dragged slot).
pub(in crate::ui::view) fn chat_wait_rails(
    rows: &[Option<(&str, Option<&crate::landing_wait::LandingWaitWire>)>],
) -> Vec<ChatWaitRail> {
    rows.iter()
        .enumerate()
        .filter_map(|(waiter_row, listed)| {
            let (identity, Some(wait)) = (*listed)? else {
                return None;
            };
            if !wait.parked {
                return None;
            }
            let waited_rows: Vec<(usize, bool)> = wait
                .chats
                .iter()
                .filter(|waited| waited.chat != identity)
                .filter_map(|waited| {
                    rows.iter()
                        .position(
                            |listed| matches!(listed, Some((other, _)) if *other == waited.chat),
                        )
                        .map(|row| (row, waited.landed.is_some()))
                })
                .collect();
            (!waited_rows.is_empty()).then_some(ChatWaitRail {
                waiter_row,
                waited_rows,
            })
        })
        .collect()
}

/// Renders wait rails clipped to the chat list, drawing active unlanded threads over dimmed landed
/// ones (bar on waiter, dots on targets).
pub(crate) fn render_chat_wait_rails(
    canvas: &mut Canvas<'_>,
    sidebar_width: i32,
    height: i32,
    rails: &[ChatWaitRail],
    first_visible: usize,
    maintainer: bool,
) {
    if rails.is_empty() {
        return;
    }
    let capacity = i32::try_from(sidebar_chat_capacity(
        u32::try_from(height).unwrap_or(u32::MAX),
        maintainer,
    ))
    .unwrap_or(i32::MAX);
    let list_bottom = chat_list_top(maintainer)
        .saturating_add(capacity.saturating_mul(chat_row_height() + CHAT_ROW_GAP))
        .saturating_sub(CHAT_ROW_GAP);
    let center = |row: usize| {
        chat_list_row_top(row, first_visible, maintainer).saturating_add(chat_row_height() / 2)
    };
    let lane = chat_wait_lane(sidebar_width);
    let row_edge = sidebar_width - SIDEBAR_PADDING;
    let mark = row_edge - CHAT_LINEAGE_TAB;
    let theme = mutator_theme();
    let wait_color = theme.color(theme.palette().sidebar.chat_wait);
    let wait_landed_color = theme.color(theme.palette().sidebar.chat_wait_landed);
    let list_top = chat_list_top(maintainer);
    let mut piece = |x: i32, y: i32, width: i32, height: i32, radius: i32, color: Color| {
        rounded_rect_clipped(
            canvas,
            x,
            y,
            width,
            height,
            radius,
            color,
            list_top,
            list_bottom,
        );
    };
    for landed in [true, false] {
        let color = if landed {
            wait_landed_color
        } else {
            wait_color
        };
        for rail in rails {
            for &(row, _) in rail.waited_rows.iter().filter(|(_, was)| *was == landed) {
                let (top, bottom) = (
                    center(rail.waiter_row.min(row)),
                    center(rail.waiter_row.max(row)),
                );
                piece(
                    lane,
                    top.saturating_sub(CHAT_LINEAGE_THREAD / 2),
                    CHAT_LINEAGE_THREAD,
                    bottom
                        .saturating_sub(top)
                        .saturating_add(CHAT_LINEAGE_THREAD),
                    0,
                    color,
                );
                piece(
                    row_edge,
                    center(row).saturating_sub(CHAT_LINEAGE_THREAD / 2),
                    lane + CHAT_LINEAGE_THREAD - row_edge,
                    CHAT_LINEAGE_THREAD,
                    0,
                    color,
                );
                piece(
                    mark,
                    center(row).saturating_sub(CHAT_LINEAGE_TAB / 2),
                    CHAT_LINEAGE_TAB,
                    CHAT_LINEAGE_TAB,
                    CHAT_LINEAGE_TAB / 2,
                    color,
                );
            }
        }
    }
    for rail in rails {
        piece(
            row_edge,
            center(rail.waiter_row).saturating_sub(CHAT_LINEAGE_THREAD / 2),
            lane + CHAT_LINEAGE_THREAD - row_edge,
            CHAT_LINEAGE_THREAD,
            0,
            wait_color,
        );
        piece(
            mark,
            center(rail.waiter_row).saturating_sub(CHAT_LINEAGE_TRUNK / 2),
            CHAT_LINEAGE_TAB,
            CHAT_LINEAGE_TRUNK,
            CHAT_LINEAGE_TAB / 2,
            wait_color,
        );
    }
}

pub(crate) fn new_chat_button_area(sidebar: i32) -> Area {
    Area {
        x: SIDEBAR_PADDING,
        y: NEW_CHAT_TOP,
        width: sidebar - SIDEBAR_PADDING * 2,
        height: new_chat_height(),
    }
}

pub(crate) fn new_app_button_area(sidebar: i32) -> Area {
    Area {
        x: SIDEBAR_PADDING,
        y: new_app_top(),
        width: sidebar - SIDEBAR_PADDING * 2,
        height: new_app_height(),
    }
}

const REVIEW_PR_ROW_GAP: i32 = 8;

/// Full-width area for Review PR… (Maintainer Mode only); given its own row because New App and
/// Review PR… do not both fit side-by-side at default width.
pub(crate) fn review_pr_button_area(sidebar: i32) -> Area {
    Area {
        y: new_app_top() + new_app_height() + REVIEW_PR_ROW_GAP,
        ..new_app_button_area(sidebar)
    }
}

pub(crate) fn sidebar_row_halves(row: Area) -> [Area; 2] {
    let gap = 8;
    let half = (row.width - gap) / 2;
    [
        Area { width: half, ..row },
        Area {
            x: row.x + half + gap,
            width: row.width - half - gap,
            ..row
        },
    ]
}

/// What a half-row sidebar button says: the first of its names, longest first,
/// that fits the room, and its last and shortest where none does, rather than
/// a name cut off mid-word.
pub(crate) use seeddesk_mutator_paint::sidebar_button_label;

/// The sidebar row Flake hunt shares with Release Gate, pinned directly above
/// the Archive row. Short windows put Release Gate beside Archive instead,
/// leaving this row's trailing half to Merge Manager.
pub(crate) fn manager_row_area(sidebar: i32, height: u32) -> Area {
    let archive = archive_toggle_area(sidebar, height, true);
    Area {
        x: SIDEBAR_PADDING,
        y: archive
            .y
            .saturating_sub(MANAGER_ROW_BOTTOM_GAP + manager_row_height()),
        width: sidebar - SIDEBAR_PADDING * 2,
        height: manager_row_height(),
    }
}

/// Flake hunt's share of its row, the leading half. It stands only in
/// Maintainer Mode.
pub(crate) fn flake_hunt_button_area(sidebar: i32, height: u32) -> Area {
    sidebar_row_halves(manager_row_area(sidebar, height))[0]
}

/// What Release Gate's button says where its whole name does not fit. The "R"
/// keeps it apart from the gates a chat runs.
pub(crate) const RELEASE_GATE_SHORT_LABEL: &str = "R-Gate";

pub(crate) const RELEASE_GATE_OWN_ROW_FROM: u32 = 540;

pub(crate) const RELEASE_GATE_SQUARE_GAP: i32 = 8;

pub(crate) const RELEASE_GATE_ROW_GAP: i32 = 8;

pub(crate) fn release_gate_shares_the_archive_row(height: u32) -> bool {
    height < RELEASE_GATE_OWN_ROW_FROM
}

/// Trailing half of Flake hunt's row, or a trailing square on the Archive row in short windows
/// (Maintainer Mode only).
pub(crate) fn release_gate_row_area(sidebar: i32, height: u32) -> Area {
    if release_gate_shares_the_archive_row(height) {
        let archive = archive_toggle_area(sidebar, height, true);
        let side = archive.height;
        return Area {
            x: archive.x + archive.width + RELEASE_GATE_SQUARE_GAP,
            y: archive.y,
            width: side,
            height: side,
        };
    }
    sidebar_row_halves(manager_row_area(sidebar, height))[1]
}

pub(crate) fn pinned_rows_top(sidebar: i32, height: u32, maintainer: bool) -> i32 {
    merge_manager_button_area(sidebar, height, maintainer).y
}

/// Merge Manager spans the sidebar above Flake hunt and Release Gate. Short
/// windows keep it beside Flake hunt while Release Gate shares Archive. While
/// Maintainer Mode is off neither is there, and it takes their row alone.
pub(crate) fn merge_manager_button_area(sidebar: i32, height: u32, maintainer: bool) -> Area {
    let row = manager_row_area(sidebar, height);
    if !maintainer {
        row
    } else if crate::release_gate_shares_the_archive_row(height) {
        sidebar_row_halves(row)[1]
    } else {
        Area {
            y: row
                .y
                .saturating_sub(crate::RELEASE_GATE_ROW_GAP + manager_row_height()),
            ..row
        }
    }
}

pub(crate) fn archive_toggle_area(sidebar: i32, height: u32, maintainer: bool) -> Area {
    let shared = maintainer && crate::release_gate_shares_the_archive_row(height);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let width = sidebar - SIDEBAR_PADDING * 2;
    let row_height = themed_metric(|spacing| spacing.sidebar.archive_row_height);
    Area {
        x: SIDEBAR_PADDING,
        y: height.saturating_sub(SIDEBAR_PADDING + row_height),
        width: if shared {
            width - row_height - crate::RELEASE_GATE_SQUARE_GAP
        } else {
            width
        },
        height: row_height,
    }
}

/// The compact `! only` filter inside the open Archive row. It is inset from
/// the row card so its independent action is visible before the pointer ever
/// reaches it.
pub(crate) fn archive_workspace_filter_area(sidebar: i32, height: u32, maintainer: bool) -> Area {
    let archive = archive_toggle_area(sidebar, height, maintainer);
    let filter_width = themed_metric(|spacing| spacing.sidebar.archive_workspace_filter_width);
    Area {
        x: archive
            .x
            .saturating_add(archive.width)
            .saturating_sub(ARCHIVE_WORKSPACE_FILTER_INSET + filter_width),
        y: archive.y.saturating_add(ARCHIVE_WORKSPACE_FILTER_INSET),
        width: filter_width,
        height: archive
            .height
            .saturating_sub(ARCHIVE_WORKSPACE_FILTER_INSET * 2),
    }
}

/// The filter's forgiving click band, from the midpoint between the Archive
/// label and its drawn pill through the card's right edge. Together with the
/// list toggle area it partitions the whole Archive row into rectangles.
pub(crate) fn archive_workspace_filter_band(sidebar: i32, height: u32, maintainer: bool) -> Area {
    let archive = archive_toggle_area(sidebar, height, maintainer);
    let filter = archive_workspace_filter_area(sidebar, height, maintainer);
    let x = filter.x.saturating_sub(ARCHIVE_WORKSPACE_FILTER_INSET);
    Area {
        x,
        y: archive.y,
        width: archive.x.saturating_add(archive.width).saturating_sub(x),
        height: archive.height,
    }
}

/// The part of the Archive row which switches lists. While the archive is
/// open, the filter beside it is a sibling control rather than part of this
/// button; while it is closed, the whole row opens it as before.
pub(crate) fn archive_view_toggle_area(
    sidebar: i32,
    height: u32,
    archive_open: bool,
    maintainer: bool,
) -> Area {
    let mut area = archive_toggle_area(sidebar, height, maintainer);
    if archive_open {
        area.width = archive_workspace_filter_band(sidebar, height, maintainer)
            .x
            .saturating_sub(area.x);
    }
    area
}

pub(crate) fn chat_row_button_area(sidebar: i32, row_top: i32) -> Area {
    Area {
        x: sidebar - SIDEBAR_PADDING - CHAT_ROW_BUTTON_INSET - CHAT_ROW_BUTTON_SIZE,
        y: row_top + (chat_row_height() - CHAT_ROW_BUTTON_SIZE) / 2,
        width: CHAT_ROW_BUTTON_SIZE,
        height: CHAT_ROW_BUTTON_SIZE,
    }
}

/// Hit-test band (full row height, wider than the drawn button) shared by click routing and the
/// source inspector so inspected bounds match actual clicks.
pub(crate) fn chat_row_button_band(sidebar: i32, row_top: i32) -> Area {
    Area {
        x: sidebar - SIDEBAR_PADDING - CHAT_ROW_BUTTON_BAND,
        y: row_top,
        width: CHAT_ROW_BUTTON_BAND,
        height: chat_row_height(),
    }
}

/// Full-height grab band (±SIDEBAR_DIVIDER_GRAB px around the 1px divider); deliberately stops
/// short of the chat-list scrollbar so it does not steal scrollbar presses.
pub(crate) fn sidebar_divider_band(sidebar: i32, height: u32) -> Area {
    Area {
        x: sidebar.saturating_sub(SIDEBAR_DIVIDER_GRAB),
        y: 0,
        width: SIDEBAR_DIVIDER_GRAB * 2,
        height: i32::try_from(height).unwrap_or(i32::MAX),
    }
}

/// Computes clamped sidebar width from pointer x (started grab px right of divider), prioritizing
/// MIN_SIDEBAR_WIDTH over MIN_CONTENT_WIDTH on tiny windows; returns None for non-finite x so the
/// divider stays put.
pub(crate) fn dragged_sidebar_width(grab: f64, x: f64, width: u32) -> Option<i32> {
    if !x.is_finite() {
        return None;
    }
    let requested = (x - grab).round();
    let requested = if requested <= f64::from(i32::MIN) {
        i32::MIN
    } else if requested >= f64::from(i32::MAX) {
        i32::MAX
    } else {
        requested as i32
    };
    Some(clamped_sidebar_width(requested, width))
}

pub(crate) fn clamped_sidebar_width(requested: i32, width: u32) -> i32 {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let widest = MAX_SIDEBAR_WIDTH
        .min(width.saturating_sub(MIN_CONTENT_WIDTH))
        .max(MIN_SIDEBAR_WIDTH);
    requested.clamp(MIN_SIDEBAR_WIDTH, widest)
}

/// Window y for row relative to first_visible, intentionally unclamped for off-screen rows so group
/// brackets start at their true first row and clip at list edges.
pub(crate) fn chat_list_row_top(row: usize, first_visible: usize, maintainer: bool) -> i32 {
    let row = i64::try_from(row).unwrap_or(i64::MAX);
    let first_visible = i64::try_from(first_visible).unwrap_or(i64::MAX);
    let offset = row
        .saturating_sub(first_visible)
        .saturating_mul(i64::from(chat_row_height() + CHAT_ROW_GAP));
    chat_list_top(maintainer).saturating_add(i32::try_from(offset).unwrap_or(
        if offset.is_negative() {
            i32::MIN
        } else {
            i32::MAX
        },
    ))
}

/// Full inner-width hit/hover band for a row, intentionally ignoring tree indents so indented space
/// still triggers hover/click; shared by hit-testing, hover, and source inspector.
pub(crate) fn chat_list_row_band(sidebar: i32, row_top: i32) -> Area {
    Area {
        x: SIDEBAR_PADDING,
        y: row_top,
        width: sidebar - SIDEBAR_PADDING * 2,
        height: chat_row_height(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChatListSpan {
    pub(crate) top: i32,
    pub(crate) bottom: i32,
}

pub(crate) fn chat_list_span(height: i32, maintainer: bool) -> ChatListSpan {
    let capacity = i32::try_from(sidebar_chat_capacity(
        u32::try_from(height).unwrap_or(u32::MAX),
        maintainer,
    ))
    .unwrap_or(i32::MAX);
    let top = chat_list_top(maintainer);
    ChatListSpan {
        top,
        bottom: top
            .saturating_add(capacity.saturating_mul(chat_row_height() + CHAT_ROW_GAP))
            .saturating_sub(CHAT_ROW_GAP),
    }
}

/// Paints a group bracket around rows at coordinator indent, clipped strictly to list so partially
/// scrolled groups are cut off at the edge to show continuation.
pub(crate) fn render_chat_group_bracket(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    indent: i32,
    list: ChatListSpan,
    top: i32,
    rows: usize,
    color: Color,
) {
    if rows == 0 {
        return;
    }
    let span = i32::try_from(rows)
        .unwrap_or(i32::MAX)
        .saturating_mul(chat_row_height() + CHAT_ROW_GAP)
        .saturating_sub(CHAT_ROW_GAP);
    rounded_rect_clipped(
        canvas,
        SIDEBAR_PADDING + indent - CHAT_GROUP_INSET,
        top.saturating_sub(CHAT_GROUP_INSET),
        sidebar - indent - SIDEBAR_PADDING * 2 + CHAT_GROUP_INSET * 2,
        span.saturating_add(CHAT_GROUP_INSET * 2),
        mutator_theme().shape().sidebar.group_bracket,
        color,
        list.top - CHAT_GROUP_INSET,
        list.bottom.saturating_add(CHAT_GROUP_INSET),
    );
}

/// Paint a fan-out's bracket around the stack a drag carries it as, `span`
/// pixels tall from the window y `top`. The stack is held inside the chat
/// list, so unlike a bracket in the list it has no edge to be cut off at.
pub(crate) fn render_chat_stack_bracket(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    top: i32,
    span: i32,
    color: Color,
) {
    rounded_rect(
        canvas,
        SIDEBAR_PADDING - CHAT_GROUP_INSET,
        top.saturating_sub(CHAT_GROUP_INSET),
        sidebar - SIDEBAR_PADDING * 2 + CHAT_GROUP_INSET * 2,
        span.saturating_add(CHAT_GROUP_INSET * 2),
        mutator_theme().shape().sidebar.group_bracket,
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_brackets_first_row_is_placed_however_far_the_list_is_scrolled() {
        let stride = chat_row_height() + CHAT_ROW_GAP;
        assert_eq!(chat_list_row_top(0, 0, false), chat_list_top(false));
        assert_eq!(
            chat_list_row_top(3, 0, false),
            chat_list_top(false) + stride * 3
        );
        assert_eq!(chat_list_row_top(3, 3, false), chat_list_top(false));
        // A group whose first chats are scrolled off the top starts above the
        // list, which is what the bracket's clip then cuts.
        assert_eq!(
            chat_list_row_top(1, 4, false),
            chat_list_top(false) - stride * 3
        );
        assert!(chat_list_row_top(0, usize::MAX, false) < chat_list_top(false));
        assert!(chat_list_row_top(usize::MAX, 0, false) > chat_list_top(false));
    }

    #[test]
    fn a_prepared_chat_is_threaded_to_the_chat_that_prepared_it() {
        let (origin, child, stranger) = ("aa", "bb", "cc");
        let rails = chat_lineage_rails(&[
            Some((origin, None)),
            Some((stranger, None)),
            Some((child, Some(origin))),
        ]);
        assert_eq!(rails.len(), 1);
        assert_eq!(rails[0].parent_row, 0);
        assert_eq!(rails[0].child_rows, vec![2]);
        assert_eq!(rails[0].span(), (0, 2));

        assert!(
            chat_lineage_rails(&[Some((child, Some(origin))), Some((stranger, None))]).is_empty()
        );

        // The chat that prepared may be dragged below the ones it prepared.
        // Nothing about a descent says which way round the two are listed;
        // the thread simply runs the other way.
        let rails = chat_lineage_rails(&[Some((child, Some(origin))), Some((origin, None))]);
        assert_eq!(rails.len(), 1);
        assert_eq!((rails[0].parent_row, rails[0].span()), (1, (0, 1)));

        // A chat a drag has picked up stands nowhere until it is dropped, so
        // neither end of a thread may be its empty slot.
        assert!(chat_lineage_rails(&[Some((origin, None)), None]).is_empty());
        assert!(chat_lineage_rails(&[None, Some((child, Some(origin)))]).is_empty());

        // A marker naming the chat itself is a store entry nothing wrote. It
        // costs that chat its thread and never its row.
        assert!(chat_lineage_rails(&[Some((origin, Some(origin)))]).is_empty());

        let rails = chat_lineage_rails(&[
            Some((child, Some(origin))),
            Some((origin, None)),
            Some((stranger, Some(origin))),
        ]);
        assert_eq!(rails.len(), 1);
        assert_eq!(rails[0].child_rows, vec![0, 2]);
        assert_eq!(rails[0].span(), (0, 2));
    }

    #[test]
    fn descents_listed_over_each_other_are_drawn_apart() {
        let chain = [
            Some(("aa", None)),
            Some(("bb", Some("aa"))),
            Some(("cc", Some("bb"))),
        ];
        let rails = chat_lineage_rails(&chain);
        assert_eq!(rails.len(), 2);
        assert_ne!(rails[0].lane, rails[1].lane);

        // Threads that do not reach each other share the first lane, so the
        // margin stays as quiet as the list allows.
        let apart = [
            Some(("aa", None)),
            Some(("bb", Some("aa"))),
            Some(("cc", None)),
            Some(("dd", Some("cc"))),
        ];
        let rails = chat_lineage_rails(&apart);
        assert_eq!(rails.len(), 2);
        assert!(rails.iter().all(|rail| rail.lane == 0));

        // Past the lanes the margin holds, a thread shares one with a
        // descent it overlaps. Every lane named is still one that exists,
        // which is what keeps a pile-up from being drawn off the sidebar.
        let crowded = [
            Some(("aa", None)),
            Some(("bb", None)),
            Some(("cc", None)),
            Some(("dd", Some("aa"))),
            Some(("ee", Some("bb"))),
            Some(("ff", Some("cc"))),
        ];
        let rails = chat_lineage_rails(&crowded);
        assert_eq!(rails.len(), 3);
        assert!(rails
            .iter()
            .all(|rail| rail.lane < CHAT_LINEAGE_LANES.len()));
        // Descent means one thing and says it in one color, so a thread is
        // never read as a thin fan-out bracket.
        assert!(!chat_group_colors().contains(&chat_lineage_color()));
    }

    #[test]
    fn a_parked_chat_is_threaded_to_the_chats_it_waits_for() {
        use crate::landing_wait::{LandingWaitWire, Standing, WaitedChat};
        let (waiter, first, second, stranger) = ("aa", "bb", "cc", "dd");
        let mut wait = LandingWaitWire {
            coordinator: false,
            children: false,
            wake_on: crate::landing_wait::WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            parked: true,
            chats: vec![
                WaitedChat::waiting(first),
                WaitedChat::with_standing(second, &Standing::Landed("e".repeat(40))),
                WaitedChat::waiting("ff"),
            ],
        };
        let rails = chat_wait_rails(&[
            Some((first, None)),
            Some((stranger, None)),
            Some((waiter, Some(&wait))),
            Some((second, None)),
        ]);
        assert_eq!(
            rails,
            vec![ChatWaitRail {
                waiter_row: 2,
                waited_rows: vec![(0, false), (3, true)],
            }]
        );
        assert_eq!(rails[0].span(), (0, 3));

        // A drag's empty slot is no end of a thread, and a wait whose chats
        // are all off this list draws nothing.
        assert!(chat_wait_rails(&[None, Some((waiter, Some(&wait)))]).is_empty());
        assert!(chat_wait_rails(&[Some((waiter, Some(&wait))), None]).is_empty());

        // A call still being answered is not a wait yet.
        wait.parked = false;
        assert!(chat_wait_rails(&[Some((first, None)), Some((waiter, Some(&wait)))]).is_empty());

        // The lane stands in the strip between the rows and the scrollbar,
        // on the margin's other side from every descent.
        let sidebar = 300;
        let lane = chat_wait_lane(sidebar);
        assert!(lane > sidebar - SIDEBAR_PADDING);
        assert!(
            lane + CHAT_LINEAGE_THREAD <= chat_list_scrollbar(sidebar, 900, 40, 0, false).x,
            "a wait never runs under the scrollbar"
        );
        assert!(CHAT_LINEAGE_LANES
            .iter()
            .all(|&left| left + CHAT_LINEAGE_THREAD < lane));
        assert_ne!(chat_wait_color(), chat_lineage_color());
        assert!(!chat_group_colors().contains(&chat_wait_color()));
    }

    #[test]
    fn a_dragged_chat_never_lands_outside_the_chat_list() {
        let stride = f64::from(chat_row_height() + CHAT_ROW_GAP);
        for top in [
            f64::from(NEW_CHAT_TOP),
            f64::from(new_app_top()),
            -400.0,
            f64::NEG_INFINITY,
        ] {
            assert_eq!(chat_drop_row(top, 0, 4, 6, false), 0);
            assert_eq!(dragged_row_top(top, 4, false), chat_list_top(false));
        }
        assert!(
            dragged_row_top(-400.0, 4, false) >= new_app_top() + new_app_height(),
            "the carried row must not be drawn over either sidebar button either"
        );
        assert_eq!(
            chat_drop_row(
                f64::from(chat_list_top(false)) + stride * 40.0,
                0,
                4,
                6,
                false
            ),
            3
        );
        assert_eq!(
            dragged_row_top(f64::from(chat_list_top(false)) + stride * 40.0, 4, false),
            chat_list_top(false) + (chat_row_height() + CHAT_ROW_GAP) * 3
        );
        // In between, the nearest slot takes the row: half a row of travel
        // is what moves a chat past its neighbour.
        assert_eq!(
            chat_drop_row(
                f64::from(chat_list_top(false)) + stride * 0.4,
                0,
                4,
                6,
                false
            ),
            0
        );
        assert_eq!(
            chat_drop_row(
                f64::from(chat_list_top(false)) + stride * 0.6,
                0,
                4,
                6,
                false
            ),
            1
        );
        assert_eq!(
            chat_drop_row(
                f64::from(chat_list_top(false)) + stride * 2.0,
                0,
                4,
                6,
                false
            ),
            2
        );
        // A scrolled list drops into the rows it shows, counted from the
        // first one on screen, and a window too small for the whole list
        // never drops a chat into a row it is not drawing.
        assert_eq!(
            chat_drop_row(f64::from(chat_list_top(false)), 2, 6, 3, false),
            2
        );
        assert_eq!(
            chat_drop_row(
                f64::from(chat_list_top(false)) + stride * 9.0,
                2,
                6,
                3,
                false
            ),
            4
        );
    }

    #[test]
    fn carried_chats_close_up_into_one_slot_where_the_first_of_them_stood() {
        use crate::closed_up_slots;
        // Positions 2 and 5 are hidden from this list; the carried block runs
        // over position 5 without it breaking the block.
        let visible = [0, 1, 3, 4, 6, 7];
        assert_eq!(
            closed_up_slots(&visible, Some(&(3..7))),
            [Some(0), Some(1), None, Some(7)]
        );
        assert_eq!(
            closed_up_slots(&visible, Some(&(0..2))),
            [None, Some(3), Some(4), Some(6), Some(7)]
        );
        assert_eq!(
            closed_up_slots(&visible, Some(&(7..8))),
            [Some(0), Some(1), Some(3), Some(4), Some(6), None]
        );
        assert_eq!(
            closed_up_slots(&visible, None),
            visible.into_iter().map(Some).collect::<Vec<_>>(),
            "without a drag the list is what it lists"
        );
        assert_eq!(closed_up_chat_count(6, 3), 4);
        assert_eq!(closed_up_chat_count(6, 1), 6);
        assert_eq!(closed_up_chat_count(6, 6), 1);
    }

    #[test]
    fn a_block_as_tall_as_the_list_can_be_dropped_on_every_row_it_shows() {
        let stride = f64::from(chat_row_height() + CHAT_ROW_GAP);
        let listed = closed_up_chat_count(20, 8);
        for row in 0..6 {
            let top = f64::from(chat_list_top(false)) + stride * row as f64;
            assert_eq!(chat_drop_row(top, 4, listed, 6, false), 4 + row as usize);
            assert_eq!(
                dragged_row_top(top, 6, false),
                chat_list_top(false) + (chat_row_height() + CHAT_ROW_GAP) * row
            );
        }
        assert_eq!(chat_drop_row(-400.0, 4, listed, 6, false), 4);
        assert_eq!(dragged_row_top(-400.0, 6, false), chat_list_top(false));
        assert_eq!(
            chat_drop_row(
                f64::from(chat_list_top(false)) + stride * 40.0,
                4,
                listed,
                6,
                false
            ),
            9
        );
        // A closed-up list shorter than the window ends at its own last row:
        // the stack is never drawn over a slot nothing could be dropped into.
        assert_eq!(
            chat_drop_row(
                f64::from(chat_list_top(false)) + stride * 40.0,
                10,
                listed,
                6,
                false
            ),
            12
        );
        assert_eq!(
            dragged_row_top(
                f64::from(chat_list_top(false)) + stride * 40.0,
                listed - 10,
                false
            ),
            chat_list_top(false) + (chat_row_height() + CHAT_ROW_GAP) * 2
        );
    }

    #[test]
    fn the_wheel_scrolls_a_closed_up_list_within_its_own_rows() {
        assert_eq!(closed_up_scroll(4, 1, 13, 6), 5);
        assert_eq!(closed_up_scroll(4, 9, 13, 6), 7, "down to its last row");
        assert_eq!(closed_up_scroll(4, -9, 13, 6), 0, "up to its first row");
        assert_eq!(
            closed_up_scroll(10, 1, 13, 6),
            10,
            "a list that closed up below the window's height is not pulled back up by a turn down"
        );
        assert_eq!(closed_up_scroll(10, -1, 13, 6), 9);
    }

    #[test]
    fn the_divider_leaves_both_columns_usable() {
        let window = 1400;
        assert_eq!(
            dragged_sidebar_width(0.0, 0.0, window),
            Some(MIN_SIDEBAR_WIDTH),
            "a chat row keeps its disc, its control, and enough of a title"
        );
        assert_eq!(
            dragged_sidebar_width(0.0, f64::from(i32::MAX), window),
            Some(MAX_SIDEBAR_WIDTH)
        );
        assert!(
            rename_text_width(MIN_SIDEBAR_WIDTH) > 0,
            "the narrowest sidebar still has a rename field to type in"
        );
        assert!(
            chat_title_room(MIN_SIDEBAR_WIDTH, true, true) > 0,
            "and still draws a title beside a hovered row's control"
        );
        let narrow = 700;
        assert_eq!(
            dragged_sidebar_width(0.0, 690.0, narrow),
            Some(i32::try_from(narrow).unwrap() - MIN_CONTENT_WIDTH)
        );
        // A window with no room for both halves gives the sidebar its own
        // minimum: there is no arrangement of such a window that reads well,
        // and the chat list is the half that still does something.
        for reach in [10.0, 400.0] {
            assert_eq!(
                dragged_sidebar_width(0.0, reach, 300),
                Some(MIN_SIDEBAR_WIDTH)
            );
        }
    }
}

//! Coordinator trees (.child-v1 / .subtree-collapsed persisted across windows): kept contiguous via
//! gather_chat_trees in frontend/chat_catalog.rs so drags, fan-out brackets, and the Test Worker
//! Pool queue share one order.

use super::*;
use crate::{themed, themed_metric};
use std::collections::BTreeMap;

pub(crate) const CHAT_TREE_INDENT: i32 = 12;
/// Minimum indented row width (104); deeper trees clamp indentation here rather than crushing the
/// status disc, title, and marks.
pub(crate) const CHAT_TREE_MIN_ROW_WIDTH: i32 = 104;
/// Dimmed coordinator pink so tree guides associate with their coordinator without competing
/// visually with rows.
const CHAT_TREE_GUIDE: i32 = 2;
fn chat_tree_guide_color() -> Color {
    mix_color(
        chat_coordinator_color(),
        themed(|palette| palette.sidebar.background),
        0.55,
    )
}
/// Fold triangle sits in the leading column left of the status disc (whose center is shared with
/// every replacement status sign).
const CHAT_TREE_TOGGLE_LEFT: i32 = 2;
pub(crate) fn chat_tree_toggle_color() -> Color {
    themed(|palette| palette.sidebar.chat_tree_toggle)
}
/// How far above and below its row's middle the triangle reaches, which is
/// what a descent's mark on the same row keeps clear of.
pub(crate) fn chat_tree_toggle_reach() -> i32 {
    themed_metric(|spacing| spacing.sidebar.chat_tree_toggle_reach)
}
/// Hit-target width (26, covering leading column and status disc) that toggles fold on parent rows;
/// leaf rows have no band so clicks anywhere start a drag.
pub(crate) const CHAT_TREE_TOGGLE_BAND: i32 = 26;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TreeChat<'a> {
    pub(crate) identity: &'a str,
    pub(crate) parent: Option<&'a str>,
    pub(crate) collapsed: bool,
}

impl<'a> TreeChat<'a> {
    pub(crate) fn of(entry: &'a ChatEntry) -> Self {
        Self {
            identity: entry.identity(),
            parent: entry.chat.child.as_ref().map(|child| child.parent.as_str()),
            collapsed: entry.chat.subtree_collapsed,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChatRowTree {
    pub(crate) indent: i32,
    /// For a row with chats under it, whether they are folded away; `None`
    /// for a row with nothing to fold.
    pub(crate) folds: Option<bool>,
}

impl ChatRowTree {
    pub(crate) fn of(row: &ListedChatRow, sidebar: i32) -> Self {
        Self {
            indent: chat_tree_indent(row.depth, sidebar),
            folds: row.has_children.then_some(row.collapsed),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ListedChatRow {
    pub(crate) index: usize,
    pub(crate) depth: usize,
    /// The parent position in the producer's returned list.
    pub(crate) parent_row: Option<usize>,
    /// Whether this view lists chats under it, shown or folded away.
    pub(crate) has_children: bool,
    pub(crate) collapsed: bool,
}

/// Maps each position to its nearest ancestor present in positions, walking past archived, deleted,
/// or other-view coordinators.
fn nearest_listed_parents(chats: &[TreeChat<'_>], positions: &[usize]) -> Vec<Option<usize>> {
    let parent_of: BTreeMap<&str, &str> = chats
        .iter()
        .filter_map(|chat| Some((chat.identity, chat.parent?)))
        .collect();
    let listed_at: BTreeMap<&str, usize> = positions
        .iter()
        .enumerate()
        .filter_map(|(at, &index)| Some((chats.get(index)?.identity, at)))
        .collect();
    let mut parents: Vec<Option<usize>> = positions
        .iter()
        .map(|&index| {
            let mut current = chats.get(index)?.identity;
            // Bounded by the list, so records naming each other in a ring
            // end the walk rather than holding it.
            for _ in 0..chats.len() {
                let up = parent_of.get(current)?;
                if let Some(&at) = listed_at.get(up) {
                    return Some(at);
                }
                current = up;
            }
            None
        })
        .collect();
    break_parent_cycles(&mut parents);
    parents
}

/// Breaks parent cycles (possible from externally written records) by detaching the first revisited
/// node as a root, preserving all chats as a forest.
fn break_parent_cycles(parents: &mut [Option<usize>]) {
    // 0: not reached yet, 1: on the walk being made, 2: known to end at a root.
    let mut state = vec![0_u8; parents.len()];
    for start in 0..parents.len() {
        let mut walk = Vec::new();
        let mut current = start;
        loop {
            match state[current] {
                2 => break,
                1 => {
                    parents[current] = None;
                    break;
                }
                _ => {}
            }
            state[current] = 1;
            walk.push(current);
            match parents[current] {
                Some(parent) if parent < parents.len() && parent != current => current = parent,
                _ => {
                    parents[current] = None;
                    break;
                }
            }
        }
        for reached in walk {
            state[reached] = 2;
        }
    }
}

/// Pre-order DFS permutation of 0..parents.len() preserving root and sibling order; moves nothing
/// that is already arranged.
fn forest_order(parents: &[Option<usize>]) -> Vec<usize> {
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); parents.len()];
    let mut roots = Vec::new();
    for (node, parent) in parents.iter().enumerate() {
        match parent {
            Some(parent) => children[*parent].push(node),
            None => roots.push(node),
        }
    }
    let mut order = Vec::with_capacity(parents.len());
    let mut stack: Vec<usize> = roots.into_iter().rev().collect();
    while let Some(node) = stack.pop() {
        order.push(node);
        stack.extend(children[node].iter().rev());
    }
    order
}

#[cfg(test)]
pub(crate) fn tree_gathering_order(chats: &[TreeChat<'_>]) -> Vec<usize> {
    tree_gathering_order_through(chats, &[])
}

/// Returns permutation (result[n] = source index) gathering subtrees under their coordinators while
/// leaving chats with no listed ancestor in place. Chains through elsewhere (without moving or
/// nesting under them) to reach ancestors in chats.
pub(crate) fn tree_gathering_order_through(
    chats: &[TreeChat<'_>],
    elsewhere: &[TreeChat<'_>],
) -> Vec<usize> {
    let positions: Vec<usize> = (0..chats.len()).collect();
    if !holds_a_tree(chats) {
        return positions;
    }
    if elsewhere.is_empty() {
        return forest_order(&nearest_listed_parents(chats, &positions));
    }
    let whole: Vec<TreeChat<'_>> = chats.iter().chain(elsewhere).copied().collect();
    forest_order(&nearest_listed_parents(&whole, &positions))
}

/// Whether any chat names a coordinator at all. Most lists hold no tree, and
/// they are read on every frame, so they are not walked as one.
fn holds_a_tree(chats: &[TreeChat<'_>]) -> bool {
    chats.iter().any(|chat| chat.parent.is_some())
}

/// Computes depth per chat requiring an unbroken contiguous run under its coordinator, so depths
/// accurately reflect even partially arranged lists.
fn run_depths(chats: &[TreeChat<'_>], positions: &[usize]) -> Vec<(usize, Option<usize>)> {
    let parents = nearest_listed_parents(chats, positions);
    let ancestors = |at: usize| {
        let mut line = Vec::new();
        let mut current = parents[at];
        while let Some(parent) = current {
            if line.contains(&parent) {
                break;
            }
            line.push(parent);
            current = parents[parent];
        }
        line
    };
    let mut open: Vec<usize> = Vec::new();
    positions
        .iter()
        .enumerate()
        .map(|(at, _)| {
            let line = ancestors(at);
            while open.last().is_some_and(|top| !line.contains(top)) {
                open.pop();
            }
            let parent = open.last().copied();
            let depth = open.len();
            open.push(at);
            (depth, parent)
        })
        .collect()
}

/// Depths across the full arranged list (including archived and departing chats) for drag blocks
/// and fan-out brackets.
pub(crate) fn arranged_chat_depths(chats: &[TreeChat<'_>]) -> Vec<usize> {
    if !holds_a_tree(chats) {
        return vec![0; chats.len()];
    }
    let positions: Vec<usize> = (0..chats.len()).collect();
    run_depths(chats, &positions)
        .into_iter()
        .map(|(depth, _)| depth)
        .collect()
}

/// Builds visible sidebar rows from listed, hiding children of collapsed coordinators. Working view
/// uses arranged order directly (presses index by it); regather=true is for creation-sorted Archive
/// view.
pub(crate) fn nest_listed_chats(
    chats: &[TreeChat<'_>],
    listed: &[usize],
    regather: bool,
) -> Vec<ListedChatRow> {
    if !holds_a_tree(chats) {
        return listed
            .iter()
            .map(|&index| ListedChatRow {
                index,
                depth: 0,
                parent_row: None,
                has_children: false,
                collapsed: false,
            })
            .collect();
    }
    let ordered: Vec<usize> = if regather {
        forest_order(&nearest_listed_parents(chats, listed))
            .into_iter()
            .map(|at| listed[at])
            .collect()
    } else {
        listed.to_vec()
    };
    let nested = run_depths(chats, &ordered);
    let mut rows = Vec::with_capacity(ordered.len());
    let mut shown_as: Vec<Option<usize>> = vec![None; ordered.len()];
    let mut folded_below: Option<usize> = None;
    for (at, &index) in ordered.iter().enumerate() {
        let (depth, parent) = nested[at];
        if folded_below.is_some_and(|folded| depth > folded) {
            continue;
        }
        folded_below = None;
        let has_children = nested.get(at + 1).is_some_and(|(next, _)| *next > depth);
        let collapsed = has_children && chats.get(index).is_some_and(|chat| chat.collapsed);
        if collapsed {
            folded_below = Some(depth);
        }
        shown_as[at] = Some(rows.len());
        rows.push(ListedChatRow {
            index,
            depth,
            parent_row: parent.and_then(|parent| shown_as[parent]),
            has_children,
            collapsed,
        });
    }
    rows
}

/// All visible chat positions including children hidden under folded coordinators (used to
/// represent and drag a folded subtree).
pub(crate) fn listed_chat_positions(
    chats: &[ChatEntry],
    archive_open: bool,
    workspaces_only: bool,
) -> Vec<usize> {
    visible_chat_positions(
        chats.iter().map(|entry| {
            (
                entry.chat.archived,
                entry.chat.deleting,
                entry.workspace_is_present(),
                entry.shared.created_unix_ms,
                entry.identity(),
            )
        }),
        archive_open,
        workspaces_only,
    )
}

pub(crate) fn sidebar_rows(
    chats: &[ChatEntry],
    archive_open: bool,
    workspaces_only: bool,
) -> Vec<ListedChatRow> {
    let listed = listed_chat_positions(chats, archive_open, workspaces_only);
    let tree: Vec<TreeChat<'_>> = chats.iter().map(TreeChat::of).collect();
    nest_listed_chats(&tree, &listed, archive_open)
}

/// What a coordinator and every chat below it in its tree have cost
/// together, which its row shows in place of its own figure.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TreeSpend {
    pub(crate) spend: ChatSpend,
    /// How many chats below it that counts, at every depth.
    pub(crate) chats_below: usize,
    pub(crate) unreadable: usize,
}

impl TreeSpend {
    pub(crate) fn label(&self) -> Option<String> {
        if self.unreadable > 0 {
            Some(crate::available_spend_total_label(
                &self.spend,
                self.unreadable,
            ))
        } else {
            self.spend.label()
        }
    }
}

/// Per-coordinator subtree spend (including archived and taken-over descendants). Adds each chat's
/// own spend once per ancestor so nested trees never double-count; Settings totals must sum raw
/// spends, never these.
pub(crate) fn tree_spends(chats: &[ChatEntry]) -> BTreeMap<usize, TreeSpend> {
    let tree: Vec<TreeChat<'_>> = chats.iter().map(TreeChat::of).collect();
    let spends: Vec<&ChatSpend> = chats.iter().map(|entry| &entry.chat.spend).collect();
    let unreadable: Vec<bool> = chats
        .iter()
        .map(|entry| entry.chat.spend_availability.unreadable())
        .collect();
    tree_spends_available_of(&tree, &spends, &unreadable)
}

#[cfg(test)]
fn tree_spends_of(tree: &[TreeChat<'_>], spends: &[&ChatSpend]) -> BTreeMap<usize, TreeSpend> {
    tree_spends_available_of(tree, spends, &vec![false; tree.len()])
}

fn tree_spends_available_of(
    tree: &[TreeChat<'_>],
    spends: &[&ChatSpend],
    unreadable: &[bool],
) -> BTreeMap<usize, TreeSpend> {
    let mut totals: BTreeMap<usize, TreeSpend> = BTreeMap::new();
    if !holds_a_tree(tree) || spends.len() != tree.len() {
        return totals;
    }
    let position: BTreeMap<&str, usize> = tree
        .iter()
        .enumerate()
        .map(|(at, chat)| (chat.identity, at))
        .collect();
    let mut counted: Vec<usize> = Vec::new();
    for (at, chat) in tree.iter().enumerate() {
        // Records naming each other in a ring end the walk at the first
        // chat it meets again, so each chat still counts once.
        counted.clear();
        counted.push(at);
        let mut up = chat.parent;
        while let Some(&coordinator) = up.and_then(|parent| position.get(parent)) {
            if counted.contains(&coordinator) {
                break;
            }
            counted.push(coordinator);
            let total = totals.entry(coordinator).or_insert_with(|| TreeSpend {
                spend: ChatSpend::sum([spends[coordinator]]),
                chats_below: 0,
                unreadable: usize::from(unreadable[coordinator]),
            });
            total.spend.add(spends[at]);
            total.chats_below += 1;
            total.unreadable += usize::from(unreadable[at]);
            up = tree[coordinator].parent;
        }
    }
    totals
}

pub(crate) fn chat_tree_indent(depth: usize, sidebar: i32) -> i32 {
    let room = (sidebar - SIDEBAR_PADDING * 2 - CHAT_TREE_MIN_ROW_WIDTH).max(0);
    let levels = i32::try_from(depth).unwrap_or(i32::MAX);
    levels.saturating_mul(CHAT_TREE_INDENT).min(room)
}

/// Returns the contiguous drag range for index: its subtree plus any adjacent fan-out siblings and
/// their subtrees.
pub(crate) fn chat_block(groups: &[Option<&str>], depths: &[usize], index: usize) -> Range<usize> {
    let length = groups.len().min(depths.len());
    if index >= length {
        return index..index;
    }
    let depth = depths[index];
    let subtree_end = |from: usize| chat_subtree_end(&depths[..length], from, depths[from]);
    let Some(group) = groups[index] else {
        return index..subtree_end(index);
    };
    let mut start = index;
    let mut look = index;
    while look > 0 {
        look -= 1;
        if depths[look] > depth {
            continue;
        }
        if depths[look] == depth && groups[look] == Some(group) {
            start = look;
            continue;
        }
        break;
    }
    let mut end = subtree_end(index);
    while end < length && depths[end] == depth && groups[end] == Some(group) {
        end = subtree_end(end);
    }
    start..end
}

/// End index of the subtree at depth starting from from (first later chat with depth <= depth, or
/// len); works from either the root or a descendant.
pub(crate) fn chat_subtree_end(depths: &[usize], from: usize, depth: usize) -> usize {
    (from + 1..depths.len())
        .find(|&next| depths[next] <= depth)
        .unwrap_or(depths.len())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatTreeGuide {
    pub(crate) parent_row: usize,
    pub(crate) child_rows: Vec<usize>,
}

/// Builds tree guides in parent-row order from closed-up rows, omitting guides to or from dragged
/// (None) slots.
pub(crate) fn chat_tree_guides(rows: &[Option<(usize, Option<usize>)>]) -> Vec<ChatTreeGuide> {
    let mut guides: Vec<ChatTreeGuide> = Vec::new();
    for (row, listed) in rows.iter().enumerate() {
        let Some((_, Some(parent))) = listed else {
            continue;
        };
        let Some(parent_row) = rows
            .iter()
            .position(|listed| matches!(listed, Some((shown, _)) if shown == parent))
        else {
            continue;
        };
        match guides
            .iter_mut()
            .find(|guide| guide.parent_row == parent_row)
        {
            Some(guide) => guide.child_rows.push(row),
            None => guides.push(ChatTreeGuide {
                parent_row,
                child_rows: vec![row],
            }),
        }
    }
    guides
}

/// Paints tree guide lines and ticks from parent foot to child rows, clipped to the list height so
/// scrolled-off parents cut cleanly at the edge.
pub(crate) fn render_chat_tree_guides(
    canvas: &mut Canvas<'_>,
    height: i32,
    guides: &[ChatTreeGuide],
    indents: &[i32],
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
    let color = chat_tree_guide_color();
    let center = |row: usize| {
        chat_list_row_top(row, first_visible, maintainer).saturating_add(chat_row_height() / 2)
    };
    for guide in guides {
        let parent_left = SIDEBAR_PADDING + indents.get(guide.parent_row).copied().unwrap_or(0);
        let Some(&last) = guide.child_rows.iter().max() else {
            continue;
        };
        // A tree too deep to indent further has no room left for its guide:
        // its rows stand level with the chat above them.
        let child_left = guide
            .child_rows
            .iter()
            .map(|row| SIDEBAR_PADDING + indents.get(*row).copied().unwrap_or(0))
            .min()
            .unwrap_or(parent_left);
        if child_left <= parent_left {
            continue;
        }
        let x = parent_left + (child_left - parent_left) / 2 - CHAT_TREE_GUIDE / 2;
        let top =
            chat_list_row_top(guide.parent_row, first_visible, maintainer) + chat_row_height();
        let bottom = center(last);
        rounded_rect_clipped(
            canvas,
            x,
            top,
            CHAT_TREE_GUIDE,
            (bottom - top + CHAT_TREE_GUIDE / 2).max(0),
            0,
            color,
            chat_list_top(maintainer),
            list_bottom,
        );
        for &row in &guide.child_rows {
            let left = SIDEBAR_PADDING + indents.get(row).copied().unwrap_or(0);
            rounded_rect_clipped(
                canvas,
                x,
                center(row) - CHAT_TREE_GUIDE / 2,
                (left - x).max(0),
                CHAT_TREE_GUIDE,
                0,
                color,
                chat_list_top(maintainer),
                list_bottom,
            );
        }
    }
}

/// Collapses carried into a single None slot at its first position, wrapping all other slots in
/// Some.
pub(crate) fn closed_up_slots(
    slots: &[usize],
    carried: Option<&Range<usize>>,
) -> Vec<Option<usize>> {
    let mut rows = Vec::with_capacity(slots.len());
    let mut slot = false;
    for &index in slots {
        if carried.is_some_and(|carried| carried.contains(&index)) {
            if !slot {
                rows.push(None);
                slot = true;
            }
        } else {
            rows.push(Some(index));
        }
    }
    rows
}

pub(crate) fn render_chat_tree_toggle(
    canvas: &mut Canvas<'_>,
    left: i32,
    row_top: i32,
    collapsed: bool,
) {
    // `draw_chevron` reaches `chat_tree_toggle_reach` either side of the
    // middle it is given.
    draw_chevron(
        canvas,
        left + CHAT_TREE_TOGGLE_LEFT,
        row_top + chat_row_height() / 2,
        !collapsed,
        chat_tree_toggle_color(),
        i32::MIN,
        i32::MAX,
    );
}

pub(crate) fn chat_tree_toggle_band(left: i32, row_top: i32) -> Area {
    Area {
        x: left,
        y: row_top,
        width: CHAT_TREE_TOGGLE_BAND,
        height: chat_row_height(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DEFAULT_SIDEBAR_WIDTH;

    fn chat<'a>(identity: &'a str, parent: Option<&'a str>) -> TreeChat<'a> {
        TreeChat {
            identity,
            parent,
            collapsed: false,
        }
    }

    #[test]
    fn a_subtree_is_gathered_under_its_coordinator_in_the_order_its_chats_stood() {
        let chats = [
            chat("leaf", Some("middle")),
            chat("root", None),
            chat("other", None),
            chat("middle", Some("root")),
            chat("second", Some("root")),
            chat("orphan", Some("gone")),
        ];
        let order: Vec<&str> = tree_gathering_order(&chats)
            .into_iter()
            .map(|at| chats[at].identity)
            .collect();
        assert_eq!(
            order,
            ["root", "middle", "leaf", "second", "other", "orphan"]
        );
        let gathered: Vec<TreeChat<'_>> = tree_gathering_order(&chats)
            .into_iter()
            .map(|at| chats[at])
            .collect();
        assert_eq!(
            tree_gathering_order(&gathered),
            (0..gathered.len()).collect::<Vec<_>>(),
            "a gathered list stays as it is"
        );
        assert_eq!(arranged_chat_depths(&gathered), [0, 1, 2, 1, 0, 0]);
    }

    #[test]
    fn records_that_name_each_other_still_list_every_chat_once() {
        let chats = [
            chat("a", Some("b")),
            chat("b", Some("a")),
            chat("c", Some("c")),
            chat("d", Some("a")),
        ];
        let mut order = tree_gathering_order(&chats);
        assert_eq!(order.len(), chats.len());
        order.sort_unstable();
        assert_eq!(order, [0, 1, 2, 3]);
        let rows = nest_listed_chats(&chats, &[0, 1, 2, 3], true);
        assert_eq!(rows.len(), chats.len());
    }

    #[test]
    fn a_folded_coordinator_hides_everything_under_it_and_nothing_else() {
        let mut chats = vec![
            chat("root", None),
            chat("middle", Some("root")),
            chat("leaf", Some("middle")),
            chat("second", Some("root")),
            chat("other", None),
        ];
        let listed = [0, 1, 2, 3, 4];
        let shown = |chats: &[TreeChat<'_>]| -> Vec<(usize, usize, Option<usize>, bool, bool)> {
            nest_listed_chats(chats, &listed, false)
                .into_iter()
                .map(|row| {
                    (
                        row.index,
                        row.depth,
                        row.parent_row,
                        row.has_children,
                        row.collapsed,
                    )
                })
                .collect()
        };
        assert_eq!(
            shown(&chats),
            [
                (0, 0, None, true, false),
                (1, 1, Some(0), true, false),
                (2, 2, Some(1), false, false),
                (3, 1, Some(0), false, false),
                (4, 0, None, false, false),
            ]
        );
        chats[1].collapsed = true;
        assert_eq!(
            shown(&chats),
            [
                (0, 0, None, true, false),
                (1, 1, Some(0), true, true),
                (3, 1, Some(0), false, false),
                (4, 0, None, false, false),
            ]
        );
        chats[0].collapsed = true;
        assert_eq!(
            shown(&chats),
            [(0, 0, None, true, true), (4, 0, None, false, false)]
        );
        chats[4].collapsed = true;
        assert_eq!(
            shown(&chats)[1],
            (4, 0, None, false, false),
            "a chat with nothing under it has nothing to fold"
        );
    }

    #[test]
    fn a_chat_stands_under_the_nearest_of_its_coordinators_the_view_lists() {
        let chats = [
            chat("root", None),
            chat("archived-middle", Some("root")),
            chat("leaf", Some("archived-middle")),
        ];
        let rows = nest_listed_chats(&chats, &[0, 2], false);
        assert_eq!(
            rows.iter()
                .map(|row| (row.index, row.depth))
                .collect::<Vec<_>>(),
            [(0, 0), (2, 1)]
        );
        let alone = nest_listed_chats(&chats, &[2], false);
        assert_eq!(alone[0].depth, 0, "with no coordinator listed it is a root");
    }

    #[test]
    fn the_archive_gathers_each_subtree_out_of_its_creation_order() {
        let chats = [
            chat("root", None),
            chat("between", None),
            chat("child", Some("root")),
        ];
        let rows = nest_listed_chats(&chats, &[0, 1, 2], true);
        assert_eq!(
            rows.iter()
                .map(|row| (row.index, row.depth))
                .collect::<Vec<_>>(),
            [(0, 0), (2, 1), (1, 0)]
        );
        let unregathered = nest_listed_chats(&chats, &[0, 1, 2], false);
        assert_eq!(
            unregathered.iter().map(|row| row.depth).collect::<Vec<_>>(),
            [0, 0, 0],
            "a chat its coordinator is not right above is never drawn under another"
        );
    }

    #[test]
    fn a_drag_carries_a_coordinator_with_everything_under_it() {
        let groups = [None, None, None, None, None];
        let depths = [0, 1, 2, 1, 0];
        assert_eq!(chat_block(&groups, &depths, 0), 0..4);
        assert_eq!(chat_block(&groups, &depths, 1), 1..3);
        assert_eq!(chat_block(&groups, &depths, 2), 2..3);
        assert_eq!(chat_block(&groups, &depths, 4), 4..5);
        assert!(chat_block(&groups, &depths, 5).is_empty());
    }

    #[test]
    fn a_fan_out_of_coordinators_is_carried_with_every_subtree() {
        let groups = [
            Some("fan"),
            None,
            Some("fan"),
            None,
            None,
            Some("fan"),
            None,
        ];
        let depths = [0, 1, 0, 1, 2, 0, 0];
        for index in [0, 2, 5] {
            assert_eq!(chat_block(&groups, &depths, index), 0..6, "chat {index}");
        }
        assert_eq!(chat_block(&groups, &depths, 3), 3..5);
        assert_eq!(chat_block(&groups, &depths, 6), 6..7);
    }

    fn spent(claude_usd: f64) -> ChatSpend {
        ChatSpend {
            claude_usd,
            codex_usd: BTreeMap::new(),
        }
    }

    #[test]
    fn a_coordinator_counts_every_chat_below_it_once_and_no_chat_twice() {
        let chats = [
            chat("leaf", Some("middle")),
            chat("second", Some("root")),
            chat("other", None),
            chat("middle", Some("root")),
            chat("root", None),
        ];
        let mut leaf = spent(8.0);
        leaf.codex_usd.insert("codex:model".to_owned(), 0.5);
        let own = [leaf, spent(4.0), spent(16.0), spent(2.0), spent(1.0)];
        let spends: Vec<&ChatSpend> = own.iter().collect();
        let totals = tree_spends_of(&chats, &spends);
        assert_eq!(
            totals.keys().copied().collect::<Vec<_>>(),
            [3, 4],
            "only a chat with chats below it has a tree's figure"
        );
        let mut middle = spent(10.0);
        middle.codex_usd.insert("codex:model".to_owned(), 0.5);
        assert_eq!(
            totals[&3],
            TreeSpend {
                spend: middle,
                chats_below: 1,
                unreadable: 0
            }
        );
        let mut root = spent(15.0);
        root.codex_usd.insert("codex:model".to_owned(), 0.5);
        assert_eq!(
            totals[&4],
            TreeSpend {
                spend: root,
                chats_below: 3,
                unreadable: 0
            },
            "a coordinator adds each chat below it once, the coordinator under \
             it as itself rather than as its tree's figure"
        );
        // Guards against double-counting: total across all chats uses raw spends (31.5), not
        // row-displayed tree totals.
        assert_eq!(ChatSpend::sum(spends.iter().copied()).total_usd(), 31.5);
    }

    #[test]
    fn a_tree_that_reported_nothing_shows_nothing_and_a_child_alone_shows_its_cost() {
        let chats = [chat("root", None), chat("child", Some("root"))];
        let quiet = [ChatSpend::default(), ChatSpend::default()];
        let totals = tree_spends_of(&chats, &quiet.iter().collect::<Vec<_>>());
        assert_eq!(totals[&0].chats_below, 1);
        assert_eq!(
            totals[&0].spend.compact_label(),
            None,
            "a tree nothing has reported a cost for shows no figure"
        );
        let paid = [ChatSpend::default(), spent(3.0)];
        let totals = tree_spends_of(&chats, &paid.iter().collect::<Vec<_>>());
        assert_eq!(
            totals[&0].spend.label().as_deref(),
            Some("$3.00"),
            "a coordinator that spent nothing itself still shows its tree's cost"
        );
    }

    #[test]
    fn records_in_a_ring_or_naming_a_missing_coordinator_count_each_chat_once() {
        let chats = [
            chat("a", Some("b")),
            chat("b", Some("a")),
            chat("c", Some("gone")),
            chat("d", Some("c")),
        ];
        let own = [spent(1.0), spent(2.0), spent(4.0), spent(8.0)];
        let totals = tree_spends_of(&chats, &own.iter().collect::<Vec<_>>());
        for ring in [0, 1] {
            assert_eq!(
                totals[&ring],
                TreeSpend {
                    spend: spent(3.0),
                    chats_below: 1,
                    unreadable: 0
                },
                "chat {ring}"
            );
        }
        assert_eq!(
            totals[&2],
            TreeSpend {
                spend: spent(12.0),
                chats_below: 1,
                unreadable: 0
            },
            "a chat whose coordinator is gone still holds its own tree"
        );
        assert!(!totals.contains_key(&3));
    }

    #[test]
    fn indentation_stops_where_the_row_would_lose_its_room() {
        assert_eq!(chat_tree_indent(0, MIN_SIDEBAR_WIDTH), 0);
        assert_eq!(chat_tree_indent(1, DEFAULT_SIDEBAR_WIDTH), CHAT_TREE_INDENT);
        for sidebar in [MIN_SIDEBAR_WIDTH, DEFAULT_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH] {
            for depth in 0..40 {
                let width = sidebar - SIDEBAR_PADDING * 2 - chat_tree_indent(depth, sidebar);
                assert!(
                    width >= CHAT_TREE_MIN_ROW_WIDTH.min(sidebar - SIDEBAR_PADDING * 2),
                    "depth {depth} in a {sidebar} sidebar leaves {width}"
                );
            }
        }
        assert!(
            chat_tree_indent(2, MIN_SIDEBAR_WIDTH) > chat_tree_indent(1, MIN_SIDEBAR_WIDTH),
            "the narrowest sidebar still tells two depths apart"
        );
    }

    #[test]
    fn every_chat_hanging_from_one_coordinator_shares_its_guide() {
        let rows = [
            Some((0, None)),
            Some((1, Some(0))),
            Some((2, Some(1))),
            None,
            Some((3, Some(0))),
        ];
        let guides = chat_tree_guides(&rows);
        assert_eq!(
            guides
                .iter()
                .map(|guide| (guide.parent_row, guide.child_rows.clone()))
                .collect::<Vec<_>>(),
            [(0, vec![1, 4]), (1, vec![2])]
        );
    }
}

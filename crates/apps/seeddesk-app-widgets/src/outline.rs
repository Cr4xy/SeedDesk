//! Outline projection over an existing crate::table list (unlike standalone crate::tree): keeps
//! siblings sorted by table columns inside each branch.
//! Windows own open/closed state across item reloads by stable identity.

use std::cmp::Ordering;

use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::keys::Key;

/// Parent-child forest built once per item snapshot; out-of-bounds, self, and cycle-closing links
/// are dropped so affected items become roots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Forest {
    parent: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    roots: Vec<usize>,
}

impl Forest {
    pub fn new(len: usize, parent: impl Fn(usize) -> Option<usize>) -> Self {
        let mut links: Vec<Option<usize>> = (0..len)
            .map(|index| parent(index).filter(|parent| *parent < len && *parent != index))
            .collect();
        // 3-state walk (unvisited/walking/settled) breaks any cycle at the closing link in O(N)
        // total steps.
        let (unvisited, walking, settled) = (0_u8, 1_u8, 2_u8);
        let mut state = vec![unvisited; len];
        let mut path = Vec::new();
        for start in 0..len {
            let mut at = start;
            path.clear();
            loop {
                if state[at] != unvisited {
                    if state[at] == walking {
                        if let Some(last) = path.last() {
                            links[*last] = None;
                        }
                    }
                    break;
                }
                state[at] = walking;
                path.push(at);
                match links[at] {
                    Some(next) => at = next,
                    None => break,
                }
            }
            for item in &path {
                state[*item] = settled;
            }
        }
        let mut children = vec![Vec::new(); len];
        let mut roots = Vec::new();
        for (index, link) in links.iter().enumerate() {
            match link {
                Some(parent) => children[*parent].push(index),
                None => roots.push(index),
            }
        }
        Self {
            parent: links,
            children,
            roots,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.parent.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.parent.is_empty()
    }

    #[must_use]
    pub fn parent(&self, index: usize) -> Option<usize> {
        self.parent.get(index).copied().flatten()
    }

    #[must_use]
    pub fn children(&self, index: usize) -> &[usize] {
        self.children.get(index).map_or(&[], Vec::as_slice)
    }

    #[must_use]
    pub fn roots(&self) -> &[usize] {
        &self.roots
    }

    pub fn ancestors(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(self.parent(index), |at| self.parent(*at))
    }

    #[must_use]
    pub fn descendants(&self, index: usize) -> Vec<usize> {
        let mut found = Vec::new();
        let mut pending: Vec<usize> = self.children(index).iter().rev().copied().collect();
        while let Some(at) = pending.pop() {
            found.push(at);
            pending.extend(self.children(at).iter().rev());
        }
        found
    }

    #[must_use]
    pub fn bottom_up(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.len());
        let mut pending: Vec<(usize, bool)> =
            self.roots.iter().map(|root| (*root, false)).collect();
        while let Some((at, expanded)) = pending.pop() {
            if expanded {
                order.push(at);
            } else {
                pending.push((at, true));
                pending.extend(self.children(at).iter().map(|child| (*child, false)));
            }
        }
        order
    }

    /// Projects visible rows top-to-bottom: an item is shown only if all ancestors are also shown
    /// (filters must keep match ancestors).
    /// Closed branches hide descendants and report only the count of shown items they hide.
    pub fn rows(
        &self,
        shown: impl Fn(usize) -> bool,
        open: impl Fn(usize) -> bool,
        mut order: impl FnMut(usize, usize) -> Ordering,
    ) -> Vec<Row> {
        let len = self.len();
        let mut below = vec![0_usize; len];
        let mut visible = vec![false; len];
        for at in self.bottom_up() {
            if !shown(at) {
                continue;
            }
            visible[at] = true;
            if let Some(parent) = self.parent(at) {
                below[parent] += below[at] + 1;
            }
        }
        for at in self.top_down() {
            if visible[at] && self.parent(at).is_some_and(|parent| !visible[parent]) {
                visible[at] = false;
            }
        }
        let mut rows = Vec::new();
        let mut pending: Vec<(usize, usize)> = sorted(&self.roots, &visible, &mut order)
            .into_iter()
            .rev()
            .map(|root| (root, 0))
            .collect();
        while let Some((at, depth)) = pending.pop() {
            let children = self.children(at).iter().any(|child| visible[*child]);
            let branch = if !children {
                Branch::Leaf
            } else if open(at) {
                Branch::Open
            } else {
                Branch::Closed { hidden: below[at] }
            };
            rows.push(Row {
                item: at,
                depth,
                branch,
            });
            if branch == Branch::Open {
                pending.extend(
                    sorted(self.children(at), &visible, &mut order)
                        .into_iter()
                        .rev()
                        .map(|child| (child, depth + 1)),
                );
            }
        }
        rows
    }

    fn top_down(&self) -> Vec<usize> {
        let mut order = self.bottom_up();
        order.reverse();
        order
    }
}

fn sorted(
    items: &[usize],
    visible: &[bool],
    order: &mut dyn FnMut(usize, usize) -> Ordering,
) -> Vec<usize> {
    let mut items: Vec<usize> = items.iter().copied().filter(|at| visible[*at]).collect();
    items.sort_by(|left, right| order(*left, *right));
    items
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub item: usize,
    pub depth: usize,
    pub branch: Branch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch {
    Leaf,
    Open,
    /// What stands under it is hidden: this many rows, however deep.
    Closed {
        hidden: usize,
    },
}

impl Branch {
    #[must_use]
    pub const fn has_children(self) -> bool {
        !matches!(self, Self::Leaf)
    }
}

/// Tree navigation result: Right opens a closed branch or steps into an open one; Left closes an
/// open branch or jumps to its parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Open(usize),
    Close(usize),
    Select(usize),
}

/// Maps key at row at to a Step; parent lookup needs only rows because a row's parent is the
/// nearest preceding row with smaller depth.
#[must_use]
pub fn step(rows: &[Row], at: usize, key: Key) -> Option<Step> {
    let row = rows.get(at)?;
    match (key, row.branch) {
        (Key::Right, Branch::Closed { .. }) => Some(Step::Open(row.item)),
        (Key::Right, Branch::Open) => rows
            .get(at + 1)
            .filter(|next| next.depth > row.depth)
            .map(|_| Step::Select(at + 1)),
        (Key::Left, Branch::Open) => Some(Step::Close(row.item)),
        (Key::Left, _) => rows[..at]
            .iter()
            .rposition(|each| each.depth < row.depth)
            .map(Step::Select),
        _ => None,
    }
}

/// Splits area into (arrow_rect, text_rect) indented by depth * step; reserves arrow space even for
/// leaves so labels at the same depth align.
#[must_use]
pub fn indent(area: Rect, depth: usize, step: i32) -> (Rect, Rect) {
    let step = step.max(0);
    let inset = i32::try_from(depth)
        .unwrap_or(i32::MAX)
        .saturating_mul(step)
        .min(area.width.max(0));
    let arrow = step.min((area.width - inset).max(0));
    let disclosure = Rect::new(area.x + inset, area.y, arrow, area.height);
    let rest = Rect::new(
        disclosure.right(),
        area.y,
        (area.right() - disclosure.right()).max(0),
        area.height,
    );
    (disclosure, rest)
}

/// Draws a disclosure arrow (down when open, right when closed) in ink; shared with crate::tree.
pub fn paint_disclosure(canvas: &mut Canvas, area: Rect, open: bool, ink: u32) {
    if area.is_empty() {
        return;
    }
    let c = (f64::from(area.centre_x()), f64::from(area.centre_y()));
    let points = if open {
        [(c.0 - 4., c.1 - 2.), (c.0, c.1 + 2.), (c.0 + 4., c.1 - 2.)]
    } else {
        [(c.0 - 2., c.1 - 4.), (c.0 + 2., c.1), (c.0 - 2., c.1 + 4.)]
    };
    canvas.line(points[0], points[1], 1.5, ink);
    canvas.line(points[1], points[2], 1.5, ink);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forest() -> Forest {
        let parents = [None, Some(0), Some(0), Some(1), None];
        Forest::new(parents.len(), |index| parents[index])
    }

    fn items(rows: &[Row]) -> Vec<(usize, usize)> {
        rows.iter().map(|row| (row.item, row.depth)).collect()
    }

    #[test]
    fn every_branch_stands_under_its_row_and_siblings_take_the_windows_order() {
        let forest = forest();
        let ascending = forest.rows(|_| true, |_| true, |left, right| left.cmp(&right));
        assert_eq!(items(&ascending), [(0, 0), (1, 1), (3, 2), (2, 1), (4, 0)]);
        let descending = forest.rows(|_| true, |_| true, |left, right| right.cmp(&left));
        assert_eq!(items(&descending), [(4, 0), (0, 0), (2, 1), (1, 1), (3, 2)]);
        assert_eq!(ascending[0].branch, Branch::Open);
        assert_eq!(ascending[2].branch, Branch::Leaf);
    }

    #[test]
    fn a_closed_branch_hides_everything_under_it_and_says_how_much() {
        let forest = forest();
        let rows = forest.rows(|_| true, |item| item != 0, |left, right| left.cmp(&right));
        assert_eq!(items(&rows), [(0, 0), (4, 0)]);
        assert_eq!(rows[0].branch, Branch::Closed { hidden: 3 });
    }

    #[test]
    fn a_narrowed_list_keeps_what_a_match_stands_under_and_drops_the_rest() {
        let forest = forest();
        let wanted = |item: usize| item == 3;
        let shown = |item: usize| wanted(item) || forest.descendants(item).into_iter().any(wanted);
        let rows = forest.rows(shown, |_| true, |left, right| left.cmp(&right));
        assert_eq!(items(&rows), [(0, 0), (1, 1), (3, 2)]);
        assert_eq!(rows[2].branch, Branch::Leaf);
    }

    #[test]
    fn missing_self_and_looping_links_leave_their_item_at_the_top() {
        let parents = [Some(1), Some(2), Some(0), Some(3), Some(9)];
        let forest = Forest::new(parents.len(), |index| parents[index]);
        let rows = forest.rows(|_| true, |_| true, |left, right| left.cmp(&right));
        assert_eq!(rows.len(), parents.len(), "every item stands exactly once");
        assert!(forest.roots().contains(&3));
        assert!(forest.roots().contains(&4));
        assert_eq!(
            forest.roots().iter().filter(|root| **root < 3).count(),
            1,
            "the loop is broken in one place"
        );
    }

    #[test]
    fn descendants_ancestors_and_the_bottom_up_order_agree() {
        let forest = forest();
        assert_eq!(forest.descendants(0), [1, 3, 2]);
        assert_eq!(forest.ancestors(3).collect::<Vec<_>>(), [1, 0]);
        let order = forest.bottom_up();
        let place = |item: usize| order.iter().position(|each| *each == item).unwrap();
        for item in 0..forest.len() {
            if let Some(parent) = forest.parent(item) {
                assert!(place(item) < place(parent));
            }
        }
    }

    #[test]
    fn left_and_right_open_close_and_step_like_a_file_tree() {
        let forest = forest();
        let open = forest.rows(|_| true, |_| true, |left, right| left.cmp(&right));
        assert_eq!(step(&open, 0, Key::Right), Some(Step::Select(1)));
        assert_eq!(step(&open, 0, Key::Left), Some(Step::Close(0)));
        assert_eq!(step(&open, 2, Key::Left), Some(Step::Select(1)));
        assert_eq!(step(&open, 2, Key::Right), None);
        assert_eq!(step(&open, 4, Key::Left), None);
        let closed = forest.rows(|_| true, |item| item != 0, |left, right| left.cmp(&right));
        assert_eq!(step(&closed, 0, Key::Right), Some(Step::Open(0)));
    }

    #[test]
    fn the_indent_reserves_the_arrow_room_on_every_row() {
        let area = Rect::new(10, 0, 200, 20);
        let (arrow, rest) = indent(area, 0, 16);
        assert_eq!((arrow.x, arrow.width, rest.x), (10, 16, 26));
        let (arrow, rest) = indent(area, 2, 16);
        assert_eq!((arrow.x, rest.x, rest.right()), (42, 58, 210));
        let (arrow, rest) = indent(Rect::new(0, 0, 20, 20), 5, 16);
        assert!(
            arrow.is_empty() && rest.is_empty(),
            "a narrow cell holds no indent past its edge"
        );
    }
}

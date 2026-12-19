//! Lazy tree widget with stable IDs (`Event::Load` answered via `complete`; no I/O inside the
//! control), shared row painter, and Point at... support.
//! Icons (`Common` or `Arc<Picture>`) reserve layout space before the label via `Node::with_icon`.
use std::{collections::HashSet, hash::Hash, sync::Arc};

mod paged;
pub use paged::{Missing, MissingPlaced, PageRequest, PagedChildren, WindowLayout, WindowRow};
#[cfg(test)]
mod paged_tests;

use crate::{
    canvas::Canvas,
    geom::Rect,
    icon::{self, Common},
    keys::Key,
    text::{Align, Text},
    theme,
    widget::{Hierarchy, WidgetInteractionState, WidgetRegion, WidgetSource},
    widget_source,
};
pub const SOURCES: [WidgetSource; 4] = [DEFINITION, DRAW, HIT_TEST, ACTION];
const DEFINITION: WidgetSource = widget_source!(Definition);

/// Artwork before a row's label. Bitmap pixels are shared when a tree is
/// cloned or the same picture also appears in a heading or search result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Icon {
    Common(Common),
    Picture(Arc<crate::picture::Picture>),
    /// A coloured picture that a theme may have drawn as a mark of the icon
    /// set instead (`icon::draw_artwork`).
    Artwork {
        picture: Arc<crate::picture::Picture>,
        mark: seeddesk_ui::appearance::icon_set::Icon,
    },
}
impl From<Common> for Icon {
    fn from(value: Common) -> Self {
        Self::Common(value)
    }
}
impl From<Arc<crate::picture::Picture>> for Icon {
    fn from(value: Arc<crate::picture::Picture>) -> Self {
        Self::Picture(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Children<K> {
    Leaf,
    Unloaded,
    Loading,
    Failed(String),
    Loaded(Vec<Node<K>>),
    /// An immutable, indexed provider snapshot. Only requested payload and
    /// explicitly opened subbranches are resident; see [`Tree::set_paged_children`].
    Paged(PagedChildren<K>),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node<K> {
    pub id: K,
    pub label: String,
    pub icon: Option<Icon>,
    pub detail: Option<String>,
    pub children: Children<K>,
    pub expanded: bool,
    /// Override for a row with two lines or an application-specific size.
    pub height: Option<i32>,
}
impl<K> Node<K> {
    pub fn leaf(id: K, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            icon: None,
            detail: None,
            children: Children::Leaf,
            expanded: false,
            height: None,
        }
    }
    pub fn lazy(id: K, label: impl Into<String>) -> Self {
        Self {
            children: Children::Unloaded,
            ..Self::leaf(id, label)
        }
    }
    pub fn branch(id: K, label: impl Into<String>, children: Vec<Self>) -> Self {
        Self {
            children: Children::Loaded(children),
            ..Self::leaf(id, label)
        }
    }
    pub fn branchable(&self) -> bool {
        !matches!(self.children, Children::Leaf)
    }
    pub fn with_icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event<K> {
    None,
    Selected(K),
    Load(K),
    Activated(K),
    Expanded(K),
    Collapsed(K),
}
#[derive(Clone, Debug)]
pub struct Tree<K> {
    roots: Vec<Node<K>>,
    selected: Option<K>,
    selected_path: Option<Vec<usize>>,
    pending: Option<paged::Pending>,
}
#[derive(Clone, Copy, Debug)]
pub struct Row<'a, K> {
    pub node: &'a Node<K>,
    pub depth: usize,
}
impl<K: Clone + Eq> Tree<K> {
    /// Duplicate identities are rejected, including within a loaded subtree.
    pub fn new(roots: Vec<Node<K>>) -> Result<Self, &'static str>
    where
        K: Hash,
    {
        if !unique(&roots) {
            return Err("Tree identities must be unique");
        }
        let selected = roots.first().map(|n| n.id.clone());
        paged::capacity(&roots).ok_or("Tree row count exceeds the machine limit")?;
        let selected_path = selected.as_ref().map(|_| vec![0]);
        Ok(Self {
            roots,
            selected,
            selected_path,
            pending: None,
        })
    }
    /// Replaces top-level roots atomically (no-op on duplicate IDs or row-limit overflow):
    /// surviving roots without new children keep existing children/loading/expanded state while
    /// updating caption/artwork; removed roots drop children and selection.
    /// Paged selections and pending navigation follow reordered retained roots even outside the
    /// resident window.
    pub fn set_roots(&mut self, roots: Vec<Node<K>>) -> Result<(), &'static str>
    where
        K: Hash,
    {
        let mut retained = vec![None; self.roots.len()];
        let roots = roots
            .into_iter()
            .enumerate()
            .map(|(index, mut root)| {
                if matches!(root.children, Children::Unloaded) {
                    if let Some((old_index, kept)) = self
                        .roots
                        .iter()
                        .enumerate()
                        .find(|(_, kept)| kept.id == root.id && kept.branchable())
                    {
                        root.children = kept.children.clone();
                        root.expanded = kept.expanded;
                        retained[old_index] = Some(index);
                    }
                }
                root
            })
            .collect::<Vec<_>>();
        if !unique(&roots) {
            return Err("Tree identities must be unique");
        }
        paged::capacity(&roots).ok_or("Tree row count exceeds the machine limit")?;
        self.reconcile_root_paths(&roots, &retained);
        self.roots = roots;
        Ok(())
    }
    pub fn reword(&mut self, id: &K, label: impl Into<String>) -> bool {
        let Some(node) = find_mut(&mut self.roots, id) else {
            return false;
        };
        let label = label.into();
        if node.label == label {
            return false;
        }
        node.label = label;
        true
    }
    pub fn set_detail(&mut self, id: &K, detail: Option<String>, height: Option<i32>) -> bool {
        // Virtual siblings use one declared height even while their payload
        // is absent. A conflicting override would make hit testing ambiguous.
        if height.is_some() && paged::is_paged_child(&self.roots, id) {
            return false;
        }
        let Some(node) = find_mut(&mut self.roots, id) else {
            return false;
        };
        node.detail = detail;
        node.height = height;
        true
    }
    pub fn selected(&self) -> Option<&K> {
        self.selected.as_ref()
    }
    pub fn interaction(&self, id: &K) -> WidgetInteractionState {
        let node = find(&self.roots, id);
        WidgetInteractionState {
            interactive: node.is_some(),
            enabled: node.is_some(),
            supports_press: node.is_some(),
            selected: node.map(|_| self.selected.as_ref() == Some(id)),
            expanded: node.filter(|n| n.branchable()).map(|n| n.expanded),
            ..Default::default()
        }
    }
    pub fn deselect(&mut self) -> bool {
        self.selected_path = None;
        self.pending = None;
        self.selected.take().is_some()
    }
    pub fn select(&mut self, id: &K) -> bool {
        if self.selected.as_ref() == Some(id) {
            self.pending = None;
            return false;
        }
        if find(&self.roots, id).is_none() {
            return false;
        }
        reveal(&mut self.roots, id);
        self.selected_path = paged::path_to(&self.roots, id);
        self.pending = None;
        self.selected = Some(id.clone());
        true
    }
    /// Resident visible rows only; paged trees must use row_count/visible_rows.
    pub fn rows(&self) -> Vec<Row<'_, K>> {
        fn visit<'a, K>(nodes: &'a [Node<K>], depth: usize, rows: &mut Vec<Row<'a, K>>) {
            for node in nodes {
                rows.push(Row { node, depth });
                if node.expanded {
                    if let Children::Loaded(children) = &node.children {
                        visit(children, depth + 1, rows);
                    } else if let Children::Paged(children) = &node.children {
                        for child in children.nodes.values() {
                            visit(std::slice::from_ref(child), depth + 1, rows);
                        }
                    }
                }
            }
        }
        let mut rows = Vec::new();
        visit(&self.roots, 0, &mut rows);
        rows
    }
    pub fn toggle(&mut self, id: &K) -> Event<K> {
        let path = paged::path_to(&self.roots, id);
        let Some(node) = find_mut(&mut self.roots, id) else {
            return Event::None;
        };
        if !node.branchable() {
            return Event::None;
        }
        node.expanded = !node.expanded;
        if !node.expanded {
            if let Some(path) = &path {
                if self
                    .selected_path
                    .as_ref()
                    .is_some_and(|s| s.len() > path.len() && s.starts_with(path))
                {
                    self.selected = Some(id.clone());
                    self.selected_path = Some(path.clone());
                }
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.path.starts_with(path))
                {
                    self.pending = None;
                }
            }
            return Event::Collapsed(id.clone());
        }
        if matches!(node.children, Children::Unloaded | Children::Failed(_)) {
            node.children = Children::Loading;
            Event::Load(id.clone())
        } else {
            Event::Expanded(id.clone())
        }
    }
    /// Late answers for branches no longer loading are ignored. An answer
    /// received after collapse is retained, and appears when reopened.
    pub fn complete(
        &mut self,
        id: &K,
        children: Result<Vec<Node<K>>, String>,
    ) -> Result<bool, &'static str>
    where
        K: Hash,
    {
        let Some(node) = find(&self.roots, id) else {
            return Ok(false);
        };
        if !matches!(node.children, Children::Loading) {
            return Ok(false);
        }
        if let Ok(children) = &children {
            let old =
                paged::capacity(&self.roots).ok_or("Tree row count exceeds the machine limit")?;
            old.checked_add(
                paged::capacity(children).ok_or("Tree row count exceeds the machine limit")?,
            )
            .ok_or("Tree row count exceeds the machine limit")?;
            // The loading target has no loaded children. Validate retained and
            // incoming identities together without cloning either subtree.
            let mut ids = HashSet::new();
            if !insert_unique(&self.roots, &mut ids) || !insert_unique(children, &mut ids) {
                find_mut(&mut self.roots, id).unwrap().children =
                    Children::Failed("Tree identities must be unique".into());
                return Err("Tree identities must be unique");
            }
        }
        find_mut(&mut self.roots, id).unwrap().children = match children {
            Ok(c) => Children::Loaded(c),
            Err(e) => Children::Failed(e),
        };
        Ok(true)
    }
    pub fn key(&mut self, key: Key) -> Event<K> {
        self.indexed_key(key)
    }
    pub fn click(&mut self, layout: &Layout<K>, x: f64, y: f64) -> Event<K> {
        let Some(row) = layout.at(x, y) else {
            return Event::None;
        };
        let id = row.id.clone();
        if row.disclosure.holds(x, y) {
            self.toggle(&id)
        } else if self.select(&id) {
            Event::Selected(id)
        } else {
            Event::None
        }
    }
    pub fn layout(&self, view: Rect, offset: i32, style: &Style) -> Layout<K> {
        let mut y = view.y - offset;
        let mut rows = Vec::new();
        for r in self.rows() {
            let height = r.node.height.unwrap_or(style.height).max(1);
            let area = Rect::new(view.x, y, view.width, height);
            rows.push(place_row(r.node, r.depth, area, view, style));
            y += height;
        }
        Layout {
            view,
            rows,
            content: y - view.y + offset,
        }
    }
    pub fn paint(
        &self,
        canvas: &mut Canvas,
        text: &Text,
        layout: &Layout<K>,
        style: &Style,
        hover: Option<&K>,
        focused: bool,
    ) {
        self.paint_styled(canvas, text, layout, |_| *style, hover, focused);
    }
    pub fn paint_styled(
        &self,
        canvas: &mut Canvas,
        text: &Text,
        layout: &Layout<K>,
        mut style: impl FnMut(&Row<'_, K>) -> Style,
        hover: Option<&K>,
        focused: bool,
    ) {
        canvas.clipped(layout.view, |canvas| {
            self.with_placed_rows(layout, |row, placed| {
                if placed.visible.is_empty() {
                    return;
                }
                paint_row(
                    canvas,
                    text,
                    row,
                    placed,
                    &style(row),
                    RowState {
                        selected: self.selected.as_ref() == Some(&row.node.id),
                        hovered: hover == Some(&row.node.id),
                        focused,
                    },
                );
            });
        });
    }
    pub fn inspect(
        &self,
        nodes: &mut Hierarchy,
        layout: &Layout<K>,
        name: &str,
        x: f64,
        y: f64,
    ) -> bool {
        if !layout.view.holds(x, y) {
            return false;
        }
        nodes.push(
            name,
            "tree",
            false,
            WidgetRegion::logical(layout.view),
            &SOURCES,
        );
        if let Some(p) = layout.at(x, y) {
            if let Some(n) = find(&self.roots, &p.id) {
                nodes.push(
                    &n.label,
                    "tree-item",
                    true,
                    WidgetRegion::logical(p.visible),
                    &SOURCES,
                );
                if p.disclosure.holds(x, y) {
                    nodes.push(
                        if n.expanded { "Collapse" } else { "Expand" },
                        "button",
                        true,
                        WidgetRegion::logical(p.disclosure),
                        &SOURCES,
                    );
                }
            }
        }
        true
    }
}
const ACTION: WidgetSource = widget_source!(Action);
fn reveal<K: Eq>(nodes: &mut [Node<K>], id: &K) -> bool {
    for node in nodes {
        if &node.id == id {
            return true;
        }
        if let Children::Loaded(children) = &mut node.children {
            if reveal(children, id) {
                node.expanded = true;
                return true;
            }
        } else if let Children::Paged(children) = &mut node.children {
            for child in children.nodes.values_mut() {
                if reveal(std::slice::from_mut(child), id) {
                    node.expanded = true;
                    return true;
                }
            }
        }
    }
    false
}
fn find<'a, K: Eq>(nodes: &'a [Node<K>], id: &K) -> Option<&'a Node<K>> {
    for n in nodes {
        if &n.id == id {
            return Some(n);
        }
        if let Children::Loaded(c) = &n.children {
            if let Some(found) = find(c, id) {
                return Some(found);
            }
        } else if let Children::Paged(c) = &n.children {
            for child in c.nodes.values() {
                if let Some(found) = find(std::slice::from_ref(child), id) {
                    return Some(found);
                }
            }
        }
    }
    None
}
fn find_mut<'a, K: Eq>(nodes: &'a mut [Node<K>], id: &K) -> Option<&'a mut Node<K>> {
    for n in nodes {
        if &n.id == id {
            return Some(n);
        }
        match &mut n.children {
            Children::Loaded(c) => {
                if let Some(found) = find_mut(c, id) {
                    return Some(found);
                }
            }
            Children::Paged(c) => {
                for child in c.nodes.values_mut() {
                    if let Some(found) = find_mut(std::slice::from_mut(child), id) {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
    }
    None
}
fn unique<K: Eq + Hash>(nodes: &[Node<K>]) -> bool {
    insert_unique(nodes, &mut HashSet::new())
}
fn insert_unique<'a, K: Eq + Hash>(nodes: &'a [Node<K>], ids: &mut HashSet<&'a K>) -> bool {
    for node in nodes {
        if !ids.insert(&node.id) {
            return false;
        }
        if let Children::Loaded(children) = &node.children {
            if !insert_unique(children, ids) {
                return false;
            }
        } else if let Children::Paged(children) = &node.children {
            for child in children.nodes.values() {
                if !insert_unique(std::slice::from_ref(child), ids) {
                    return false;
                }
            }
        }
    }
    true
}
fn place_row<K: Clone>(
    node: &Node<K>,
    depth: usize,
    area: Rect,
    view: Rect,
    style: &Style,
) -> Placed<K> {
    let y = area.y;
    let height = area.height;
    let indent = i32::try_from(depth)
        .unwrap_or(i32::MAX)
        .saturating_mul(style.indent.max(0))
        .min(view.width.max(0));
    let disclosure_width = style.indent.max(0).min((view.width - indent).max(0));
    let disclosure = if node.branchable() {
        Rect::new(view.x + indent, y, disclosure_width, height).intersect(view)
    } else {
        Rect::EMPTY
    };
    let left = area.x + indent + disclosure_width;
    let size = if node.icon.is_some() {
        style
            .icon_size
            .max(0)
            .min(height)
            .min((area.right() - left).max(0))
    } else {
        0
    };
    let icon = if size > 0 {
        Rect::new(left, y + (height - size) / 2, size, size)
    } else {
        Rect::EMPTY
    };
    let label_left = if icon.is_empty() {
        left
    } else {
        icon.right()
            .saturating_add(style.icon_gap.max(0))
            .min(area.right())
    };
    Placed {
        id: node.id.clone(),
        area,
        visible: area.intersect(view),
        disclosure,
        icon,
        label: Rect::new(label_left, y, (area.right() - label_left).max(0), height),
        depth,
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placed<K> {
    pub id: K,
    pub area: Rect,
    pub visible: Rect,
    pub disclosure: Rect,
    /// Full artwork and label boxes; the tree painter clips them to its view.
    pub icon: Rect,
    pub label: Rect,
    pub depth: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout<K> {
    pub view: Rect,
    pub rows: Vec<Placed<K>>,
    pub content: i32,
}
impl<K> Layout<K> {
    pub fn at(&self, x: f64, y: f64) -> Option<&Placed<K>> {
        self.rows.iter().find(|r| r.visible.holds(x, y))
    }
}
const HIT_TEST: WidgetSource = widget_source!(HitTest);
impl<K: Eq> Layout<K> {
    /// Scroll just far enough to expose the selected row. The owner clamps
    /// this to its complete scroll range, which may include other controls.
    pub fn reveal(&self, id: &K, offset: i32) -> i32 {
        let Some(row) = self.rows.iter().find(|r| &r.id == id) else {
            return offset;
        };
        let delta = if row.area.y < self.view.y {
            row.area.y - self.view.y
        } else if row.area.bottom() > self.view.bottom() {
            (row.area.bottom() - self.view.bottom()).min(row.area.y - self.view.y)
        } else {
            0
        };
        offset.saturating_add(delta).max(0)
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub height: i32,
    pub indent: i32,
    pub icon_size: i32,
    pub icon_gap: i32,
    pub background: u32,
    pub chosen: u32,
    pub hover: u32,
    pub text: u32,
    pub muted: u32,
    pub chosen_text: u32,
    pub chosen_muted: u32,
    pub size: f32,
}
impl Default for Style {
    fn default() -> Self {
        Self {
            height: seeddesk_ui::appearance::metric(32),
            indent: seeddesk_ui::appearance::metric(20),
            icon_size: seeddesk_ui::appearance::metric(24),
            icon_gap: seeddesk_ui::appearance::metric(8),
            background: theme::role_chrome(),
            chosen: theme::row_selected(),
            hover: theme::role_row_hovered(),
            text: theme::role_text(),
            muted: theme::role_text_muted(),
            chosen_text: theme::role_text_strong(),
            chosen_muted: theme::role_text_muted(),
            size: theme::text_size(),
        }
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RowState {
    pub selected: bool,
    pub hovered: bool,
    pub focused: bool,
}
pub fn paint_row<K>(
    canvas: &mut Canvas,
    text: &Text,
    row: &Row<'_, K>,
    placed: &Placed<K>,
    style: &Style,
    state: RowState,
) {
    let _control = canvas.control_area(placed.area);
    let RowState {
        selected,
        hovered,
        focused,
    } = state;
    let ink = if selected {
        style.chosen_text
    } else {
        style.text
    };
    let muted = if selected {
        style.chosen_muted
    } else {
        style.muted
    };
    canvas.fill(
        placed.area,
        if selected {
            style.chosen
        } else if hovered {
            style.hover
        } else {
            style.background
        },
    );
    let words = placed.label;
    if !placed.icon.is_empty() {
        match &row.node.icon {
            Some(Icon::Common(picture)) => icon::draw(canvas, placed.icon, picture, ink),
            Some(Icon::Picture(picture)) => canvas.picture(placed.icon, picture),
            Some(Icon::Artwork { picture, mark }) => {
                icon::draw_artwork(canvas, placed.icon, picture, *mark, ink);
            }
            None => {}
        }
    }
    if row.node.branchable() {
        crate::outline::paint_disclosure(canvas, placed.disclosure, row.node.expanded, muted);
    }
    let detail = match &row.node.children {
        Children::Loading => Some("Loading…"),
        Children::Failed(e) => Some(e.as_str()),
        _ => row.node.detail.as_deref(),
    };
    if let Some(detail) = detail {
        let (title, under) = words.split_top(words.height / 2);
        text.draw_in(canvas, title, Align::Left, &row.node.label, style.size, ink);
        text.draw_in(
            canvas,
            under,
            Align::Left,
            detail,
            (style.size - 1.).max(8.),
            muted,
        );
    } else {
        text.draw_in(canvas, words, Align::Left, &row.node.label, style.size, ink);
    }
    if focused && selected {
        canvas.stroke(placed.area.inset(1), 1, theme::field_edge_focused());
    }
}
const DRAW: WidgetSource = widget_source!(Draw);
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icons_keep_disclosures_labels_and_details_in_separate_boxes() {
        let picture = Arc::new(crate::picture::Picture::new(2, 2, vec![0xffff0000; 4]).unwrap());
        let mut child = Node::leaf(2, "Child").with_icon(picture.clone());
        child.detail = Some("Detail".into());
        let mut root = Node::branch(1, "Root", vec![child]).with_icon(Common::Open);
        root.expanded = true;
        let mut tree = Tree::new(vec![root, Node::leaf(3, "Plain")]).unwrap();
        tree.select(&2);
        let style = Style {
            height: 40,
            indent: 20,
            icon_size: 24,
            icon_gap: 8,
            ..Default::default()
        };
        let layout = tree.layout(Rect::new(0, 0, 180, 120), 0, &style);
        assert!(layout.rows[0].disclosure.right() <= layout.rows[0].icon.x);
        for placed in &layout.rows[..2] {
            assert_eq!(placed.label.x, placed.icon.right() + style.icon_gap);
            assert_eq!(placed.icon.centre_y(), placed.area.centre_y());
        }
        assert_eq!(layout.rows[2].icon, Rect::EMPTY);
        assert_eq!(layout.rows[2].label.x, style.indent);
        let cloned = tree.clone();
        let Some(Icon::Picture(shared)) = &cloned.rows()[1].node.icon else {
            panic!("The bitmap was lost when the tree was cloned");
        };
        assert!(Arc::ptr_eq(shared, &picture));

        let text = Text::new().unwrap();
        let mut pixels = vec![0; 180 * 120 * 4];
        tree.paint(
            &mut Canvas::new(&mut pixels, 180, 120, 1),
            &text,
            &layout,
            &style,
            None,
            false,
        );
        for y in layout.rows[1].icon.y..layout.rows[1].icon.bottom() {
            for x in layout.rows[1].icon.x..layout.rows[1].icon.right() {
                let at = ((y * 180 + x) * 4) as usize;
                assert_eq!(&pixels[at..at + 4], &0xffff0000_u32.to_le_bytes());
            }
        }
        let area = layout.rows[0].icon;
        assert!(
            (area.y..area.bottom()).any(|y| (area.x..area.right()).any(|x| {
                let at = ((y * 180 + x) * 4) as usize;
                pixels[at..at + 4] == style.text.to_le_bytes()
            }))
        );
        let mut hierarchy = Hierarchy::new();
        let x = f64::from(layout.rows[1].icon.centre_x());
        let y = f64::from(layout.rows[1].icon.centre_y());
        tree.inspect(&mut hierarchy, &layout, "Pages", x, y);
        assert_eq!(
            hierarchy.finish(x, y).unwrap().nodes.last().unwrap().role,
            "tree-item"
        );
        assert_eq!(tree.click(&layout, x, y), Event::None);
    }

    #[test]
    fn scrolled_icons_are_clipped_and_scale_with_the_canvas() {
        let picture = Arc::new(crate::picture::Picture::new(1, 1, vec![0xffff0000]).unwrap());
        let tree = Tree::new(vec![Node::leaf(1, "").with_icon(picture)]).unwrap();
        let style = Style {
            height: 40,
            indent: 20,
            icon_size: 24,
            ..Default::default()
        };
        let text = Text::new().unwrap();
        for scale in [1, 2] {
            for width in [22, 60] {
                let layout = tree.layout(Rect::new(10, 10, width, 20), 13, &style);
                let (w, h) = (80 * scale, 50 * scale);
                let mut pixels = vec![0; (w * h * 4) as usize];
                tree.paint(
                    &mut Canvas::new(&mut pixels, w, h, scale),
                    &text,
                    &layout,
                    &style,
                    None,
                    false,
                );
                let icon = layout.rows[0].icon.intersect(layout.view);
                for y in 0..h {
                    for x in 0..w {
                        let at = ((y * w + x) * 4) as usize;
                        let colour = u32::from_le_bytes(pixels[at..at + 4].try_into().unwrap());
                        let logical = (x / scale, y / scale);
                        if icon.holds_pixel(logical.0, logical.1) {
                            assert_eq!(colour, 0xffff0000);
                        } else if !layout.view.holds_pixel(logical.0, logical.1) {
                            assert_eq!(colour, 0);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn painting_point_inspection_and_reveal_use_the_same_rows() {
        let mut tree =
            Tree::new(vec![Node::branch(1, "Root", vec![Node::leaf(2, "Child")])]).unwrap();
        tree.toggle(&1);
        tree.select(&2);
        let style = Style {
            height: 32,
            ..Default::default()
        };
        let layout = tree.layout(Rect::new(0, 0, 180, 48), 0, &style);
        assert_eq!(layout.reveal(&2, 0), 16);
        let text = Text::new().unwrap();
        let mut pixels = vec![0; 180 * 48 * 4];
        tree.paint(
            &mut Canvas::new(&mut pixels, 180, 48, 1),
            &text,
            &layout,
            &style,
            None,
            true,
        );
        crate::frame_png::keep(&pixels, 180, 48, 1);
        let offset = (40 * 180 + 5) * 4;
        assert_eq!(
            u32::from_le_bytes(pixels[offset..offset + 4].try_into().unwrap()),
            style.chosen
        );
        let mut hierarchy = Hierarchy::new();
        assert!(tree.inspect(&mut hierarchy, &layout, "Folders", 10., 10.));
        let answer = hierarchy.finish(10., 10.).unwrap();
        assert_eq!(answer.nodes.last().unwrap().label, "Collapse");
        assert!(answer
            .nodes
            .last()
            .unwrap()
            .sources
            .iter()
            .all(|s| s.file.ends_with("/tree.rs")));
        assert_eq!(tree.click(&layout, 10., 10.), Event::Collapsed(1));
        assert_eq!(tree.selected(), Some(&1));
    }
    #[test]
    fn lazy_children_load_once_and_late_answer_survives_collapse() {
        let mut tree = Tree::new(vec![Node::lazy(1, "Folders")]).unwrap();
        assert_eq!(tree.toggle(&1), Event::Load(1));
        assert_eq!(tree.toggle(&1), Event::Collapsed(1));
        assert!(tree.complete(&1, Ok(vec![Node::leaf(2, "Child")])).unwrap());
        assert_eq!(tree.rows().len(), 1);
        assert_eq!(tree.toggle(&1), Event::Expanded(1));
        assert_eq!(tree.rows().len(), 2);
        assert!(!tree.complete(&1, Ok(vec![])).unwrap());
    }
    #[test]
    fn keys_follow_visible_order_parent_and_selection_on_collapse() {
        let mut root = Node::branch(
            1,
            "Root",
            vec![Node::branch(2, "Child", vec![Node::leaf(3, "Grandchild")])],
        );
        root.expanded = true;
        let mut tree = Tree::new(vec![root, Node::leaf(4, "Next")]).unwrap();
        assert_eq!(tree.key(Key::Down), Event::Selected(2));
        assert_eq!(tree.key(Key::Right), Event::Expanded(2));
        assert_eq!(tree.key(Key::Right), Event::Selected(3));
        assert_eq!(tree.toggle(&1), Event::Collapsed(1));
        assert_eq!(tree.selected(), Some(&1));
        assert_eq!(tree.key(Key::End), Event::Selected(4));
        assert_eq!(tree.key(Key::Enter), Event::Activated(4));
    }
    #[test]
    fn completion_rejects_duplicates_without_disturbing_other_branches() {
        for incoming in [
            vec![Node::leaf(3, "one"), Node::leaf(3, "duplicate")],
            vec![Node::leaf(2, "in a collapsed branch")],
            vec![Node::leaf(0, "the loading parent")],
        ] {
            let retained = Node::branch(1, "Closed", vec![Node::leaf(2, "Kept")]);
            let mut tree = Tree::new(vec![Node::lazy(0, "Loading"), retained.clone()]).unwrap();
            tree.select(&1);
            tree.toggle(&0);
            assert_eq!(
                tree.complete(&0, Ok(incoming)),
                Err("Tree identities must be unique")
            );
            assert_eq!(tree.selected(), Some(&1));
            assert_eq!(tree.roots[1], retained);
            assert_eq!(
                tree.roots[0].children,
                Children::Failed("Tree identities must be unique".into())
            );
        }
    }

    #[test]
    fn large_completion_uses_linear_identity_validation() {
        use std::cell::Cell;
        thread_local! { static COMPARES: Cell<usize> = const { Cell::new(0) }; }
        #[derive(Clone, Debug)]
        struct Counted(usize);
        impl PartialEq for Counted {
            fn eq(&self, other: &Self) -> bool {
                COMPARES.with(|n| n.set(n.get() + 1));
                self.0 == other.0
            }
        }
        impl Eq for Counted {}
        impl Hash for Counted {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                self.0.hash(state);
            }
        }
        let mut roots = vec![Node::lazy(Counted(0), "Loading")];
        roots.extend((1..1000).map(|n| Node::leaf(Counted(n), "Kept")));
        let mut tree = Tree::new(roots).unwrap();
        tree.toggle(&Counted(0));
        let children = (1000..2000)
            .map(|n| Node::leaf(Counted(n), "New"))
            .collect();
        COMPARES.with(|n| n.set(0));
        assert!(tree.complete(&Counted(0), Ok(children)).unwrap());
        assert!(COMPARES.with(Cell::get) < 2000);
    }

    #[test]
    fn new_roots_keep_what_surviving_roots_knew_and_drop_the_rest() {
        let mut tree = Tree::new(vec![
            Node::lazy(1, "Home"),
            Node::lazy(5, "Gone"),
            Node::leaf(9, "Trash"),
        ])
        .unwrap();
        assert_eq!(tree.toggle(&1), Event::Load(1));
        tree.complete(&1, Ok(vec![Node::leaf(2, "Child")])).unwrap();
        tree.select(&2);
        assert_eq!(tree.toggle(&5), Event::Load(5));
        tree.set_roots(vec![
            Node::lazy(1, "Persönlicher Ordner"),
            Node::lazy(3, "Found later"),
            Node::lazy(5, "Gone"),
            Node::leaf(9, "Trash"),
        ])
        .unwrap();
        let rows = tree.rows();
        let ids = rows.iter().map(|row| row.node.id).collect::<Vec<_>>();
        assert_eq!(ids, [1, 2, 3, 5, 9]);
        assert_eq!(rows[0].node.label, "Persönlicher Ordner");
        assert_eq!(tree.selected(), Some(&2));
        assert_eq!(
            rows[3].node.children,
            Children::Loading,
            "an answer still on its way lands"
        );
        assert!(tree.complete(&5, Ok(vec![Node::leaf(6, "Late")])).unwrap());
        let before = tree.rows().len();
        assert!(tree
            .set_roots(vec![Node::lazy(1, "A"), Node::lazy(1, "B")])
            .is_err());
        assert_eq!(tree.rows().len(), before);
        tree.set_roots(vec![Node::lazy(3, "Found later")]).unwrap();
        assert_eq!(tree.selected(), None);
        assert_eq!(tree.rows().len(), 1);
    }

    #[test]
    fn identities_errors_and_clipped_hits() {
        assert!(Tree::new(vec![Node::leaf(1, "one"), Node::leaf(1, "duplicate")]).is_err());
        let mut tree = Tree::new(vec![Node::lazy(1, "Root")]).unwrap();
        tree.toggle(&1);
        assert!(tree
            .complete(&1, Ok(vec![Node::leaf(1, "duplicate")]))
            .is_err());
        tree.complete(&1, Err("Cannot read folder".into())).unwrap();
        tree.toggle(&1);
        assert_eq!(tree.toggle(&1), Event::Load(1));
        let layout = tree.layout(Rect::new(0, 0, 100, 30), 10, &Style::default());
        assert!(layout.at(10., -1.).is_none());
        assert_eq!(layout.at(10., 1.).unwrap().id, 1);
    }
}

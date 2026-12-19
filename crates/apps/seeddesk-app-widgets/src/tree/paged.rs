//! Indexed children in the shared tree. Providers own immutable ordering and
//! globally unique identities, perform all I/O on their workers, and replace
//! the model whenever membership/order changes. The control owns no provider.
use std::{
    collections::BTreeMap,
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

use super::*;

const ROW_LIMIT: &str = "Tree row count exceeds the machine limit";
const HEIGHT_LIMIT: &str = "Tree height exceeds the scroll coordinate limit";
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

/// One bounded payload page plus sparse explicitly opened subbranches; page eviction does not erase
/// expanded descendants.
/// Memory scales with page sizes, retained expansions, and `Node` payloads (not constant under
/// arbitrary expansion or provider output).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PagedChildren<K> {
    model: u64,
    total: usize,
    page_size: usize,
    pub(super) nodes: BTreeMap<usize, Node<K>>,
    request: Option<PageRequest<K>>,
    error: Option<String>,
}
impl<K> PagedChildren<K> {
    pub fn model(&self) -> u64 {
        self.model
    }
    pub fn total(&self) -> usize {
        self.total
    }
    pub fn resident_count(&self) -> usize {
        self.nodes.len()
    }
}

/// Supply exactly `count` consecutive children from this immutable snapshot.
/// Tokens also fence replies after cancellation, replacement and Tree rebuilds,
/// even when an owner reuses its model number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageRequest<K> {
    pub parent: K,
    pub model: u64,
    pub request: u64,
    pub start: usize,
    pub count: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing<K> {
    pub parent: K,
    pub model: u64,
    pub child_index: usize,
}
/// A real absolute row position. Missing payload has no activatable identity.
#[derive(Clone, Debug)]
pub struct WindowRow<'a, K> {
    pub index: usize,
    pub depth: usize,
    pub node: Option<&'a Node<K>>,
    pub missing: Option<Missing<K>>,
    path: Vec<usize>,
}
#[derive(Clone, Debug)]
pub struct MissingPlaced<K> {
    pub index: usize,
    pub area: Rect,
    pub visible: Rect,
    pub depth: usize,
    pub missing: Missing<K>,
}
/// Use wide content height for scroll range; never narrow it to i32.
#[derive(Clone, Debug)]
pub struct WindowLayout<K> {
    pub layout: Layout<K>,
    pub indices: Vec<usize>,
    pub missing: Vec<MissingPlaced<K>>,
    pub content: u64,
    pub offset: u64,
}
#[derive(Clone, Debug)]
pub(super) struct Pending {
    pub path: Vec<usize>,
    request: u64,
}

impl<K: Clone + Eq> Tree<K> {
    // Retained roots keep immutable child models and request tokens, changing only the first path
    // component.
    // Resident IDs can survive replacement at another subtree position, whereas absent IDs and
    // pending requests require the retained model.
    pub(super) fn reconcile_root_paths(&mut self, roots: &[Node<K>], retained: &[Option<usize>]) {
        let remap = |path: &[usize]| {
            let index = retained.get(*path.first()?).copied().flatten()?;
            let mut path = path.to_vec();
            path[0] = index;
            Some(path)
        };
        self.selected_path = self.selected.as_ref().and_then(|id| {
            path_to(roots, id).or_else(|| self.selected_path.as_deref().and_then(remap))
        });
        if self.selected_path.is_none() {
            self.selected = None;
        }
        self.pending = self.pending.take().and_then(|mut pending| {
            pending.path = remap(&pending.path)?;
            Some(pending)
        });
    }
    /// Paged immediate children must have height: None (Style.height used uniformly).
    pub fn set_paged_children(
        &mut self,
        parent: &K,
        model: u64,
        total: usize,
        page_size: usize,
    ) -> Result<bool, &'static str> {
        if page_size == 0 {
            return Err("A tree page must contain at least one row");
        }
        let Some(path) = path_to(&self.roots, parent) else {
            return Ok(false);
        };
        let node = find_mut(&mut self.roots, parent).unwrap();
        let old = std::mem::replace(
            &mut node.children,
            Children::Paged(PagedChildren {
                model,
                total,
                page_size,
                nodes: BTreeMap::new(),
                request: None,
                error: None,
            }),
        );
        if capacity(&self.roots).is_none() {
            find_mut(&mut self.roots, parent).unwrap().children = old;
            return Err(ROW_LIMIT);
        }
        if self
            .selected_path
            .as_ref()
            .is_some_and(|s| s.len() > path.len() && s.starts_with(&path))
        {
            self.selected = Some(parent.clone());
            self.selected_path = Some(path.clone());
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.path.starts_with(&path))
        {
            self.pending = None;
        }
        Ok(true)
    }

    /// Request/retry a page. There is at most one in-flight token per parent;
    /// asking for another window supersedes it. Repeated requests for the same
    /// window return the existing token for worker-side deduplication.
    pub fn request_page(&mut self, parent: &K, child_index: usize) -> Option<PageRequest<K>> {
        let Children::Paged(p) = &find(&self.roots, parent)?.children else {
            return None;
        };
        if child_index >= p.total {
            return None;
        }
        let start = child_index / p.page_size * p.page_size;
        self.request_window(parent, start)
    }
    /// page_size must cover viewport plus overscan; one page cannot hold a wider viewport.
    pub fn request_window(&mut self, parent: &K, start: usize) -> Option<PageRequest<K>> {
        let Children::Paged(p) = &mut find_mut(&mut self.roots, parent)?.children else {
            return None;
        };
        if start >= p.total {
            return None;
        }
        if let Some(request) = &p.request {
            if request.start == start {
                return Some(request.clone());
            }
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|s| p.request.as_ref().is_some_and(|r| r.request == s.request))
        {
            self.pending = None;
        }
        let request = PageRequest {
            parent: parent.clone(),
            model: p.model,
            request: NEXT_REQUEST
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
                .expect("Tree request identities exhausted"),
            start,
            count: p.page_size.min(p.total - start),
        };
        p.request = Some(request.clone());
        p.error = None;
        Some(request)
    }
    /// Bounded by resident paged parents, not by the number of missing rows.
    /// The owner schedules each token at most once on its existing workers.
    pub fn page_requests(&self) -> Vec<PageRequest<K>> {
        let mut requests = Vec::new();
        visit_nodes(&self.roots, &mut |node| {
            if let Children::Paged(p) = &node.children {
                if let Some(r) = &p.request {
                    requests.push(r.clone());
                }
            }
        });
        requests
    }
    pub fn page_error(&self, parent: &K) -> Option<&str> {
        let Children::Paged(p) = &find(&self.roots, parent)?.children else {
            return None;
        };
        p.error.as_deref()
    }
    pub fn cancel_page(&mut self, parent: &K) -> bool {
        let Some(node) = find_mut(&mut self.roots, parent) else {
            return false;
        };
        let Children::Paged(p) = &mut node.children else {
            return false;
        };
        let Some(request) = p.request.take() else {
            return false;
        };
        if self
            .pending
            .as_ref()
            .is_some_and(|s| s.request == request.request)
        {
            self.pending = None;
        }
        true
    }
    /// Invalid/stale tokens return false without changing payload or selection.
    /// Provider failure is explicit and cancels pending navigation; retry with
    /// request_page. Malformed payload returns an error without installing it.
    pub fn complete_page(
        &mut self,
        request: &PageRequest<K>,
        result: Result<Vec<Node<K>>, String>,
    ) -> Result<bool, &'static str>
    where
        K: Hash,
    {
        let Some(parent) = find(&self.roots, &request.parent) else {
            return Ok(false);
        };
        let Children::Paged(p) = &parent.children else {
            return Ok(false);
        };
        if p.request.as_ref() != Some(request) {
            return Ok(false);
        }
        let incoming = match result {
            Ok(nodes) => nodes,
            Err(error) => {
                self.cancel_page(&request.parent);
                let Children::Paged(p) =
                    &mut find_mut(&mut self.roots, &request.parent).unwrap().children
                else {
                    unreachable!()
                };
                p.error = Some(error);
                return Ok(true);
            }
        };
        if incoming.len() != request.count {
            return Err("Tree page length does not match its request");
        }
        if incoming.iter().any(|n| n.height.is_some()) {
            return Err("Paged tree siblings must use the uniform row height");
        }
        let parent_path = path_to(&self.roots, &request.parent).unwrap();
        let mut ids = HashSet::new();
        if !unique_except_children(&self.roots, &request.parent, &mut ids) {
            return Err("Tree identities must be unique");
        }
        for (&index, node) in &p.nodes {
            if keep(node)
                && !(request.start..request.start + request.count).contains(&index)
                && !insert_unique(std::slice::from_ref(node), &mut ids)
            {
                return Err("Tree identities must be unique");
            }
        }
        let mut new_capacity = p.total;
        for (&index, node) in &p.nodes {
            if keep(node) && !(request.start..request.start + request.count).contains(&index) {
                new_capacity = new_capacity
                    .checked_add(node_capacity(node)? - 1)
                    .ok_or(ROW_LIMIT)?;
            }
        }
        for (offset, incoming) in incoming.iter().enumerate() {
            let index = request.start + offset;
            let existing = p.nodes.get(&index).filter(|n| keep(n));
            if existing.is_some_and(|old| old.id != incoming.id) {
                return Err("Tree page changed an identity within its model");
            }
            let mut path = parent_path.clone();
            path.push(index);
            if self.selected_path.as_ref() == Some(&path)
                && self.selected.as_ref() != Some(&incoming.id)
            {
                return Err("Tree page changed the selected identity within its model");
            }
            if self.selected.as_ref() == Some(&incoming.id)
                && self.selected_path.as_ref() != Some(&path)
            {
                return Err("Tree page moved the selected identity within its model");
            }
            let node = existing.unwrap_or(incoming);
            if !insert_unique(std::slice::from_ref(node), &mut ids) {
                return Err("Tree identities must be unique");
            }
            new_capacity = new_capacity
                .checked_add(node_capacity(node)? - 1)
                .ok_or(ROW_LIMIT)?;
        }
        let old_capacity = children_capacity(&parent.children).ok_or(ROW_LIMIT)?;
        capacity(&self.roots)
            .ok_or(ROW_LIMIT)?
            .checked_sub(old_capacity)
            .and_then(|n| n.checked_add(new_capacity))
            .ok_or(ROW_LIMIT)?;
        let Children::Paged(p) = &mut find_mut(&mut self.roots, &request.parent).unwrap().children
        else {
            unreachable!()
        };
        p.nodes.retain(|_, n| keep(n));
        for (offset, node) in incoming.into_iter().enumerate() {
            p.nodes.entry(request.start + offset).or_insert(node);
        }
        p.request = None;
        p.error = None;
        if self
            .pending
            .as_ref()
            .is_some_and(|s| s.request == request.request)
        {
            let pending = self.pending.take().unwrap();
            if let Some(index) = self.index_of_path(&pending.path) {
                self.select_row(index);
            }
        }
        Ok(true)
    }

    /// Exact flattened count, including missing rows and expanded subbranches.
    /// Constructors and provider installs reject machine-limit overflow even
    /// in collapsed subtrees, so later expansion cannot overflow this count.
    pub fn row_count(&self) -> usize {
        count_nodes(&self.roots, false).expect(ROW_LIMIT)
    }
    // Both shared layout methods emit payload in visible tree order. Walk it
    // once to paint the viewport without a flattened vector or one whole-tree
    // identity lookup per painted row.
    pub(super) fn with_placed_rows(
        &self,
        layout: &Layout<K>,
        mut visit: impl FnMut(&Row<'_, K>, &Placed<K>),
    ) {
        let mut placed = layout.rows.iter().peekable();
        walk(&self.roots, 1, &mut |run, _| {
            let Some(next) = placed.peek() else {
                return false;
            };
            if let Some(node) = run.node {
                if node.id == next.id {
                    let next = placed.next().unwrap();
                    visit(
                        &Row {
                            node,
                            depth: run.depth,
                        },
                        next,
                    );
                }
            }
            true
        });
    }
    pub fn row_at(&self, index: usize) -> Option<WindowRow<'_, K>> {
        let mut answer = None;
        walk(&self.roots, 1, &mut |run, path| {
            if index >= run.index && index - run.index < run.count {
                answer = Some(run.row(index - run.index, path));
                false
            } else {
                true
            }
        });
        answer
    }
    /// Allocates only the requested rows, never every logical child/index.
    /// The caller supplies a bounded viewport/overscan range.
    pub fn visible_rows(&self, range: Range<usize>) -> Vec<WindowRow<'_, K>> {
        let mut rows = Vec::new();
        walk(&self.roots, 1, &mut |run, path| {
            if run.index >= range.end {
                return false;
            }
            let start = range.start.saturating_sub(run.index).min(run.count);
            let end = range.end.saturating_sub(run.index).min(run.count);
            for offset in start..end {
                rows.push(run.row(offset, path));
            }
            true
        });
        rows
    }
    pub fn selected_index(&self) -> Option<usize> {
        self.index_of_path(self.selected_path.as_ref()?)
    }
    /// The pending navigation target takes precedence for reveal and repeated
    /// arrow/page keys, but is never exposed as a selected or active identity.
    pub fn navigation_index(&self) -> Option<usize> {
        self.pending
            .as_ref()
            .and_then(|p| self.index_of_path(&p.path))
            .or_else(|| self.selected_index())
    }
    pub fn select_row(&mut self, index: usize) -> Event<K> {
        let Some(row) = self.row_at(index) else {
            return Event::None;
        };
        if let Some(node) = row.node {
            let id = node.id.clone();
            let path = row.path;
            let changed = self.selected.as_ref() != Some(&id);
            self.selected = Some(id.clone());
            self.selected_path = Some(path);
            self.pending = None;
            if changed {
                Event::Selected(id)
            } else {
                Event::None
            }
        } else {
            let path = row.path;
            let missing = row.missing.unwrap();
            if let Some(request) = self.request_page(&missing.parent, missing.child_index) {
                self.pending = Some(Pending {
                    path,
                    request: request.request,
                });
            }
            Event::None
        }
    }
    pub(super) fn indexed_key(&mut self, key: Key) -> Event<K> {
        let count = self.row_count();
        if count == 0 {
            return Event::None;
        }
        let current = self.navigation_index().unwrap_or(0);
        let row = self.row_at(current).unwrap();
        // A selected identity may outlive its evicted payload. Reload it
        // before activation/expansion; a missing row never acts on a guess.
        if row.node.is_none() && matches!(key, Key::Enter | Key::Right) {
            return self.select_row(current);
        }
        let target = match key {
            Key::Up => Some(current.saturating_sub(1)),
            Key::Down => Some(current.saturating_add(1).min(count - 1)),
            Key::PageUp => Some(current.saturating_sub(10)),
            Key::PageDown => Some(current.saturating_add(10).min(count - 1)),
            Key::Home => Some(0),
            Key::End => Some(count - 1),
            Key::Left => {
                if let Some(node) = row.node {
                    if node.expanded {
                        let id = node.id.clone();
                        return self.toggle(&id);
                    }
                }
                let mut path = row.path;
                path.pop();
                self.index_of_path(&path)
            }
            Key::Right => {
                if let Some(node) = row.node {
                    if node.branchable() && !node.expanded {
                        let id = node.id.clone();
                        return self.toggle(&id);
                    }
                    if node.expanded
                        && self
                            .row_at(current + 1)
                            .is_some_and(|r| r.depth > row.depth)
                    {
                        Some(current + 1)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Key::Enter if self.pending.is_none() => {
                return row
                    .node
                    .map(|n| Event::Activated(n.id.clone()))
                    .unwrap_or(Event::None)
            }
            _ => None,
        };
        target.map_or(Event::None, |index| self.select_row(index))
    }
    fn index_of_path(&self, target: &[usize]) -> Option<usize> {
        let mut result = None;
        walk(&self.roots, 1, &mut |run, path| {
            if run.node.is_some() && path == target {
                result = Some(run.index);
                return false;
            }
            if let Some((_, _, start)) = run.missing {
                if target.len() == path.len() + 1 && target.starts_with(path) {
                    let index = target[path.len()];
                    if index >= start && index - start < run.count {
                        result = Some(run.index + (index - start));
                        return false;
                    }
                }
            }
            true
        });
        result
    }
    pub fn content_height(&self, style: &Style) -> Result<u64, &'static str> {
        let mut height = 0;
        walk(&self.roots, style.height, &mut |run, _| {
            height = run.top + run.pixels();
            true
        });
        u64::try_from(height).map_err(|_| HEIGHT_LIMIT)
    }
    /// Computes reveal from full indexed geometry, including missing payload.
    pub fn reveal_row(
        &self,
        index: usize,
        offset: u64,
        viewport: i32,
        style: &Style,
    ) -> Result<u64, &'static str> {
        let content = self.content_height(style)?;
        let viewport = viewport.max(0) as u64;
        let mut result = offset;
        walk(&self.roots, style.height, &mut |run, _| {
            if index >= run.index && index - run.index < run.count {
                let top = run.top + (index - run.index) as u128 * run.height as u128;
                let top = u64::try_from(top).expect("Content height was checked");
                let bottom = top + run.height as u64;
                if top < offset {
                    result = top;
                } else if bottom > offset.saturating_add(viewport) {
                    result = top.min(bottom.saturating_sub(viewport));
                }
                false
            } else {
                true
            }
        });
        Ok(result.min(content.saturating_sub(viewport)))
    }
    /// Wide logical scroll coordinates become i32 only after subtracting the
    /// offset and clipping to a representable viewport. Invalid geometry and
    /// unrepresentable full heights are explicit errors, never truncated rows.
    pub fn layout_window(
        &self,
        view: Rect,
        offset: u64,
        style: &Style,
    ) -> Result<WindowLayout<K>, &'static str> {
        let content = self.content_height(style)?;
        view.x
            .checked_add(view.width)
            .ok_or("Tree viewport exceeds paint coordinates")?;
        view.y
            .checked_add(view.height)
            .ok_or("Tree viewport exceeds paint coordinates")?;
        let mut answer = WindowLayout {
            layout: Layout {
                view,
                rows: Vec::new(),
                content: view.height.max(0),
            },
            indices: Vec::new(),
            missing: Vec::new(),
            content,
            offset,
        };
        if view.is_empty() {
            return Ok(answer);
        }
        let end = u128::from(offset) + view.height as u128;
        let mut error = None;
        walk(&self.roots, style.height, &mut |run, path| {
            if run.top >= end {
                return false;
            }
            let start = u128::from(offset).saturating_sub(run.top) / run.height as u128;
            let end = (end - run.top)
                .div_ceil(run.height as u128)
                .min(run.count as u128);
            for within in start.min(run.count as u128)..end {
                let top = run.top + within * run.height as u128;
                let y = i128::from(view.y) + top as i128 - i128::from(offset);
                let Ok(y) = i32::try_from(y) else {
                    error = Some("Tree row exceeds paint coordinates");
                    return false;
                };
                if y.checked_add(run.height).is_none() {
                    error = Some("Tree row exceeds paint coordinates");
                    return false;
                }
                let area = Rect::new(view.x, y, view.width, run.height);
                let row = run.row(within as usize, path);
                if let Some(node) = row.node {
                    answer.indices.push(row.index);
                    answer
                        .layout
                        .rows
                        .push(place_row(node, row.depth, area, view, style));
                } else {
                    answer.missing.push(MissingPlaced {
                        index: row.index,
                        area,
                        visible: area.intersect(view),
                        depth: row.depth,
                        missing: row.missing.unwrap(),
                    });
                }
            }
            true
        });
        if let Some(error) = error {
            return Err(error);
        }
        Ok(answer)
    }
}

fn keep<K>(node: &Node<K>) -> bool {
    node.expanded
        || matches!(node.children, Children::Loading)
        || match &node.children {
            Children::Loaded(c) => c.iter().any(keep),
            Children::Paged(p) => p.request.is_some() || p.nodes.values().any(keep),
            _ => false,
        }
}
fn node_capacity<K>(node: &Node<K>) -> Result<usize, &'static str> {
    children_capacity(&node.children)
        .and_then(|n| n.checked_add(1))
        .ok_or(ROW_LIMIT)
}
fn children_capacity<K>(children: &Children<K>) -> Option<usize> {
    match children {
        Children::Loaded(c) => capacity(c),
        Children::Paged(p) => p.nodes.values().try_fold(p.total, |n, node| {
            n.checked_add(children_capacity(&node.children)?)
        }),
        _ => Some(0),
    }
}
pub(super) fn capacity<K>(nodes: &[Node<K>]) -> Option<usize> {
    count_nodes(nodes, true)
}
fn count_nodes<K>(nodes: &[Node<K>], all: bool) -> Option<usize> {
    nodes.iter().try_fold(0usize, |n, node| {
        n.checked_add(1)?.checked_add(count_children(node, all)?)
    })
}
fn count_children<K>(node: &Node<K>, all: bool) -> Option<usize> {
    if !all && !node.expanded {
        return Some(0);
    }
    match &node.children {
        Children::Loaded(c) => count_nodes(c, all),
        Children::Paged(p) => p.nodes.values().try_fold(p.total, |n, child| {
            n.checked_add(count_children(child, all)?)
        }),
        _ => Some(0),
    }
}
fn visit_nodes<K>(nodes: &[Node<K>], visit: &mut impl FnMut(&Node<K>)) {
    for node in nodes {
        visit(node);
        match &node.children {
            Children::Loaded(c) => visit_nodes(c, visit),
            Children::Paged(p) => {
                for child in p.nodes.values() {
                    visit_nodes(std::slice::from_ref(child), visit);
                }
            }
            _ => {}
        }
    }
}
fn unique_except_children<'a, K: Eq + Hash>(
    nodes: &'a [Node<K>],
    parent: &K,
    ids: &mut HashSet<&'a K>,
) -> bool {
    for node in nodes {
        if !ids.insert(&node.id) {
            return false;
        }
        if &node.id == parent {
            continue;
        }
        match &node.children {
            Children::Loaded(c) if !unique_except_children(c, parent, ids) => return false,
            Children::Paged(p) => {
                for child in p.nodes.values() {
                    if !unique_except_children(std::slice::from_ref(child), parent, ids) {
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    true
}
pub(super) fn is_paged_child<K: Eq>(nodes: &[Node<K>], id: &K) -> bool {
    let mut answer = false;
    visit_nodes(nodes, &mut |node| {
        if let Children::Paged(p) = &node.children {
            answer |= p.nodes.values().any(|n| &n.id == id);
        }
    });
    answer
}
pub(super) fn path_to<K: Eq>(nodes: &[Node<K>], id: &K) -> Option<Vec<usize>> {
    fn children<K: Eq>(node: &Node<K>, id: &K, path: &mut Vec<usize>) -> bool {
        if &node.id == id {
            return true;
        }
        match &node.children {
            Children::Loaded(c) => {
                for (i, child) in c.iter().enumerate() {
                    path.push(i);
                    if children(child, id, path) {
                        return true;
                    }
                    path.pop();
                }
            }
            Children::Paged(p) => {
                for (&i, child) in &p.nodes {
                    path.push(i);
                    if children(child, id, path) {
                        return true;
                    }
                    path.pop();
                }
            }
            _ => {}
        }
        false
    }
    for (i, node) in nodes.iter().enumerate() {
        let mut path = vec![i];
        if children(node, id, &mut path) {
            return Some(path);
        }
    }
    None
}

struct Run<'a, K> {
    index: usize,
    top: u128,
    count: usize,
    height: i32,
    depth: usize,
    node: Option<&'a Node<K>>,
    missing: Option<(&'a K, u64, usize)>,
}
impl<'a, K: Clone> Run<'a, K> {
    fn pixels(&self) -> u128 {
        self.count as u128 * self.height as u128
    }
    fn row(&self, offset: usize, path: &[usize]) -> WindowRow<'a, K> {
        let mut path = path.to_vec();
        let missing = self.missing.map(|(parent, model, start)| {
            path.push(start + offset);
            Missing {
                parent: parent.clone(),
                model,
                child_index: start + offset,
            }
        });
        WindowRow {
            index: self.index + offset,
            depth: self.depth,
            node: self.node,
            missing,
            path,
        }
    }
}
/// u128 intermediate pixels prevent overflow for usize counts * i32 row heights.
fn walk<'a, K>(
    nodes: &'a [Node<K>],
    height: i32,
    visit: &mut impl FnMut(Run<'a, K>, &[usize]) -> bool,
) {
    struct Walker<'a, K, F> {
        index: usize,
        top: u128,
        height: i32,
        visit: F,
        marker: std::marker::PhantomData<&'a K>,
    }
    impl<'a, K, F: FnMut(Run<'a, K>, &[usize]) -> bool> Walker<'a, K, F> {
        fn emit(
            &mut self,
            node: Option<&'a Node<K>>,
            missing: Option<(&'a K, u64, usize)>,
            count: usize,
            depth: usize,
            path: &[usize],
        ) -> bool {
            if count == 0 {
                return true;
            }
            let height = node.and_then(|n| n.height).unwrap_or(self.height).max(1);
            let run = Run {
                index: self.index,
                top: self.top,
                count,
                height,
                depth,
                node,
                missing,
            };
            self.index += count;
            self.top += count as u128 * height as u128;
            (self.visit)(run, path)
        }
        fn node(&mut self, node: &'a Node<K>, depth: usize, path: &mut Vec<usize>) -> bool {
            if !self.emit(Some(node), None, 1, depth, path) {
                return false;
            }
            if !node.expanded {
                return true;
            }
            match &node.children {
                Children::Loaded(c) => {
                    for (i, child) in c.iter().enumerate() {
                        path.push(i);
                        let more = self.node(child, depth + 1, path);
                        path.pop();
                        if !more {
                            return false;
                        }
                    }
                }
                Children::Paged(p) => {
                    let mut next = 0;
                    for (&i, child) in &p.nodes {
                        if !self.emit(
                            None,
                            Some((&node.id, p.model, next)),
                            i - next,
                            depth + 1,
                            path,
                        ) {
                            return false;
                        }
                        path.push(i);
                        let more = self.node(child, depth + 1, path);
                        path.pop();
                        if !more {
                            return false;
                        }
                        next = i + 1;
                    }
                    if !self.emit(
                        None,
                        Some((&node.id, p.model, next)),
                        p.total - next,
                        depth + 1,
                        path,
                    ) {
                        return false;
                    }
                }
                _ => {}
            }
            true
        }
    }
    let mut walker = Walker {
        index: 0,
        top: 0,
        height,
        visit,
        marker: std::marker::PhantomData,
    };
    for (i, node) in nodes.iter().enumerate() {
        if !walker.node(node, 0, &mut vec![i]) {
            break;
        }
    }
}

//! Deterministic damage computation between consecutive [`EvaluatedScene`] frames.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    EvaluatedGroup, EvaluatedNode, EvaluatedScene, MaterialInput, NodeId, NodeKind, RectF, ShaderId,
};

use bounded_damage::BoundedDamage;

/// Caps raw damage rects before collapsing to bounding box to bound O(N^2) merge_and_coalesce work.
const MAX_RAW_DAMAGE_RECTS: usize = 64;

/// Caps backdrop propagation rounds before falling back to full-viewport damage: a reverse-ordered
/// reader chain adds 1 reader/round, whereas real frames converge far sooner.
const MAX_BACKDROP_ROUNDS: usize = 16;

/// The one form a frame's collected damage takes. Its list is private to this module, so nothing
/// in [`DamageTracker::compute_damage`] can add a rectangle past [`MAX_RAW_DAMAGE_RECTS`].
mod bounded_damage {
    use super::{rects_overlap, visual_bounds, MAX_RAW_DAMAGE_RECTS};
    use crate::{EvaluatedNode, RectF};

    #[derive(Debug, Default)]
    pub(super) struct BoundedDamage {
        rects: Vec<RectF>,
    }

    impl BoundedDamage {
        pub(super) fn new() -> Self {
            Self::default()
        }

        /// Adds `rect`. When it would make the list longer than [`MAX_RAW_DAMAGE_RECTS`], the list
        /// becomes the single rectangle bounding all of its rectangles and `rect`.
        pub(super) fn push(&mut self, rect: RectF) {
            if self.rects.len() < MAX_RAW_DAMAGE_RECTS {
                self.rects.push(rect);
                return;
            }
            let bounding = self.rects.drain(..).fold(rect, RectF::union);
            self.rects.push(bounding);
        }

        pub(super) fn push_visual_bounds(&mut self, node: &EvaluatedNode, viewport: RectF) {
            if let Some(rect) = visual_bounds(node, viewport) {
                self.push(rect);
            }
        }

        pub(super) fn overlaps(&self, rect: RectF) -> bool {
            self.rects.iter().any(|d| rects_overlap(*d, rect))
        }

        pub(super) fn is_empty(&self) -> bool {
            self.rects.is_empty()
        }

        pub(super) fn into_rects(self) -> Vec<RectF> {
            self.rects
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DamageTracker {
    pub max_damage_rects: usize,
}

impl Default for DamageTracker {
    fn default() -> Self {
        Self {
            max_damage_rects: 16,
        }
    }
}

impl DamageTracker {
    /// Creates a damage tracker that coalesces to `[viewport]` whenever the
    /// merged damage list exceeds `max_damage_rects`.
    pub fn new(max_damage_rects: usize) -> Self {
        Self { max_damage_rects }
    }

    /// Computes viewport damage from previous to current; guarantees an empty Vec for two identical
    /// idle frames.
    pub fn compute_damage(
        &self,
        previous: Option<&EvaluatedScene>,
        current: &EvaluatedScene,
        viewport: RectF,
    ) -> Vec<RectF> {
        if !viewport.is_valid() || viewport.is_empty() {
            return Vec::new();
        }
        let Some(prev) = previous else {
            return vec![viewport];
        };

        if prev.scene_id == current.scene_id
            && prev.nodes.len() == current.nodes.len()
            && prev
                .nodes
                .iter()
                .zip(current.nodes.iter())
                .all(|(a, b)| a.id == b.id && a.content_fingerprint == b.content_fingerprint)
            && prev.groups == current.groups
        {
            return Vec::new();
        }

        let mut raw_damage = BoundedDamage::new();
        let mut damaged_ping_pongs: BTreeSet<u64> = BTreeSet::new();

        if prev.scene_id != current.scene_id {
            for node in &prev.nodes {
                raw_damage.push_visual_bounds(node, viewport);
            }
            for node in &current.nodes {
                raw_damage.push_visual_bounds(node, viewport);
                if let NodeKind::MaterialPass {
                    ping_pong_id: Some(pid),
                    ..
                } = node.kind
                {
                    damaged_ping_pongs.insert(pid);
                }
            }
        } else {
            let mut prev_map: BTreeMap<NodeId, &EvaluatedNode> = BTreeMap::new();
            for node in &prev.nodes {
                prev_map.insert(node.id, node);
            }
            let curr_ids: BTreeSet<NodeId> = current.nodes.iter().map(|n| n.id).collect();
            let reordered =
                z_reordered_surviving_nodes(&prev.nodes, &current.nodes, &prev_map, &curr_ids);

            for curr_node in &current.nodes {
                match prev_map.get(&curr_node.id) {
                    None => {
                        raw_damage.push_visual_bounds(curr_node, viewport);
                        if let NodeKind::MaterialPass {
                            ping_pong_id: Some(pid),
                            ..
                        } = curr_node.kind
                        {
                            damaged_ping_pongs.insert(pid);
                        }
                    }
                    Some(&prev_node) => {
                        if reordered.contains(&curr_node.id)
                            || prev_node.content_fingerprint != curr_node.content_fingerprint
                        {
                            let old_rect = visual_bounds(prev_node, viewport);
                            let new_rect = visual_bounds(curr_node, viewport);
                            match (old_rect, new_rect) {
                                (Some(a), Some(b)) => raw_damage.push(a.union(b)),
                                (Some(a), None) => raw_damage.push(a),
                                (None, Some(b)) => raw_damage.push(b),
                                (None, None) => {}
                            }
                            if let NodeKind::MaterialPass {
                                ping_pong_id: Some(pid),
                                ..
                            } = curr_node.kind
                            {
                                damaged_ping_pongs.insert(pid);
                            }
                            if let NodeKind::MaterialPass {
                                ping_pong_id: Some(pid),
                                ..
                            } = prev_node.kind
                            {
                                damaged_ping_pongs.insert(pid);
                            }
                        }
                    }
                }
            }

            damage_changed_groups(prev, current, viewport, &mut raw_damage);

            for prev_node in &prev.nodes {
                if !curr_ids.contains(&prev_node.id) {
                    raw_damage.push_visual_bounds(prev_node, viewport);
                    if let NodeKind::MaterialPass {
                        ping_pong_id: Some(pid),
                        ..
                    } = prev_node.kind
                    {
                        damaged_ping_pongs.insert(pid);
                    }
                }
            }
        }

        if raw_damage.is_empty() && damaged_ping_pongs.is_empty() {
            return Vec::new();
        }

        // Propagate invalidation to backdrop and ping-pong readers until fixpoint; BoundedDamage
        // and MAX_BACKDROP_ROUNDS keep this linear and only over-damage on overflow.
        let readers: Vec<&EvaluatedNode> = current
            .nodes
            .iter()
            .filter(|node| node.kind.reads_backdrop() || reads_ping_pong(&node.kind))
            .collect();
        let mut invalidated = vec![false; readers.len()];
        let mut rounds = 0usize;
        loop {
            let mut changed = false;
            for (index, node) in readers.iter().enumerate() {
                if invalidated[index] {
                    continue;
                }
                let Some(rect) = visual_bounds(node, viewport) else {
                    continue;
                };
                let reads_damaged_backdrop =
                    node.kind.reads_backdrop() && raw_damage.overlaps(rect);
                let reads_damaged_ping_pong = match &node.kind {
                    NodeKind::MaterialPass { inputs, .. } => inputs.iter().any(|i| {
                        matches!(i, MaterialInput::PingPong(pid) if damaged_ping_pongs.contains(pid))
                    }),
                    _ => false,
                };
                if reads_damaged_backdrop || reads_damaged_ping_pong {
                    invalidated[index] = true;
                    raw_damage.push(rect);
                    if let NodeKind::MaterialPass {
                        ping_pong_id: Some(pid),
                        ..
                    } = node.kind
                    {
                        damaged_ping_pongs.insert(pid);
                    }
                    changed = true;
                }
            }
            if !changed {
                break;
            }
            rounds += 1;
            if rounds == MAX_BACKDROP_ROUNDS {
                return vec![viewport];
            }
        }

        merge_and_coalesce(raw_damage, viewport, self.max_damage_rects)
    }
}

/// Computes the visual footprint of an [`EvaluatedNode`] in world coordinates,
/// including `SdfBox` shadows, `BackdropBlur` sample radius, and `VectorPath`
/// stroke expansion, clamped to `node.clip` and `viewport`.
pub fn visual_bounds(node: &EvaluatedNode, viewport: RectF) -> Option<RectF> {
    if matches!(node.kind, NodeKind::ControlAnchorNode { .. }) {
        return None;
    }
    let mut rect = node.world_bounds;
    match &node.kind {
        NodeKind::SdfBox {
            bounds,
            shadow: Some(shadow),
            ..
        } if shadow.color.0[3] > 0.0 => {
            let pad = shadow.spread.max(0.0) + shadow.blur_radius.max(0.0);
            let local_shadow = bounds
                .translate(shadow.offset[0], shadow.offset[1])
                .expand(pad);
            let world_shadow = node.world_transform.transform_rect_aabb(local_shadow);
            rect = rect.union(world_shadow);
        }
        NodeKind::BackdropBlur {
            bounds,
            blur_radius,
            ..
        } => {
            let local_expanded = bounds.expand(blur_radius.max(0.0));
            let world_expanded = node.world_transform.transform_rect_aabb(local_expanded);
            rect = rect.union(world_expanded);
        }
        NodeKind::VectorPath {
            bounds,
            stroke: Some(stroke),
            ..
        } if stroke.width > 0.0 => {
            let local_stroked = bounds.expand(stroke.width * 0.5);
            let world_stroked = node.world_transform.transform_rect_aabb(local_stroked);
            rect = rect.union(world_stroked);
        }
        _ => {}
    }

    if let Some(clip) = node.clip {
        rect = rect.intersect(clip)?;
    }
    rect.intersect(viewport)
}

/// Damages all old and new leaves of any changed translucent group: renderers switch between
/// offscreen-layer and direct compositing based on leaf kinds, altering every pixel of the group.
fn damage_changed_groups(
    prev: &EvaluatedScene,
    current: &EvaluatedScene,
    viewport: RectF,
    raw_damage: &mut BoundedDamage,
) {
    if prev.groups.is_empty() && current.groups.is_empty() {
        return;
    }
    let before: BTreeMap<NodeId, &EvaluatedGroup> = prev.groups.iter().map(|g| (g.id, g)).collect();
    let after: BTreeMap<NodeId, &EvaluatedGroup> =
        current.groups.iter().map(|g| (g.id, g)).collect();
    let ids: BTreeSet<NodeId> = before.keys().chain(after.keys()).copied().collect();
    for id in ids {
        let (old, new) = (before.get(&id).copied(), after.get(&id).copied());
        let changed = match (old, new) {
            (Some(old), Some(new)) => {
                old.opacity != new.opacity
                    || old.effective_opacity != new.effective_opacity
                    || !same_leaves(span(prev, old), span(current, new))
            }
            _ => true,
        };
        if !changed {
            continue;
        }
        for leaf in old.map_or(&[][..], |g| span(prev, g)) {
            raw_damage.push_visual_bounds(leaf, viewport);
        }
        for leaf in new.map_or(&[][..], |g| span(current, g)) {
            raw_damage.push_visual_bounds(leaf, viewport);
        }
    }
}

fn span<'s>(scene: &'s EvaluatedScene, group: &EvaluatedGroup) -> &'s [EvaluatedNode] {
    scene.nodes.get(group.first..group.end).unwrap_or(&[])
}

/// Whether two spans hold the same leaves, each of the same kind (and, for
/// a mesh, the same material shader, which decides whether it is a bent
/// window).
fn same_leaves(a: &[EvaluatedNode], b: &[EvaluatedNode]) -> bool {
    fn class(kind: &NodeKind) -> (std::mem::Discriminant<NodeKind>, Option<ShaderId>) {
        let shader = match kind {
            NodeKind::Mesh3D { material, .. } => material.shader_id,
            _ => None,
        };
        (std::mem::discriminant(kind), shader)
    }
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| a.id == b.id && class(&a.kind) == class(&b.kind))
}

fn reads_ping_pong(kind: &NodeKind) -> bool {
    match kind {
        NodeKind::MaterialPass { inputs, .. } => inputs
            .iter()
            .any(|input| matches!(input, MaterialInput::PingPong(_))),
        _ => false,
    }
}

fn rects_overlap(a: RectF, b: RectF) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

fn rects_overlap_or_share_edge(a: RectF, b: RectF) -> bool {
    let x_overlap = a.x < b.right() && b.x < a.right();
    let y_overlap = a.y < b.bottom() && b.y < a.bottom();
    let x_touch = a.x <= b.right() && b.x <= a.right();
    let y_touch = a.y <= b.bottom() && b.y <= a.bottom();
    (x_overlap && y_touch) || (y_overlap && x_touch)
}

fn merge_and_coalesce(raw: BoundedDamage, viewport: RectF, max_damage_rects: usize) -> Vec<RectF> {
    let mut rects: Vec<RectF> = raw
        .into_rects()
        .into_iter()
        .filter_map(|r| r.intersect(viewport))
        .collect();
    if rects.is_empty() {
        return Vec::new();
    }

    sort_rects(&mut rects);

    loop {
        let mut merged = false;
        let mut i = 0;
        while i < rects.len() {
            let mut j = i + 1;
            while j < rects.len() {
                if rects_overlap_or_share_edge(rects[i], rects[j]) {
                    rects[i] = rects[i].union(rects[j]);
                    rects.remove(j);
                    merged = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
        if !merged {
            break;
        }
    }

    sort_rects(&mut rects);
    if rects.len() > max_damage_rects {
        return vec![viewport];
    }
    rects
}

fn sort_rects(rects: &mut [RectF]) {
    rects.sort_by(|a, b| {
        a.y.total_cmp(&b.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.width.total_cmp(&b.width))
            .then_with(|| a.height.total_cmp(&b.height))
    });
}

fn z_reordered_surviving_nodes(
    prev_nodes: &[EvaluatedNode],
    curr_nodes: &[EvaluatedNode],
    prev_map: &BTreeMap<NodeId, &EvaluatedNode>,
    curr_ids: &BTreeSet<NodeId>,
) -> BTreeSet<NodeId> {
    let mut prev_rank: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut rank = 0usize;
    for node in prev_nodes {
        if curr_ids.contains(&node.id) {
            prev_rank.insert(node.id, rank);
            rank += 1;
        }
    }

    let surviving_curr: Vec<(NodeId, usize)> = curr_nodes
        .iter()
        .filter_map(|node| {
            if prev_map.contains_key(&node.id) {
                prev_rank.get(&node.id).map(|&r| (node.id, r))
            } else {
                None
            }
        })
        .collect();

    if surviving_curr.iter().enumerate().all(|(i, &(_, r))| i == r) {
        return BTreeSet::new();
    }

    // O(N log N) LIS over prev_rank identifies the maximal order-preserving subset; surviving nodes
    // outside the LIS moved in z-order and must be damaged.
    let n = surviving_curr.len();
    let mut tails_val: Vec<usize> = Vec::with_capacity(n);
    let mut tails_idx: Vec<usize> = Vec::with_capacity(n);
    let mut predecessor: Vec<Option<usize>> = vec![None; n];

    for (i, &(_, r)) in surviving_curr.iter().enumerate() {
        let pos = tails_val.partition_point(|&v| v < r);
        if pos > 0 {
            predecessor[i] = Some(tails_idx[pos - 1]);
        }
        if pos == tails_val.len() {
            tails_val.push(r);
            tails_idx.push(i);
        } else {
            tails_val[pos] = r;
            tails_idx[pos] = i;
        }
    }

    let mut in_lis = vec![false; n];
    if let Some(&last) = tails_idx.last() {
        let mut cur = Some(last);
        while let Some(idx) = cur {
            in_lis[idx] = true;
            cur = predecessor[idx];
        }
    }

    let mut moved = BTreeSet::new();
    for (i, &(id, _)) in surviving_curr.iter().enumerate() {
        if !in_lis[i] {
            moved.insert(id);
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BoxFill, BoxShadow, ColorRgba, CornerSpec, FrameEvalContext, MaterialRef, ResourceId,
        SceneId, SceneNode, SceneTree, ShaderId, SurfaceId, TileCacheHint, Transform3D,
    };

    const VIEWPORT: RectF = RectF {
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1080.0,
    };

    fn sdf_box(id: u64, x: f32, y: f32, w: f32, h: f32, shadow: Option<BoxShadow>) -> SceneNode {
        SceneNode::new(
            NodeId(id),
            NodeKind::SdfBox {
                bounds: RectF {
                    x,
                    y,
                    width: w,
                    height: h,
                },
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba::WHITE),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow,
            },
        )
    }

    fn translucent(id: u64, children: Vec<NodeId>) -> SceneNode {
        SceneNode::new(
            NodeId(id),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 0.5,
                tile_cache: TileCacheHint::Auto,
                children,
            },
        )
    }

    /// Guards against a leaf moving between equal-opacity translucent groups: leaf fingerprints are
    /// unchanged, yet layer-vs-direct rendering changes, so all leaves of both groups must be
    /// damaged.
    #[test]
    fn a_translucent_group_changing_its_leaves_damages_all_of_them() {
        let mut tree = SceneTree::new(SceneId(7));
        tree.upsert_node(sdf_box(1, 0.0, 0.0, 10.0, 10.0, None))
            .unwrap();
        tree.upsert_node(sdf_box(2, 5.0, 5.0, 10.0, 10.0, None))
            .unwrap();
        tree.upsert_node(sdf_box(3, 100.0, 100.0, 10.0, 10.0, None))
            .unwrap();
        tree.upsert_node(translucent(10, vec![NodeId(1), NodeId(2)]))
            .unwrap();
        tree.upsert_node(translucent(11, vec![NodeId(3)])).unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(20),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children: vec![NodeId(10), NodeId(11)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(20))).unwrap();
        let ctx = FrameEvalContext::default();
        let before = tree.evaluate(&ctx);

        tree.upsert_node(translucent(10, vec![NodeId(1)])).unwrap();
        tree.upsert_node(translucent(11, vec![NodeId(2), NodeId(3)]))
            .unwrap();
        let after = tree.evaluate(&ctx);
        assert!(before
            .nodes
            .iter()
            .zip(&after.nodes)
            .all(|(a, b)| a.id == b.id && a.content_fingerprint == b.content_fingerprint));

        let damage = DamageTracker::default().compute_damage(Some(&before), &after, VIEWPORT);
        for (x, y) in [(1.0, 1.0), (12.0, 12.0), (105.0, 105.0)] {
            assert!(
                damage.iter().any(|d| d.contains(x, y)),
                "({x}, {y}) is damaged: {damage:?}"
            );
        }
        assert!(!damage.iter().any(|d| d.contains(50.0, 50.0)), "{damage:?}");
    }

    #[test]
    fn identical_idle_frames_produce_empty_damage() {
        let mut tree = SceneTree::new(SceneId(1));
        tree.upsert_node(sdf_box(1, 10.0, 20.0, 100.0, 50.0, None))
            .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let ctx = FrameEvalContext::default();
        let frame_a = tree.evaluate(&ctx);
        let frame_b = tree.evaluate(&ctx);
        let tracker = DamageTracker::default();

        assert_eq!(
            tracker.compute_damage(None, &frame_a, VIEWPORT),
            vec![VIEWPORT]
        );
        assert!(tracker
            .compute_damage(Some(&frame_a), &frame_b, VIEWPORT)
            .is_empty());
    }

    #[test]
    fn tracks_inserts_removals_moves_shadow_expansion_and_backdrop_blur() {
        let mut tree = SceneTree::new(SceneId(1));
        tree.upsert_node(sdf_box(
            2,
            100.0,
            100.0,
            50.0,
            50.0,
            Some(BoxShadow {
                offset: [5.0, 10.0],
                blur_radius: 12.0,
                spread: 3.0,
                color: ColorRgba([0.0, 0.0, 0.0, 0.5]),
            }),
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(3),
            NodeKind::BackdropBlur {
                bounds: RectF {
                    x: 400.0,
                    y: 400.0,
                    width: 100.0,
                    height: 100.0,
                },
                corners: [CornerSpec::Square; 4],
                blur_radius: 20.0,
                tint: ColorRgba([0.0, 0.0, 0.0, 0.2]),
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children: vec![NodeId(2), NodeId(3)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let tracker = DamageTracker::default();
        let ctx = FrameEvalContext::default();
        let prev = tree.evaluate(&ctx);

        // Remove shadowed box 2 -> damage includes shadow halo:
        // box [100..150, 100..150], shadow [105-15..155+15, 110-15..160+15] = [90..170, 95..175]
        // union = [90..170, 95..175].
        tree.remove_node(NodeId(2));
        let after_remove = tree.evaluate(&ctx);
        let dmg = tracker.compute_damage(Some(&prev), &after_remove, VIEWPORT);
        assert_eq!(
            dmg,
            vec![RectF {
                x: 90.0,
                y: 95.0,
                width: 80.0,
                height: 80.0,
            }]
        );

        // Insert a box near the BackdropBlur within its 20px sample radius -> invalidates blur!
        tree.upsert_node(sdf_box(4, 385.0, 420.0, 10.0, 10.0, None))
            .unwrap();
        tree.set_children(NodeId(1), vec![NodeId(4), NodeId(3)])
            .unwrap();
        let after_near_blur = tree.evaluate(&ctx);
        let dmg_blur = tracker.compute_damage(Some(&after_remove), &after_near_blur, VIEWPORT);
        // Box 4 [385..395, 420..430] overlaps blur sample rect [380..520, 380..520] -> merged into [380..520, 380..520]!
        assert_eq!(
            dmg_blur,
            vec![RectF {
                x: 380.0,
                y: 380.0,
                width: 140.0,
                height: 140.0,
            }]
        );
    }

    #[test]
    fn material_pass_invalidation_and_max_damage_rects_coalescing() {
        let mut tree = SceneTree::new(SceneId(1));
        tree.upsert_node(sdf_box(2, 10.0, 10.0, 20.0, 20.0, None))
            .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(3),
            NodeKind::MaterialPass {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 200.0,
                    height: 200.0,
                },
                shader_id: ShaderId(1),
                uniforms: [0.0; 16],
                inputs: vec![MaterialInput::Backdrop],
                ping_pong_id: Some(7),
                quality_cost: 5,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(4),
            NodeKind::MaterialPass {
                bounds: RectF {
                    x: 500.0,
                    y: 500.0,
                    width: 100.0,
                    height: 100.0,
                },
                shader_id: ShaderId(2),
                uniforms: [0.0; 16],
                inputs: vec![MaterialInput::PingPong(7)],
                ping_pong_id: None,
                quality_cost: 5,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children: vec![NodeId(2), NodeId(3), NodeId(4)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let ctx = FrameEvalContext::default();
        let prev = tree.evaluate(&ctx);

        // Mutating box 2 inside backdrop pass 3 invalidates pass 3 AND downstream ping-pong pass 4!
        tree.upsert_node(sdf_box(2, 15.0, 10.0, 20.0, 20.0, None))
            .unwrap();
        let curr = tree.evaluate(&ctx);
        let tracker = DamageTracker::default();
        let dmg = tracker.compute_damage(Some(&prev), &curr, VIEWPORT);
        assert_eq!(
            dmg,
            vec![
                RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 200.0,
                    height: 200.0,
                },
                RectF {
                    x: 500.0,
                    y: 500.0,
                    width: 100.0,
                    height: 100.0,
                },
            ]
        );

        // Coalesce to `[viewport]` when distinct disjoint damage rects exceed `max_damage_rects`.
        let mut many_tree = SceneTree::new(SceneId(2));
        let mut children = Vec::new();
        for i in 0..20u64 {
            let x = (i as f32) * 50.0;
            many_tree
                .upsert_node(sdf_box(i + 2, x, 10.0, 20.0, 20.0, None))
                .unwrap();
            children.push(NodeId(i + 2));
        }
        many_tree
            .upsert_node(SceneNode::new(
                NodeId(1),
                NodeKind::Group {
                    transform: Transform3D::IDENTITY,
                    clip: None,
                    opacity: 1.0,
                    tile_cache: TileCacheHint::Auto,
                    children,
                },
            ))
            .unwrap();
        many_tree.set_root(Some(NodeId(1))).unwrap();

        let empty_prev = SceneTree::new(SceneId(2)).evaluate(&ctx);
        let many_curr = many_tree.evaluate(&ctx);
        assert_eq!(
            tracker.compute_damage(Some(&empty_prev), &many_curr, VIEWPORT),
            vec![VIEWPORT]
        );
    }

    #[test]
    fn z_order_reorder_and_node_moves_damage_exact_regions() {
        let mut tree = SceneTree::new(SceneId(5));
        tree.upsert_node(sdf_box(2, 10.0, 10.0, 40.0, 40.0, None))
            .unwrap();
        tree.upsert_node(sdf_box(3, 30.0, 10.0, 40.0, 40.0, None))
            .unwrap();
        tree.upsert_node(sdf_box(4, 800.0, 800.0, 50.0, 50.0, None))
            .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children: vec![NodeId(2), NodeId(3), NodeId(4)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let ctx = FrameEvalContext::default();
        let tracker = DamageTracker::default();
        let frame1 = tree.evaluate(&ctx);

        // Bring node 2 above node 3; untouched node 4 at (800, 800) must stay clean!
        tree.set_children(NodeId(1), vec![NodeId(3), NodeId(2), NodeId(4)])
            .unwrap();
        let frame2 = tree.evaluate(&ctx);
        let z_dmg = tracker.compute_damage(Some(&frame1), &frame2, VIEWPORT);
        assert_eq!(z_dmg.len(), 1);
        // Covers the overlap [30..50, 10..50] and does not touch (800, 800).
        assert!(z_dmg[0].contains(35.0, 25.0));
        assert!(!z_dmg[0].contains(810.0, 810.0));

        tree.upsert_node(sdf_box(4, 860.0, 800.0, 50.0, 50.0, None))
            .unwrap();
        let frame3 = tree.evaluate(&ctx);
        assert_eq!(
            tracker.compute_damage(Some(&frame2), &frame3, VIEWPORT),
            vec![RectF {
                x: 800.0,
                y: 800.0,
                width: 110.0,
                height: 50.0,
            }]
        );
    }

    fn group(id: u64, opacity: f32, children: Vec<NodeId>) -> SceneNode {
        SceneNode::new(
            NodeId(id),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity,
                tile_cache: TileCacheHint::Auto,
                children,
            },
        )
    }

    fn backdrop_blur(id: u64, bounds: RectF) -> SceneNode {
        SceneNode::new(
            NodeId(id),
            NodeKind::BackdropBlur {
                bounds,
                corners: [CornerSpec::Square; 4],
                blur_radius: 0.0,
                tint: ColorRgba([0.0, 0.0, 0.0, 0.2]),
            },
        )
    }

    /// Two frames of a chain of `links` backdrop blurs, each overlapping only its two
    /// neighbours, listed so that the one overlapping the box inserted in the second frame comes
    /// last: every round of the propagation invalidates exactly one more link.
    fn reverse_backdrop_chain(links: u64) -> (EvaluatedScene, EvaluatedScene) {
        let mut tree = SceneTree::new(SceneId(9));
        let mut children = Vec::new();
        for link in (0..links).rev() {
            let id = 100 + link;
            tree.upsert_node(backdrop_blur(
                id,
                RectF {
                    x: 100.0 + link as f32 * 0.25,
                    y: 100.0,
                    width: 0.5,
                    height: 1.0,
                },
            ))
            .unwrap();
            children.push(NodeId(id));
        }
        tree.upsert_node(group(1, 1.0, children.clone())).unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        let ctx = FrameEvalContext::default();
        let before = tree.evaluate(&ctx);

        // The box reaches into link 0 only, which starts at 100 and ends where link 2 starts.
        tree.upsert_node(sdf_box(2, 90.0, 100.0, 10.125, 1.0, None))
            .unwrap();
        children.insert(0, NodeId(2));
        tree.upsert_node(group(1, 1.0, children)).unwrap();
        (before, tree.evaluate(&ctx))
    }

    #[test]
    fn a_long_reverse_chain_of_backdrop_readers_damages_the_whole_viewport() {
        let (before, after) = reverse_backdrop_chain(4096);
        assert_eq!(
            DamageTracker::default().compute_damage(Some(&before), &after, VIEWPORT),
            vec![VIEWPORT]
        );
    }

    #[test]
    fn a_short_reverse_chain_of_backdrop_readers_damages_the_box_and_every_link() {
        let (before, after) = reverse_backdrop_chain(10);
        assert_eq!(
            DamageTracker::default().compute_damage(Some(&before), &after, VIEWPORT),
            vec![RectF {
                x: 90.0,
                y: 100.0,
                width: 12.75,
                height: 1.0,
            }]
        );
    }

    /// Changing the outermost of 31 nested translucent groups changes every group's effective
    /// opacity, so each group adds all 4,000 leaves before and after: the collected damage stays
    /// bounded and is the one rectangle around the leaves.
    #[test]
    fn nested_translucent_groups_around_many_leaves_damage_the_box_around_them() {
        let mut tree = SceneTree::new(SceneId(11));
        let mut leaves = Vec::new();
        for index in 0..4000u64 {
            let (column, row) = (index % 100, index / 100);
            tree.upsert_node(sdf_box(
                10_000 + index,
                10.0 + column as f32 * 4.0,
                20.0 + row as f32 * 4.0,
                2.0,
                2.0,
                None,
            ))
            .unwrap();
            leaves.push(NodeId(10_000 + index));
        }
        let groups = 31u64;
        let set_groups = |tree: &mut SceneTree, outer_opacity: f32| {
            let mut children = leaves.clone();
            for depth in (0..groups).rev() {
                let opacity = if depth == 0 { outer_opacity } else { 0.9 };
                tree.upsert_node(group(1 + depth, opacity, children))
                    .unwrap();
                children = vec![NodeId(1 + depth)];
            }
        };
        set_groups(&mut tree, 0.9);
        tree.set_root(Some(NodeId(1))).unwrap();
        let ctx = FrameEvalContext::default();
        let before = tree.evaluate(&ctx);
        set_groups(&mut tree, 0.8);
        let after = tree.evaluate(&ctx);
        assert_eq!(after.groups.len(), groups as usize);

        assert_eq!(
            DamageTracker::default().compute_damage(Some(&before), &after, VIEWPORT),
            vec![RectF {
                x: 10.0,
                y: 20.0,
                width: 398.0,
                height: 158.0,
            }]
        );
    }

    #[test]
    fn more_disjoint_changes_than_the_bound_damage_the_box_around_them() {
        let mut tree = SceneTree::new(SceneId(12));
        let mut children = Vec::new();
        for index in 0..65u64 {
            tree.upsert_node(sdf_box(
                index + 2,
                index as f32 * 25.0,
                10.0,
                10.0,
                10.0,
                None,
            ))
            .unwrap();
            children.push(NodeId(index + 2));
        }
        tree.upsert_node(group(1, 1.0, children)).unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        let ctx = FrameEvalContext::default();
        let empty = SceneTree::new(SceneId(12)).evaluate(&ctx);
        assert_eq!(
            DamageTracker::default().compute_damage(Some(&empty), &tree.evaluate(&ctx), VIEWPORT),
            vec![RectF {
                x: 0.0,
                y: 10.0,
                width: 64.0 * 25.0 + 10.0,
                height: 10.0,
            }]
        );
    }

    #[test]
    fn bounded_damage_keeps_the_bound_and_then_holds_the_box_around_everything() {
        let rect = |index: usize| RectF {
            x: index as f32 * 20.0,
            y: 5.0,
            width: 10.0,
            height: 10.0,
        };
        let filled = || {
            let mut damage = BoundedDamage::new();
            for index in 0..MAX_RAW_DAMAGE_RECTS {
                damage.push(rect(index));
            }
            damage
        };
        assert_eq!(
            filled().into_rects(),
            (0..MAX_RAW_DAMAGE_RECTS).map(rect).collect::<Vec<_>>()
        );

        let mut more = filled();
        more.push(rect(MAX_RAW_DAMAGE_RECTS));
        assert_eq!(
            more.into_rects(),
            vec![RectF {
                x: 0.0,
                y: 5.0,
                width: MAX_RAW_DAMAGE_RECTS as f32 * 20.0 + 10.0,
                height: 10.0,
            }]
        );
    }

    #[test]
    fn only_backdrop_blurs_and_passes_reading_the_backdrop_read_their_backdrop() {
        let bounds = RectF {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        };
        let pass = |inputs: Vec<MaterialInput>| NodeKind::MaterialPass {
            bounds,
            shader_id: ShaderId(1),
            uniforms: [0.0; 16],
            inputs,
            ping_pong_id: None,
            quality_cost: 1,
        };
        assert!(backdrop_blur(1, bounds).kind.reads_backdrop());
        assert!(pass(vec![
            MaterialInput::Resource(ResourceId(1)),
            MaterialInput::Backdrop,
            MaterialInput::PingPong(3),
        ])
        .reads_backdrop());
        assert!(!pass(Vec::new()).reads_backdrop());
        assert!(!pass(vec![
            MaterialInput::Resource(ResourceId(1)),
            MaterialInput::Surface(SurfaceId(2)),
            MaterialInput::PingPong(3),
        ])
        .reads_backdrop());
        assert!(!sdf_box(1, 0.0, 0.0, 10.0, 10.0, None).kind.reads_backdrop());
        assert!(!NodeKind::Mesh3D {
            bounds,
            vertices: Vec::new(),
            indices: Vec::new(),
            material: MaterialRef::default(),
            lights: Vec::new(),
        }
        .reads_backdrop());
    }
}

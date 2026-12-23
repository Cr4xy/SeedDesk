//! Retained scene tree with invariant checking, metadata collection, hit testing,
//! and animation evaluation.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    animation::{evaluate_track, evaluate_track_at, FingerprintHasher},
    nodes::{check_unit_interval, sdf_box_distance},
    AnimatableProperty, AnimationBinding, AnimationTrack, AnimationValue, BoxFill, ControlAnchor,
    EvaluatedGroup, EvaluatedNode, EvaluatedScene, FrameEvalContext, LightSource, LiveSource,
    NodeId, NodeKind, RectF, SceneBudget, SceneDelta, SceneDeltaBatch, SceneError, SceneId,
    SceneNode, ShownTextMeta, TileCacheHint, Transform3D, VectorFill, OPAQUE_GROUP_OPACITY,
};

/// Validated scene tree: each node has at most one parent and appears once per child list, so root
/// walks visit each node at most once. Re-attaching a node moves it from its old parent so
/// incremental batches work when the new group arrives before the old one updates.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneTree {
    scene_id: SceneId,
    root: Option<NodeId>,
    nodes: BTreeMap<NodeId, SceneNode>,
    parents: BTreeMap<NodeId, NodeId>,
    budget: SceneBudget,
    revision: u64,
    next_generation: u64,
    /// [`SceneNode::approx_bytes`] summed over every node.
    total_bytes: usize,
}

impl SceneTree {
    pub fn new(scene_id: SceneId) -> Self {
        Self::with_budget(scene_id, SceneBudget::default())
    }

    pub fn with_budget(scene_id: SceneId, budget: SceneBudget) -> Self {
        Self {
            scene_id,
            root: None,
            nodes: BTreeMap::new(),
            parents: BTreeMap::new(),
            budget,
            revision: 0,
            next_generation: 1,
            total_bytes: 0,
        }
    }

    pub fn scene_id(&self) -> SceneId {
        self.scene_id
    }

    pub fn root(&self) -> Option<NodeId> {
        self.root
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn budget(&self) -> &SceneBudget {
        &self.budget
    }

    /// The approximate bytes the tree's nodes hold ([`SceneNode::approx_bytes`]).
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn node(&self, id: NodeId) -> Option<&SceneNode> {
        self.nodes.get(&id)
    }

    pub fn nodes(&self) -> &BTreeMap<NodeId, SceneNode> {
        &self.nodes
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.parents.get(&id).copied()
    }

    /// Inserts or replaces a node after validating geometry, colors, budgets,
    /// missing and duplicate children, acyclicity, and maximum depth. A child
    /// that belongs to another group moves here.
    pub fn upsert_node(&mut self, node: SceneNode) -> Result<(), SceneError> {
        self.transact(|txn| txn.upsert_node(node))
    }

    /// Removes `id`, detaching it from its parent group, clearing `root` when equal, and removing
    /// its descendants apart from the root.
    pub fn remove_node(&mut self, id: NodeId) -> bool {
        self.transact(|txn| Ok(txn.remove_node(id)))
            .unwrap_or(false)
    }

    pub fn set_root(&mut self, root: Option<NodeId>) -> Result<(), SceneError> {
        self.transact(|txn| txn.set_root(root))
    }

    /// Replaces the child list of an existing [`NodeKind::Group`] node. A
    /// child that belongs to another group moves here.
    pub fn set_children(
        &mut self,
        parent: NodeId,
        children: Vec<NodeId>,
    ) -> Result<(), SceneError> {
        self.transact(|txn| txn.set_children(parent, children))
    }

    pub fn apply_delta(&mut self, delta: SceneDelta) -> Result<(), SceneError> {
        self.transact(|txn| txn.apply_delta(delta))
    }

    /// Atomically applies `batch`, rolling back on any validation, invariant, or budget failure.
    /// Undoing costs what the batch touched rather than copying the whole tree.
    pub fn apply_batch(&mut self, batch: SceneDeltaBatch) -> Result<(), SceneError> {
        self.apply_batch_with_node_limit(batch, usize::MAX)
    }

    /// [`Self::apply_batch`], refusing the batch as well if the tree holds
    /// more than `max_nodes` nodes after any delta: for a producer held below
    /// the tree's own node budget, which keeps room for nodes of its own.
    pub fn apply_batch_with_node_limit(
        &mut self,
        batch: SceneDeltaBatch,
        max_nodes: usize,
    ) -> Result<(), SceneError> {
        let starts_with_reset = matches!(batch.deltas.first(), Some(SceneDelta::Reset { .. }));
        if !starts_with_reset && batch.scene_id != self.scene_id {
            return Err(SceneError::SceneIdMismatch {
                expected: self.scene_id,
                found: batch.scene_id,
            });
        }
        self.transact(|txn| {
            for delta in batch.deltas {
                txn.apply_delta(delta)?;
                let held = txn.tree.nodes.len();
                if held > max_nodes {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_nodes",
                        limit: max_nodes,
                        actual: held,
                    });
                }
            }
            Ok(())
        })
    }

    /// Runs `apply` as one all-or-nothing transaction: the depth and byte
    /// budgets are checked on its result, and any failure undoes every
    /// change it made.
    fn transact<T>(
        &mut self,
        apply: impl FnOnce(&mut Txn<'_>) -> Result<T, SceneError>,
    ) -> Result<T, SceneError> {
        let mut txn = Txn::begin(self);
        match apply(&mut txn).and_then(|value| txn.check_result().map(|()| value)) {
            Ok(value) => Ok(value),
            Err(err) => {
                txn.roll_back();
                Err(err)
            }
        }
    }
    /// Collects all visible copyable text metadata in painter's z-order.
    pub fn collect_shown_text(&self) -> Vec<ShownTextMeta> {
        let mut out = Vec::new();
        if let Some(root) = self.root {
            self.walk_shown_text(root, &mut out);
        }
        out
    }

    fn walk_shown_text(&self, id: NodeId, out: &mut Vec<ShownTextMeta>) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        if !node.visible {
            return;
        }
        if let Some(meta) = &node.shown_text {
            out.push(meta.clone());
        } else if let NodeKind::GlyphRun {
            shown_line: Some(line),
            ..
        } = &node.kind
        {
            out.push(ShownTextMeta {
                node: node.id,
                text: line.text.clone(),
                language: line.language.clone(),
            });
        }
        if let NodeKind::Group { children, .. } = &node.kind {
            for &child in children {
                self.walk_shown_text(child, out);
            }
        }
    }

    /// Collects all visible control anchors in painter's z-order, resolving
    /// their bounds into world coordinates.
    pub fn collect_control_anchors(&self) -> Vec<ControlAnchor> {
        let mut out = Vec::new();
        if let Some(root) = self.root {
            self.walk_control_anchors(root, Transform3D::IDENTITY, &mut out);
        }
        out
    }

    fn walk_control_anchors(
        &self,
        id: NodeId,
        parent_transform: Transform3D,
        out: &mut Vec<ControlAnchor>,
    ) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        if !node.visible {
            return;
        }
        let node_transform = match &node.kind {
            NodeKind::Group { transform, .. } => parent_transform.then(*transform),
            _ => parent_transform,
        };
        if let Some(anchor) = &node.control_anchor {
            let mut resolved = anchor.clone();
            resolved.bounds = node_transform.transform_rect_aabb(anchor.bounds);
            out.push(resolved);
        } else if let NodeKind::ControlAnchorNode {
            role, name, bounds, ..
        } = &node.kind
        {
            out.push(ControlAnchor {
                node: node.id,
                role: role.clone(),
                name: name.clone(),
                bounds: node_transform.transform_rect_aabb(*bounds),
            });
        }
        if let NodeKind::Group { children, .. } = &node.kind {
            for &child in children {
                self.walk_control_anchors(child, node_transform, out);
            }
        }
    }

    /// Returns the topmost visible leaf node containing world coordinate
    /// `(x, y)`, respecting nested group transforms, clips (including rounded
    /// and cut corners), and painter's z-order.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<NodeId> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let root = self.root?;
        self.hit_test_node(root, Transform3D::IDENTITY, x, y)
    }

    fn hit_test_node(
        &self,
        id: NodeId,
        parent_transform: Transform3D,
        world_x: f32,
        world_y: f32,
    ) -> Option<NodeId> {
        let node = self.nodes.get(&id)?;
        if !node.visible {
            return None;
        }
        match &node.kind {
            NodeKind::Group {
                transform,
                clip,
                children,
                ..
            } => {
                let world_transform = parent_transform.then(*transform);
                if let Some(clip) = clip {
                    let [lx, ly] = world_transform.unproject_xy_to_local_plane(world_x, world_y)?;
                    if !clip.contains(lx, ly) {
                        return None;
                    }
                }
                for &child in children.iter().rev() {
                    if let Some(hit) = self.hit_test_node(child, world_transform, world_x, world_y)
                    {
                        return Some(hit);
                    }
                }
                None
            }
            NodeKind::SdfBox {
                bounds, corners, ..
            }
            | NodeKind::BackdropBlur {
                bounds, corners, ..
            } => {
                let [lx, ly] = parent_transform.unproject_xy_to_local_plane(world_x, world_y)?;
                if bounds.contains(lx, ly) && sdf_box_distance(*bounds, *corners, [lx, ly]) <= 0.0 {
                    Some(node.id)
                } else {
                    None
                }
            }
            other => {
                let bounds = other.local_bounds()?;
                let [lx, ly] = parent_transform.unproject_xy_to_local_plane(world_x, world_y)?;
                if bounds.contains(lx, ly) {
                    Some(node.id)
                } else {
                    None
                }
            }
        }
    }

    pub fn evaluate(&self, ctx: &FrameEvalContext) -> EvaluatedScene {
        let mut nodes = Vec::new();
        let mut groups = Vec::new();
        let mut has_active_animations = false;
        if let Some(root) = self.root {
            self.eval_node(
                root,
                Transform3D::IDENTITY,
                None,
                1.0,
                TileCacheHint::Auto,
                ctx,
                &mut nodes,
                &mut groups,
                &mut has_active_animations,
            );
        }
        EvaluatedScene {
            scene_id: self.scene_id,
            revision: self.revision,
            present_time_ns: ctx.present_time_ns,
            nodes,
            groups: groups.into_iter().flatten().collect(),
            has_active_animations,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_node(
        &self,
        id: NodeId,
        parent_transform: Transform3D,
        parent_clip: Option<RectF>,
        parent_opacity: f32,
        inherited_tile_cache: TileCacheHint,
        ctx: &FrameEvalContext,
        out: &mut Vec<EvaluatedNode>,
        groups: &mut Vec<Option<EvaluatedGroup>>,
        has_active_animations: &mut bool,
    ) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        if !node.visible {
            return;
        }

        let base_center = match &node.kind {
            NodeKind::Group { transform, .. } => {
                let p = parent_transform
                    .then(*transform)
                    .transform_point(0.0, 0.0, 0.0);
                [p[0], p[1]]
            }
            other => {
                let c = other
                    .local_bounds()
                    .map_or([0.0, 0.0], |bounds| bounds.center());
                let p = parent_transform.transform_point(c[0], c[1], 0.0);
                [p[0], p[1]]
            }
        };

        // Pointer coords arrive in drawn/output space while a node's translation sits in its own
        // transform's frame; transforming the pointer into `frame` keeps pointer-following nodes
        // under the pointer across parent scales/offsets.
        let frame = match &node.kind {
            NodeKind::Group { transform, .. } => parent_transform.then(*transform),
            _ => parent_transform,
        };
        let mut pointer_in_frame = None;
        let mut anim_state = AnimAccumulator::default();
        let mut evaluated_kind = node.kind.clone();
        let shader_node = matches!(
            node.kind,
            NodeKind::MaterialPass { .. } | NodeKind::Mesh3D { .. }
        );
        for binding in &node.animations {
            let blind_pointer =
                ctx.blind_shader_pointer && (binding.property.is_shader_property() || shader_node);
            let follows_pointer = matches!(
                binding.property,
                AnimatableProperty::TranslationX | AnimatableProperty::TranslationY
            ) && matches!(
                binding.track,
                AnimationTrack::Live {
                    source: LiveSource::PointerX | LiveSource::PointerY,
                    ..
                }
            );
            let eval = if blind_pointer {
                evaluate_track_at(&binding.track, ctx, base_center, [0.0; 2], true)
            } else if follows_pointer {
                let pointer = *pointer_in_frame.get_or_insert_with(|| {
                    frame
                        .unproject_xy_to_local_plane(ctx.pointer_pos[0], ctx.pointer_pos[1])
                        .unwrap_or(ctx.pointer_pos)
                });
                evaluate_track_at(&binding.track, ctx, base_center, pointer, false)
            } else {
                evaluate_track(&binding.track, ctx, base_center)
            };
            if eval.active {
                *has_active_animations = true;
            }
            if let Some(value) = eval.value {
                anim_state.apply(binding.property, value, &mut evaluated_kind);
            }
        }
        let anim_transform = anim_state.build_transform();

        let light_pointer = if ctx.blind_shader_pointer {
            [0.0; 2]
        } else {
            ctx.pointer_pos
        };
        if let NodeKind::Mesh3D { lights, .. } = &mut evaluated_kind {
            for light in lights.iter_mut() {
                if let LightSource::PointerBound {
                    z_height,
                    color,
                    intensity,
                    radius,
                } = *light
                {
                    *light = LightSource::Point {
                        position: [light_pointer[0], light_pointer[1], z_height],
                        color,
                        intensity,
                        radius,
                    };
                }
            }
        }

        match evaluated_kind {
            NodeKind::Group {
                transform,
                clip,
                opacity,
                tile_cache,
                children,
            } => {
                let local_opacity = anim_state.opacity.unwrap_or(opacity).clamp(0.0, 1.0);
                let effective_opacity = (parent_opacity * local_opacity).clamp(0.0, 1.0);
                let world_transform = parent_transform.then(transform).then(anim_transform);
                let next_clip = match clip {
                    None => parent_clip,
                    Some(shape) => {
                        let world_clip = world_transform.transform_rect_aabb(shape.bounds());
                        match parent_clip {
                            None => Some(world_clip),
                            Some(existing) => {
                                Some(existing.intersect(world_clip).unwrap_or(RectF::EMPTY))
                            }
                        }
                    }
                };
                let next_tile_cache = match tile_cache {
                    TileCacheHint::Auto => inherited_tile_cache,
                    explicit => explicit,
                };
                // Reserve slot before recursing into children to preserve tree order.
                let first = out.len();
                let slot = (local_opacity < OPAQUE_GROUP_OPACITY).then(|| {
                    groups.push(None);
                    groups.len() - 1
                });
                for child in children {
                    self.eval_node(
                        child,
                        world_transform,
                        next_clip,
                        effective_opacity,
                        next_tile_cache,
                        ctx,
                        out,
                        groups,
                        has_active_animations,
                    );
                }
                let end = out.len();
                if let Some(slot) = slot.filter(|_| end > first) {
                    groups[slot] = Some(EvaluatedGroup {
                        id: node.id,
                        first,
                        end,
                        opacity: local_opacity,
                        effective_opacity,
                    });
                }
            }
            mut leaf_kind => {
                let world_transform = parent_transform.then(anim_transform);
                let own_opacity = match &mut leaf_kind {
                    NodeKind::ExternalSurface { opacity, .. } => {
                        if let Some(override_op) = anim_state.opacity {
                            *opacity = override_op.clamp(0.0, 1.0);
                        }
                        *opacity
                    }
                    _ => anim_state.opacity.unwrap_or(1.0),
                };
                let effective_opacity = (parent_opacity * own_opacity).clamp(0.0, 1.0);
                if parent_clip.is_some_and(RectF::is_empty) {
                    return;
                }
                let local_bounds = leaf_kind.local_bounds().unwrap_or(RectF::EMPTY);
                let world_bounds = world_transform.transform_rect_aabb(local_bounds);

                let content_fingerprint = compute_node_fingerprint(
                    node.id,
                    world_transform,
                    parent_clip,
                    effective_opacity,
                    &leaf_kind,
                    node.surface_effect.as_deref(),
                );
                out.push(EvaluatedNode {
                    id: node.id,
                    generation: node.generation,
                    world_transform,
                    world_bounds,
                    clip: parent_clip,
                    effective_opacity,
                    tile_cache: inherited_tile_cache,
                    kind: leaf_kind,
                    content_fingerprint,
                    shown_text: node.shown_text.clone(),
                    control_anchor: node.control_anchor.clone(),
                    surface_effect: node.surface_effect.clone(),
                });
            }
        }
    }
}

/// More nodes than this given a new parent in one transaction check the
/// whole tree's depth in one pass instead of each moved subtree.
const FULL_DEPTH_CHECK_AFTER: usize = 16;

fn depth_exceeded(limit: usize, actual: usize) -> SceneError {
    SceneError::BudgetExceeded {
        resource: "max_depth",
        limit,
        actual,
    }
}

fn group_children(node: &SceneNode) -> &[NodeId] {
    match &node.kind {
        NodeKind::Group { children, .. } => children,
        _ => &[],
    }
}

/// One change a [`Txn`] made, kept so it can be undone. Replaced values move
/// in here rather than being copied.
enum Undo {
    /// The node `id` was before, or `None` when it did not exist. Boxed,
    /// as a node is far larger than every other change.
    Node {
        id: NodeId,
        old: Option<Box<SceneNode>>,
    },
    Parent {
        id: NodeId,
        old: Option<NodeId>,
    },
    ChildDetached {
        parent: NodeId,
        index: usize,
        child: NodeId,
        generation: u64,
    },
    Children {
        id: NodeId,
        children: Vec<NodeId>,
        generation: u64,
    },
    Transform {
        id: NodeId,
        transform: Transform3D,
        generation: u64,
    },
    Opacity {
        id: NodeId,
        opacity: f32,
        generation: u64,
    },
    Visible {
        id: NodeId,
        visible: bool,
        generation: u64,
    },
    Animations {
        id: NodeId,
        animations: Vec<AnimationBinding>,
        generation: u64,
    },
    Reset {
        nodes: BTreeMap<NodeId, SceneNode>,
        parents: BTreeMap<NodeId, NodeId>,
    },
}

struct Txn<'t> {
    tree: &'t mut SceneTree,
    undo: Vec<Undo>,
    scene_id: SceneId,
    root: Option<NodeId>,
    revision: u64,
    next_generation: u64,
    total_bytes: usize,
    /// Nodes given a new parent, whose depth [`Self::check_result`] checks.
    attached: BTreeSet<NodeId>,
}

impl<'t> Txn<'t> {
    fn begin(tree: &'t mut SceneTree) -> Self {
        Self {
            scene_id: tree.scene_id,
            root: tree.root,
            revision: tree.revision,
            next_generation: tree.next_generation,
            total_bytes: tree.total_bytes,
            tree,
            undo: Vec::new(),
            attached: BTreeSet::new(),
        }
    }

    fn roll_back(&mut self) {
        let tree = &mut *self.tree;
        while let Some(undo) = self.undo.pop() {
            match undo {
                Undo::Node { id, old } => {
                    match old {
                        Some(node) => tree.nodes.insert(id, *node),
                        None => tree.nodes.remove(&id),
                    };
                }
                Undo::Parent { id, old } => {
                    match old {
                        Some(parent) => tree.parents.insert(id, parent),
                        None => tree.parents.remove(&id),
                    };
                }
                Undo::ChildDetached {
                    parent,
                    index,
                    child,
                    generation,
                } => {
                    if let Some(node) = tree.nodes.get_mut(&parent) {
                        if let NodeKind::Group { children, .. } = &mut node.kind {
                            children.insert(index.min(children.len()), child);
                        }
                        node.generation = generation;
                    }
                }
                Undo::Children {
                    id,
                    children: old,
                    generation,
                } => {
                    if let Some(node) = tree.nodes.get_mut(&id) {
                        if let NodeKind::Group { children, .. } = &mut node.kind {
                            *children = old;
                        }
                        node.generation = generation;
                    }
                }
                Undo::Transform {
                    id,
                    transform: old,
                    generation,
                } => {
                    if let Some(node) = tree.nodes.get_mut(&id) {
                        if let NodeKind::Group { transform, .. } = &mut node.kind {
                            *transform = old;
                        }
                        node.generation = generation;
                    }
                }
                Undo::Opacity {
                    id,
                    opacity: old,
                    generation,
                } => {
                    if let Some(node) = tree.nodes.get_mut(&id) {
                        if let NodeKind::Group { opacity, .. }
                        | NodeKind::ExternalSurface { opacity, .. } = &mut node.kind
                        {
                            *opacity = old;
                        }
                        node.generation = generation;
                    }
                }
                Undo::Visible {
                    id,
                    visible,
                    generation,
                } => {
                    if let Some(node) = tree.nodes.get_mut(&id) {
                        node.visible = visible;
                        node.generation = generation;
                    }
                }
                Undo::Animations {
                    id,
                    animations,
                    generation,
                } => {
                    if let Some(node) = tree.nodes.get_mut(&id) {
                        node.animations = animations;
                        node.generation = generation;
                    }
                }
                Undo::Reset { nodes, parents } => {
                    tree.nodes = nodes;
                    tree.parents = parents;
                }
            }
        }
        tree.scene_id = self.scene_id;
        tree.root = self.root;
        tree.revision = self.revision;
        tree.next_generation = self.next_generation;
        tree.total_bytes = self.total_bytes;
    }

    /// Checks the budgets only the transaction's result can break: the
    /// depth of every subtree it attached somewhere, and the tree's bytes,
    /// which may stay over a lowered limit only while shrinking.
    fn check_result(&self) -> Result<(), SceneError> {
        let tree = &*self.tree;
        if tree.total_bytes > tree.budget.max_total_bytes && tree.total_bytes > self.total_bytes {
            return Err(SceneError::BudgetExceeded {
                resource: "max_total_bytes",
                limit: tree.budget.max_total_bytes,
                actual: tree.total_bytes,
            });
        }
        let max_depth = tree.budget.max_depth;
        let mut stack: Vec<(NodeId, usize)> = Vec::new();
        if self.attached.len() > FULL_DEPTH_CHECK_AFTER {
            stack.extend(
                tree.nodes
                    .keys()
                    .filter(|id| !tree.parents.contains_key(id))
                    .map(|&id| (id, 1)),
            );
        } else {
            for &id in &self.attached {
                if !tree.nodes.contains_key(&id) {
                    continue;
                }
                let mut depth = 1;
                let mut ancestor = tree.parents.get(&id);
                while let Some(&parent) = ancestor {
                    depth += 1;
                    if depth > max_depth {
                        return Err(depth_exceeded(max_depth, depth));
                    }
                    ancestor = tree.parents.get(&parent);
                }
                stack.push((id, depth));
            }
        }
        while let Some((id, depth)) = stack.pop() {
            if depth > max_depth {
                return Err(depth_exceeded(max_depth, depth));
            }
            if let Some(node) = tree.nodes.get(&id) {
                stack.extend(group_children(node).iter().map(|&child| (child, depth + 1)));
            }
        }
        Ok(())
    }

    fn allocate_generation(&mut self) -> u64 {
        let gen = self.tree.next_generation;
        self.tree.next_generation = self.tree.next_generation.saturating_add(1);
        gen
    }

    fn bump_revision(&mut self) {
        self.tree.revision = self.tree.revision.saturating_add(1);
    }

    fn change_bytes(&mut self, before: usize, after: usize) {
        self.tree.total_bytes = self
            .tree
            .total_bytes
            .saturating_sub(before)
            .saturating_add(after);
    }

    /// Verifies that `children` of `parent` exist, appear once each, and
    /// close no cycle: none is `parent` or one of its ancestors. The walk up
    /// stops at the depth budget, which a deeper `parent` already breaks.
    fn validate_children(&self, parent: NodeId, children: &[NodeId]) -> Result<(), SceneError> {
        let tree = &*self.tree;
        let mut listed = BTreeSet::new();
        for &child in children {
            if child == parent {
                return Err(SceneError::CycleDetected { node: parent });
            }
            if !tree.nodes.contains_key(&child) {
                return Err(SceneError::NodeNotFound(child));
            }
            if !listed.insert(child) {
                return Err(SceneError::DuplicateChild { parent, child });
            }
        }
        if children.is_empty() {
            return Ok(());
        }
        let max_depth = tree.budget.max_depth;
        // `parent` stands at `depth`, so its children one level below it.
        let mut depth = 1;
        let mut ancestor = tree.parents.get(&parent);
        while let Some(&above) = ancestor {
            if listed.contains(&above) {
                return Err(SceneError::CycleDetected { node: above });
            }
            depth += 1;
            if depth + 1 > max_depth {
                return Err(depth_exceeded(max_depth, depth + 1));
            }
            ancestor = tree.parents.get(&above);
        }
        Ok(())
    }

    fn set_parent(&mut self, id: NodeId, parent: Option<NodeId>) {
        let old = match parent {
            Some(parent) => self.tree.parents.insert(id, parent),
            None => self.tree.parents.remove(&id),
        };
        if old != parent {
            self.undo.push(Undo::Parent { id, old });
        }
    }

    fn detach_from(&mut self, parent: NodeId, child: NodeId) {
        let generation = self.allocate_generation();
        let Some(node) = self.tree.nodes.get_mut(&parent) else {
            return;
        };
        let NodeKind::Group { children, .. } = &mut node.kind else {
            return;
        };
        let Some(index) = children.iter().position(|&c| c == child) else {
            return;
        };
        children.remove(index);
        let old_generation = std::mem::replace(&mut node.generation, generation);
        self.undo.push(Undo::ChildDetached {
            parent,
            index,
            child,
            generation: old_generation,
        });
        self.change_bytes(std::mem::size_of::<NodeId>(), 0);
    }

    /// Points the parent links at `parent`'s new children: those it no
    /// longer lists lose their parent, and those it newly lists move here
    /// from wherever they were.
    fn link_children(&mut self, parent: NodeId, old: &[NodeId], new: &[NodeId]) {
        let kept: BTreeSet<NodeId> = new.iter().copied().collect();
        for &child in old {
            if !kept.contains(&child) && self.tree.parents.get(&child) == Some(&parent) {
                self.set_parent(child, None);
            }
        }
        for &child in new {
            match self.tree.parents.get(&child).copied() {
                Some(current) if current == parent => {}
                current => {
                    if let Some(current) = current {
                        self.detach_from(current, child);
                    }
                    self.set_parent(child, Some(parent));
                    self.attached.insert(child);
                }
            }
        }
    }

    fn upsert_node(&mut self, mut node: SceneNode) -> Result<(), SceneError> {
        let budget = self.tree.budget;
        node.validate(&budget)?;
        let id = node.id;
        let is_new = !self.tree.nodes.contains_key(&id);
        if is_new && self.tree.nodes.len() + 1 > budget.max_nodes {
            return Err(SceneError::BudgetExceeded {
                resource: "max_nodes",
                limit: budget.max_nodes,
                actual: self.tree.nodes.len() + 1,
            });
        }
        if budget.max_depth == 0 {
            return Err(depth_exceeded(0, 1));
        }
        self.validate_children(id, group_children(&node))?;
        node.generation = self.allocate_generation();
        let new_children = group_children(&node).to_vec();
        let new_bytes = node.approx_bytes();
        let old = self.tree.nodes.insert(id, node);
        let old_bytes = old.as_ref().map_or(0, SceneNode::approx_bytes);
        let old_children = old
            .as_ref()
            .map(group_children)
            .unwrap_or_default()
            .to_vec();
        self.undo.push(Undo::Node {
            id,
            old: old.map(Box::new),
        });
        self.change_bytes(old_bytes, new_bytes);
        self.link_children(id, &old_children, &new_children);
        self.bump_revision();
        Ok(())
    }

    fn remove_node(&mut self, id: NodeId) -> bool {
        if !self.tree.nodes.contains_key(&id) {
            return false;
        }
        if let Some(parent) = self.tree.parents.get(&id).copied() {
            self.detach_from(parent, id);
            self.set_parent(id, None);
        }
        if self.tree.root == Some(id) {
            self.tree.root = None;
        }
        let mut doomed = vec![id];
        while let Some(next) = doomed.pop() {
            let Some(node) = self.tree.nodes.remove(&next) else {
                continue;
            };
            for &child in group_children(&node) {
                self.set_parent(child, None);
                if self.tree.root != Some(child) {
                    doomed.push(child);
                }
            }
            self.change_bytes(node.approx_bytes(), 0);
            self.undo.push(Undo::Node {
                id: next,
                old: Some(Box::new(node)),
            });
        }
        self.bump_revision();
        true
    }

    fn set_root(&mut self, root: Option<NodeId>) -> Result<(), SceneError> {
        if let Some(id) = root {
            if !self.tree.nodes.contains_key(&id) {
                return Err(SceneError::NodeNotFound(id));
            }
            if self.tree.budget.max_depth == 0 {
                return Err(depth_exceeded(0, 1));
            }
        }
        self.tree.root = root;
        self.bump_revision();
        Ok(())
    }

    fn set_children(&mut self, parent: NodeId, children: Vec<NodeId>) -> Result<(), SceneError> {
        let Some(existing) = self.tree.nodes.get(&parent) else {
            return Err(SceneError::NodeNotFound(parent));
        };
        if !matches!(existing.kind, NodeKind::Group { .. }) {
            return Err(SceneError::NotAGroup(parent));
        }
        let max_nodes = self.tree.budget.max_nodes;
        if children.len() > max_nodes {
            return Err(SceneError::BudgetExceeded {
                resource: "max_nodes",
                limit: max_nodes,
                actual: children.len(),
            });
        }
        self.validate_children(parent, &children)?;
        let generation = self.allocate_generation();
        let Some(node) = self.tree.nodes.get_mut(&parent) else {
            return Err(SceneError::NodeNotFound(parent));
        };
        let NodeKind::Group { children: slot, .. } = &mut node.kind else {
            return Err(SceneError::NotAGroup(parent));
        };
        let old = std::mem::replace(slot, children.clone());
        let old_generation = std::mem::replace(&mut node.generation, generation);
        let id_bytes = std::mem::size_of::<NodeId>();
        self.change_bytes(old.len() * id_bytes, children.len() * id_bytes);
        self.link_children(parent, &old, &children);
        self.undo.push(Undo::Children {
            id: parent,
            children: old,
            generation: old_generation,
        });
        self.bump_revision();
        Ok(())
    }

    fn apply_delta(&mut self, delta: SceneDelta) -> Result<(), SceneError> {
        match delta {
            SceneDelta::Reset { scene_id } => {
                let nodes = std::mem::take(&mut self.tree.nodes);
                let parents = std::mem::take(&mut self.tree.parents);
                self.undo.push(Undo::Reset { nodes, parents });
                self.tree.scene_id = scene_id;
                self.tree.root = None;
                self.tree.total_bytes = 0;
                self.bump_revision();
                Ok(())
            }
            SceneDelta::SetRoot(root) => self.set_root(root),
            SceneDelta::UpsertNode(node) => self.upsert_node(node),
            SceneDelta::RemoveNode(id) => {
                self.remove_node(id);
                Ok(())
            }
            SceneDelta::SetChildren { parent, children } => self.set_children(parent, children),
            SceneDelta::SetTransform { node, transform } => {
                if !transform.is_finite() {
                    return Err(SceneError::NonFiniteValue {
                        field: "set_transform.transform",
                    });
                }
                let generation = self.allocate_generation();
                let entry = self
                    .tree
                    .nodes
                    .get_mut(&node)
                    .ok_or(SceneError::NodeNotFound(node))?;
                let NodeKind::Group { transform: t, .. } = &mut entry.kind else {
                    return Err(SceneError::NotAGroup(node));
                };
                let old = std::mem::replace(t, transform);
                let old_generation = std::mem::replace(&mut entry.generation, generation);
                self.undo.push(Undo::Transform {
                    id: node,
                    transform: old,
                    generation: old_generation,
                });
                self.bump_revision();
                Ok(())
            }
            SceneDelta::SetOpacity { node, opacity } => {
                check_unit_interval(opacity, "set_opacity.opacity")?;
                let generation = self.allocate_generation();
                let entry = self
                    .tree
                    .nodes
                    .get_mut(&node)
                    .ok_or(SceneError::NodeNotFound(node))?;
                let (NodeKind::Group { opacity: o, .. }
                | NodeKind::ExternalSurface { opacity: o, .. }) = &mut entry.kind
                else {
                    return Err(SceneError::UnsupportedProperty {
                        node,
                        property: "opacity",
                    });
                };
                let old = std::mem::replace(o, opacity);
                let old_generation = std::mem::replace(&mut entry.generation, generation);
                self.undo.push(Undo::Opacity {
                    id: node,
                    opacity: old,
                    generation: old_generation,
                });
                self.bump_revision();
                Ok(())
            }
            SceneDelta::SetVisible { node, visible } => {
                let generation = self.allocate_generation();
                let entry = self
                    .tree
                    .nodes
                    .get_mut(&node)
                    .ok_or(SceneError::NodeNotFound(node))?;
                let old = std::mem::replace(&mut entry.visible, visible);
                let old_generation = std::mem::replace(&mut entry.generation, generation);
                self.undo.push(Undo::Visible {
                    id: node,
                    visible: old,
                    generation: old_generation,
                });
                self.bump_revision();
                Ok(())
            }
            SceneDelta::SetAnimations { node, animations } => {
                let limit = self.tree.budget.max_animations_per_node;
                if animations.len() > limit {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_animations_per_node",
                        limit,
                        actual: animations.len(),
                    });
                }
                for binding in &animations {
                    binding.validate()?;
                }
                let generation = self.allocate_generation();
                let entry = self
                    .tree
                    .nodes
                    .get_mut(&node)
                    .ok_or(SceneError::NodeNotFound(node))?;
                let before = entry.approx_bytes();
                let old = std::mem::replace(&mut entry.animations, animations);
                let old_generation = std::mem::replace(&mut entry.generation, generation);
                let after = entry.approx_bytes();
                self.undo.push(Undo::Animations {
                    id: node,
                    animations: old,
                    generation: old_generation,
                });
                self.change_bytes(before, after);
                self.bump_revision();
                Ok(())
            }
            SceneDelta::Commit { sequence: _ } => {
                self.bump_revision();
                Ok(())
            }
        }
    }
}

struct AnimAccumulator {
    opacity: Option<f32>,
    tx: f32,
    ty: f32,
    tz: f32,
    sx: f32,
    sy: f32,
    sz: f32,
    rx: f32,
    ry: f32,
    rz: f32,
    has_transform: bool,
}

impl Default for AnimAccumulator {
    fn default() -> Self {
        Self {
            opacity: None,
            tx: 0.0,
            ty: 0.0,
            tz: 0.0,
            sx: 1.0,
            sy: 1.0,
            sz: 1.0,
            rx: 0.0,
            ry: 0.0,
            rz: 0.0,
            has_transform: false,
        }
    }
}

impl AnimAccumulator {
    fn apply(&mut self, property: AnimatableProperty, value: AnimationValue, kind: &mut NodeKind) {
        match (property, value) {
            (AnimatableProperty::Opacity, AnimationValue::Scalar(v)) => {
                self.opacity = Some(v.clamp(0.0, 1.0));
            }
            (AnimatableProperty::TranslationX, AnimationValue::Scalar(v)) => {
                self.tx = v;
                self.has_transform = true;
            }
            (AnimatableProperty::TranslationY, AnimationValue::Scalar(v)) => {
                self.ty = v;
                self.has_transform = true;
            }
            (AnimatableProperty::TranslationZ, AnimationValue::Scalar(v)) => {
                self.tz = v;
                self.has_transform = true;
            }
            (AnimatableProperty::ScaleX, AnimationValue::Scalar(v)) => {
                self.sx = v;
                self.has_transform = true;
            }
            (AnimatableProperty::ScaleY, AnimationValue::Scalar(v)) => {
                self.sy = v;
                self.has_transform = true;
            }
            (AnimatableProperty::ScaleZ, AnimationValue::Scalar(v)) => {
                self.sz = v;
                self.has_transform = true;
            }
            (AnimatableProperty::RotationX, AnimationValue::Scalar(v)) => {
                self.rx = v;
                self.has_transform = true;
            }
            (AnimatableProperty::RotationY, AnimationValue::Scalar(v)) => {
                self.ry = v;
                self.has_transform = true;
            }
            (AnimatableProperty::RotationZ, AnimationValue::Scalar(v)) => {
                self.rz = v;
                self.has_transform = true;
            }
            (AnimatableProperty::BoundsX, AnimationValue::Scalar(v)) => {
                if let Some(bounds) = kind.local_bounds_mut() {
                    bounds.x = v;
                }
            }
            (AnimatableProperty::BoundsY, AnimationValue::Scalar(v)) => {
                if let Some(bounds) = kind.local_bounds_mut() {
                    bounds.y = v;
                }
            }
            (AnimatableProperty::BoundsWidth, AnimationValue::Scalar(v)) => {
                if let Some(bounds) = kind.local_bounds_mut() {
                    bounds.width = v.max(0.0);
                }
            }
            (AnimatableProperty::BoundsHeight, AnimationValue::Scalar(v)) => {
                if let Some(bounds) = kind.local_bounds_mut() {
                    bounds.height = v.max(0.0);
                }
            }
            (AnimatableProperty::FillColor, AnimationValue::Color(c)) => match kind {
                NodeKind::SdfBox { fill, .. } => match fill {
                    BoxFill::Solid(slot) => *slot = c,
                    BoxFill::LinearGradient { from, .. } | BoxFill::RadialGradient { from, .. } => {
                        *from = c
                    }
                },
                NodeKind::GlyphRun { color, .. } => *color = c,
                NodeKind::VectorPath { fill, .. } => match fill {
                    Some(VectorFill::Solid(slot)) => *slot = c,
                    Some(
                        VectorFill::LinearGradient { from, .. }
                        | VectorFill::RadialGradient { from, .. },
                    ) => *from = c,
                    None => *fill = Some(VectorFill::Solid(c)),
                },
                NodeKind::Image { tint, .. } | NodeKind::BackdropBlur { tint, .. } => *tint = c,
                NodeKind::Mesh3D { material, .. } => material.base_color = c,
                _ => {}
            },
            (AnimatableProperty::BorderColor, AnimationValue::Color(c)) => match kind {
                NodeKind::SdfBox { border_color, .. } => *border_color = c,
                NodeKind::VectorPath {
                    stroke: Some(stroke),
                    ..
                } => stroke.color = c,
                _ => {}
            },
            (AnimatableProperty::BorderWidth, AnimationValue::Scalar(v)) => {
                let w = v.max(0.0);
                match kind {
                    NodeKind::SdfBox { border_width, .. } => *border_width = w,
                    NodeKind::VectorPath {
                        stroke: Some(stroke),
                        ..
                    } => stroke.width = w,
                    _ => {}
                }
            }
            (AnimatableProperty::BlurRadius, AnimationValue::Scalar(v)) => {
                let r = v.max(0.0);
                match kind {
                    NodeKind::BackdropBlur { blur_radius, .. } => *blur_radius = r,
                    NodeKind::SdfBox {
                        shadow: Some(shadow),
                        ..
                    } => shadow.blur_radius = r,
                    _ => {}
                }
            }
            (AnimatableProperty::Uniform(idx), AnimationValue::Scalar(v)) => {
                if let NodeKind::MaterialPass { uniforms, .. } = kind {
                    if let Some(slot) = uniforms.get_mut(usize::from(idx)) {
                        *slot = v;
                    }
                }
            }
            _ => {}
        }
    }

    fn build_transform(&self) -> Transform3D {
        if !self.has_transform {
            return Transform3D::IDENTITY;
        }
        let mut t = Transform3D::IDENTITY;
        if self.tx != 0.0 || self.ty != 0.0 || self.tz != 0.0 {
            t = t.then(Transform3D::translation(self.tx, self.ty, self.tz));
        }
        if self.rz != 0.0 {
            t = t.then(Transform3D::rotation_z(self.rz));
        }
        if self.ry != 0.0 {
            t = t.then(Transform3D::rotation_y(self.ry));
        }
        if self.rx != 0.0 {
            t = t.then(Transform3D::rotation_x(self.rx));
        }
        if self.sx != 1.0 || self.sy != 1.0 || self.sz != 1.0 {
            t = t.then(Transform3D::scale(self.sx, self.sy, self.sz));
        }
        t
    }
}

fn compute_node_fingerprint(
    id: NodeId,
    world_transform: Transform3D,
    clip: Option<RectF>,
    effective_opacity: f32,
    kind: &NodeKind,
    surface_effect: Option<&crate::SurfaceEffectPass>,
) -> u64 {
    let mut h = FingerprintHasher::new();
    h.write_u64(id.0);
    h.write_transform(world_transform);
    match clip {
        None => h.write_u8(0),
        Some(rect) => {
            h.write_u8(1);
            h.write_rect(rect);
        }
    }
    h.write_f32(effective_opacity);
    h.write_node_kind(kind);
    match surface_effect {
        None => h.write_u8(0),
        Some(effect) => {
            h.write_u8(1);
            h.write_u64(effect.shader_id.0);
            for u in effect.uniforms {
                h.write_f32(u);
            }
            for m in effect.margin {
                h.write_f32(m);
            }
            h.write_rect(effect.window_bounds);
            h.write_f32(effect.unscaled_size[0]);
            h.write_f32(effect.unscaled_size[1]);
            h.write_u8(u8::from(effect.reads_backdrop));
            h.write_u64(u64::from(effect.quality_cost));
        }
    }
    h.finish()
}

pub fn bind_animation(node: &mut SceneNode, binding: AnimationBinding) {
    node.animations.push(binding);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AnimationCurve, AnimationTrack, ClipShape, ColorRgba, CornerSpec, Keyframe, LiveSource,
        LoopMode, PositionedGlyph, ShownLine, SourceLocation, SpringSpec,
    };

    fn solid_box(id: u64, x: f32, y: f32, w: f32, h: f32, color: ColorRgba) -> SceneNode {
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
                fill: BoxFill::Solid(color),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        )
    }

    fn group(
        id: u64,
        transform: Transform3D,
        clip: Option<ClipShape>,
        children: Vec<NodeId>,
    ) -> SceneNode {
        SceneNode::new(
            NodeId(id),
            NodeKind::Group {
                transform,
                clip,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children,
            },
        )
    }

    #[test]
    fn tree_rejects_cycles_missing_nodes_and_budget_overflows() {
        let budget = SceneBudget {
            max_nodes: 3,
            max_depth: 2,
            ..SceneBudget::default()
        };
        let mut tree = SceneTree::with_budget(SceneId(1), budget);

        assert_eq!(
            tree.set_root(Some(NodeId(99))),
            Err(SceneError::NodeNotFound(NodeId(99)))
        );

        assert_eq!(
            tree.upsert_node(group(1, Transform3D::IDENTITY, None, vec![NodeId(2)])),
            Err(SceneError::NodeNotFound(NodeId(2)))
        );

        tree.upsert_node(group(1, Transform3D::IDENTITY, None, vec![]))
            .unwrap();
        tree.upsert_node(group(2, Transform3D::IDENTITY, None, vec![]))
            .unwrap();
        tree.upsert_node(solid_box(3, 0.0, 0.0, 10.0, 10.0, ColorRgba::WHITE))
            .unwrap();
        assert_eq!(tree.len(), 3);

        assert_eq!(
            tree.upsert_node(solid_box(4, 0.0, 0.0, 10.0, 10.0, ColorRgba::WHITE)),
            Err(SceneError::BudgetExceeded {
                resource: "max_nodes",
                limit: 3,
                actual: 4,
            })
        );

        assert_eq!(
            tree.set_children(NodeId(1), vec![NodeId(1)]),
            Err(SceneError::CycleDetected { node: NodeId(1) })
        );

        tree.set_children(NodeId(1), vec![NodeId(2)]).unwrap();
        assert_eq!(
            tree.set_children(NodeId(2), vec![NodeId(3)]),
            Err(SceneError::BudgetExceeded {
                resource: "max_depth",
                limit: 2,
                actual: 3,
            })
        );

        assert_eq!(
            tree.set_children(NodeId(2), vec![NodeId(1)]),
            Err(SceneError::CycleDetected { node: NodeId(1) })
        );

        assert_eq!(
            tree.set_children(NodeId(3), vec![]),
            Err(SceneError::NotAGroup(NodeId(3)))
        );
    }

    #[test]
    fn hit_test_respects_z_order_transforms_clips_and_visibility() {
        let mut tree = SceneTree::new(SceneId(1));
        let back = solid_box(2, 0.0, 0.0, 100.0, 100.0, ColorRgba::BLACK);
        let front = SceneNode::new(
            NodeId(3),
            NodeKind::SdfBox {
                bounds: RectF {
                    x: 20.0,
                    y: 20.0,
                    width: 60.0,
                    height: 60.0,
                },
                corners: [CornerSpec::Radius(20.0); 4],
                fill: BoxFill::Solid(ColorRgba::WHITE),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        );
        let mut hidden = solid_box(4, 0.0, 0.0, 100.0, 100.0, ColorRgba::WHITE);
        hidden.visible = false;

        tree.upsert_node(back).unwrap();
        tree.upsert_node(front).unwrap();
        tree.upsert_node(hidden).unwrap();

        let root = group(
            1,
            Transform3D::translation(10.0, 20.0, 0.0),
            Some(ClipShape::Rect(RectF {
                x: 0.0,
                y: 0.0,
                width: 90.0,
                height: 90.0,
            })),
            vec![NodeId(2), NodeId(3), NodeId(4)],
        );
        tree.upsert_node(root).unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        // Hidden node 4 never intercepts hits; front node 3 wins in the overlap.
        assert_eq!(tree.hit_test(60.0, 70.0), Some(NodeId(3)));
        // Just inside front's bounding rect top-left (local 21, 21 -> world 31, 41),
        // the radius-20 corner cuts away front so back node 2 is hit instead!
        assert_eq!(tree.hit_test(31.0, 41.0), Some(NodeId(2)));
        // Inside back box (local 95, 50 -> world 105, 70) is outside clip width 90!
        assert_eq!(tree.hit_test(105.0, 70.0), None);
        // Just inside clip (local 85, 50 -> world 95, 70) hits back node 2.
        assert_eq!(tree.hit_test(95.0, 70.0), Some(NodeId(2)));
    }

    #[test]
    fn collects_shown_text_and_control_anchors_with_world_transforms() {
        let mut tree = SceneTree::new(SceneId(2));
        let glyph = SceneNode::new(
            NodeId(10),
            NodeKind::GlyphRun {
                bounds: RectF {
                    x: 5.0,
                    y: 10.0,
                    width: 80.0,
                    height: 16.0,
                },
                origin: [5.0, 22.0],
                color: ColorRgba::WHITE,
                font_id: 1,
                font_size_px: 14.0,
                glyphs: vec![PositionedGlyph {
                    glyph_id: 65,
                    x: 5.0,
                    y: 22.0,
                    advance: 8.0,
                }],
                shown_line: Some(ShownLine {
                    text: "Hello SeedDesk".to_owned(),
                    baseline: 22.0,
                    bounds: RectF {
                        x: 5.0,
                        y: 10.0,
                        width: 80.0,
                        height: 16.0,
                    },
                    language: Some("en".to_owned()),
                }),
            },
        );
        let anchor_node = SceneNode::new(
            NodeId(11),
            NodeKind::ControlAnchorNode {
                control_id: "btn.save".to_owned(),
                role: "push button".to_owned(),
                name: "Save".to_owned(),
                bounds: RectF {
                    x: 10.0,
                    y: 30.0,
                    width: 60.0,
                    height: 24.0,
                },
                source: Some(SourceLocation {
                    file: "src/dialog.rs".to_owned(),
                    line: 42,
                    col: 9,
                }),
            },
        );
        let mut hidden_anchor = SceneNode::new(
            NodeId(12),
            NodeKind::ControlAnchorNode {
                control_id: "btn.hidden".to_owned(),
                role: "push button".to_owned(),
                name: "Hidden".to_owned(),
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 10.0,
                },
                source: None,
            },
        );
        hidden_anchor.visible = false;

        tree.upsert_node(glyph).unwrap();
        tree.upsert_node(anchor_node).unwrap();
        tree.upsert_node(hidden_anchor).unwrap();
        tree.upsert_node(group(
            1,
            Transform3D::translation(100.0, 50.0, 0.0),
            None,
            vec![NodeId(10), NodeId(11), NodeId(12)],
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let texts = tree.collect_shown_text();
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].node, NodeId(10));
        assert_eq!(texts[0].text, "Hello SeedDesk");
        assert_eq!(texts[0].language.as_deref(), Some("en"));

        let anchors = tree.collect_control_anchors();
        assert_eq!(anchors.len(), 1);
        assert_eq!(anchors[0].node, NodeId(11));
        assert_eq!(anchors[0].name, "Save");
        assert_eq!(
            anchors[0].bounds,
            RectF {
                x: 110.0,
                y: 80.0,
                width: 60.0,
                height: 24.0,
            }
        );
    }

    #[test]
    fn idle_scene_evaluates_with_no_active_animations_and_settled_springs_go_idle() {
        let mut tree = SceneTree::new(SceneId(3));
        let mut box_node = solid_box(2, 0.0, 0.0, 50.0, 50.0, ColorRgba::WHITE);
        box_node.animations.push(AnimationBinding {
            property: AnimatableProperty::TranslationX,
            track: AnimationTrack::Spring {
                start_time_ns: 0,
                spec: SpringSpec {
                    from: 0.0,
                    to: 100.0,
                    initial_velocity: 0.0,
                    stiffness: 200.0,
                    damping: 25.0,
                    mass: 1.0,
                    settle_epsilon: 0.01,
                },
                reduce_motion_snap: true,
            },
        });
        tree.upsert_node(box_node).unwrap();
        tree.set_root(Some(NodeId(2))).unwrap();

        let mid = tree.evaluate(&FrameEvalContext {
            present_time_ns: 100_000_000,
            ..FrameEvalContext::default()
        });
        assert!(mid.has_active_animations);
        assert!(mid.nodes[0].world_bounds.x > 0.0 && mid.nodes[0].world_bounds.x < 100.0);

        let settled = tree.evaluate(&FrameEvalContext {
            present_time_ns: 5_000_000_000,
            ..FrameEvalContext::default()
        });
        assert!(!settled.has_active_animations);
        assert_eq!(settled.nodes[0].world_bounds.x, 100.0);

        let reduced = tree.evaluate(&FrameEvalContext {
            present_time_ns: 0,
            reduce_motion: true,
            ..FrameEvalContext::default()
        });
        assert!(!reduced.has_active_animations);
        assert_eq!(reduced.nodes[0].world_bounds.x, 100.0);
        assert_eq!(
            reduced.nodes[0].content_fingerprint,
            settled.nodes[0].content_fingerprint
        );

        let mut animated_color = solid_box(3, 0.0, 0.0, 20.0, 20.0, ColorRgba::BLACK);
        bind_animation(
            &mut animated_color,
            AnimationBinding {
                property: AnimatableProperty::FillColor,
                track: AnimationTrack::Keyframes {
                    start_time_ns: 0,
                    duration_ns: 1_000,
                    loop_mode: LoopMode::Once,
                    keyframes: vec![
                        Keyframe {
                            offset: 0.0,
                            value: AnimationValue::Color(ColorRgba::BLACK),
                            curve: AnimationCurve::Linear,
                        },
                        Keyframe {
                            offset: 1.0,
                            value: AnimationValue::Color(ColorRgba::WHITE),
                            curve: AnimationCurve::Linear,
                        },
                    ],
                    reduce_motion_snap: true,
                },
            },
        );
        bind_animation(
            &mut animated_color,
            AnimationBinding {
                property: AnimatableProperty::BoundsWidth,
                track: AnimationTrack::Live {
                    source: LiveSource::PointerX,
                    scale: 1.0,
                    bias: 0.0,
                    min: Some(10.0),
                    max: Some(200.0),
                },
            },
        );
        tree.upsert_node(animated_color).unwrap();
        tree.set_root(Some(NodeId(3))).unwrap();
        let after = tree.evaluate(&FrameEvalContext {
            present_time_ns: 2_000,
            pointer_pos: [75.0, 0.0],
            ..FrameEvalContext::default()
        });
        assert!(!after.has_active_animations);
        assert_eq!(after.nodes[0].world_bounds.width, 75.0);
        match after.nodes[0].kind {
            NodeKind::SdfBox {
                fill: BoxFill::Solid(color),
                ..
            } => assert_eq!(color, ColorRgba::WHITE),
            ref other => panic!("unexpected kind {other:?}"),
        }
    }

    /// A node a translation moves to the pointer lands under it on a scaled,
    /// moved output: the pointer comes in the output's pixels, while the
    /// translation sits beneath the camera mapping the desktop into them.
    #[test]
    fn a_translation_following_the_pointer_lands_under_it_beneath_a_camera() {
        let mut tree = SceneTree::new(SceneId(9));
        tree.upsert_node(solid_box(3, -1.5, -1.5, 3.0, 3.0, ColorRgba::WHITE))
            .unwrap();
        let mut follower = group(2, Transform3D::IDENTITY, None, vec![NodeId(3)]);
        for (property, source) in [
            (AnimatableProperty::TranslationX, LiveSource::PointerX),
            (AnimatableProperty::TranslationY, LiveSource::PointerY),
        ] {
            bind_animation(
                &mut follower,
                AnimationBinding {
                    property,
                    track: AnimationTrack::Live {
                        source,
                        scale: 1.0,
                        bias: 0.0,
                        min: None,
                        max: None,
                    },
                },
            );
        }
        tree.upsert_node(follower).unwrap();
        // The camera of an output at (1920, 0) drawn at 150 %.
        let camera =
            Transform3D::scale(1.5, 1.5, 1.0).then(Transform3D::translation(-1920.0, 0.0, 0.0));
        tree.upsert_node(group(1, camera, None, vec![NodeId(2)]))
            .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        let evaluated = tree.evaluate(&FrameEvalContext {
            pointer_pos: [600.0, 450.0],
            ..FrameEvalContext::default()
        });
        let [x, y, _] = evaluated.nodes[0]
            .world_transform
            .transform_point(0.0, 0.0, 0.0);
        assert!(
            (x - 600.0).abs() < 1e-3 && (y - 450.0).abs() < 1e-3,
            "the follower is drawn at ({x}, {y})"
        );
    }

    #[test]
    fn apply_batch_is_atomic_on_error_and_remove_node_prunes_orphans() {
        let mut tree = SceneTree::new(SceneId(7));
        let child = solid_box(2, 0.0, 0.0, 10.0, 10.0, ColorRgba::WHITE);
        let root = group(1, Transform3D::IDENTITY, None, vec![NodeId(2)]);
        tree.upsert_node(child).unwrap();
        tree.upsert_node(root).unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        let snapshot = tree.clone();

        let bad_batch = SceneDeltaBatch {
            scene_id: SceneId(7),
            sequence: 1,
            deltas: vec![
                SceneDelta::SetVisible {
                    node: NodeId(2),
                    visible: false,
                },
                SceneDelta::SetRoot(Some(NodeId(999))),
            ],
        };
        assert_eq!(
            tree.apply_batch(bad_batch),
            Err(SceneError::NodeNotFound(NodeId(999)))
        );
        assert_eq!(tree, snapshot);

        assert!(tree.remove_node(NodeId(1)));
        assert!(tree.is_empty());
        assert_eq!(tree.root(), None);
    }

    fn glyph_run(id: u64, glyph_count: usize) -> SceneNode {
        SceneNode::new(
            NodeId(id),
            NodeKind::GlyphRun {
                bounds: RectF::new(0.0, 0.0, 100.0, 20.0),
                origin: [0.0, 16.0],
                color: ColorRgba::WHITE,
                font_id: 1,
                font_size_px: 14.0,
                glyphs: (0..glyph_count)
                    .map(|i| PositionedGlyph {
                        glyph_id: i as u32,
                        x: i as f32,
                        y: 0.0,
                        advance: 1.0,
                    })
                    .collect(),
                shown_line: None,
            },
        )
    }

    fn evaluated_ids(tree: &SceneTree) -> Vec<NodeId> {
        tree.evaluate(&FrameEvalContext::default())
            .nodes
            .iter()
            .map(|node| node.id)
            .collect()
    }

    /// A walk from the root reaches every node at most once. Before, a client
    /// could list one leaf a thousand times in each of a chain of groups and
    /// make one `evaluate` expand millions of nodes on the frame thread.
    #[test]
    fn a_node_has_one_parent_and_a_group_lists_each_child_once() {
        let mut tree = SceneTree::new(SceneId(3));
        tree.upsert_node(solid_box(10, 0.0, 0.0, 4.0, 4.0, ColorRgba::WHITE))
            .unwrap();

        let before = tree.clone();
        assert_eq!(
            tree.upsert_node(group(
                1,
                Transform3D::IDENTITY,
                None,
                vec![NodeId(10); 1000]
            )),
            Err(SceneError::DuplicateChild {
                parent: NodeId(1),
                child: NodeId(10),
            })
        );
        assert_eq!(tree, before);

        for id in [1, 2, 3] {
            tree.upsert_node(group(id, Transform3D::IDENTITY, None, vec![NodeId(10)]))
                .unwrap();
            assert_eq!(tree.parent(NodeId(10)), Some(NodeId(id)));
        }
        assert_eq!(group_children(tree.node(NodeId(1)).unwrap()), &[]);
        assert_eq!(group_children(tree.node(NodeId(2)).unwrap()), &[]);
        assert_eq!(
            tree.set_children(NodeId(1), vec![NodeId(2), NodeId(3), NodeId(2)]),
            Err(SceneError::DuplicateChild {
                parent: NodeId(1),
                child: NodeId(2),
            })
        );
        tree.set_children(NodeId(1), vec![NodeId(2), NodeId(3)])
            .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        assert_eq!(evaluated_ids(&tree), vec![NodeId(10)]);
        assert_eq!(tree.hit_test(1.0, 1.0), Some(NodeId(10)));
    }

    /// The desktop's incremental diff can list a leaf in its new group before
    /// its old group drops it, and remove the old group after the leaf moved
    /// out. Each batch ends in the scene the producer meant.
    #[test]
    fn a_leaf_moving_between_groups_within_one_batch_ends_in_its_new_group() {
        let mut tree = SceneTree::new(SceneId(4));
        tree.apply_batch(SceneDeltaBatch {
            scene_id: SceneId(4),
            sequence: 1,
            deltas: vec![
                SceneDelta::UpsertNode(solid_box(10, 0.0, 0.0, 4.0, 4.0, ColorRgba::WHITE)),
                SceneDelta::UpsertNode(group(6, Transform3D::IDENTITY, None, vec![NodeId(10)])),
                SceneDelta::UpsertNode(group(1, Transform3D::IDENTITY, None, vec![NodeId(6)])),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        })
        .unwrap();

        // Unclipped to clipped: the clip group arrives listing the leaf while
        // the layer still lists it; the layer then lists the clip group.
        tree.apply_batch(SceneDeltaBatch {
            scene_id: SceneId(4),
            sequence: 2,
            deltas: vec![
                SceneDelta::UpsertNode(group(20, Transform3D::IDENTITY, None, vec![NodeId(10)])),
                SceneDelta::SetChildren {
                    parent: NodeId(6),
                    children: vec![NodeId(20)],
                },
            ],
        })
        .unwrap();
        assert_eq!(tree.parent(NodeId(10)), Some(NodeId(20)));
        assert_eq!(evaluated_ids(&tree), vec![NodeId(10)]);

        // Clipped to unclipped: the layer lists the leaf while the clip group
        // still does, then the clip group is removed; the leaf survives it.
        tree.apply_batch(SceneDeltaBatch {
            scene_id: SceneId(4),
            sequence: 3,
            deltas: vec![
                SceneDelta::SetChildren {
                    parent: NodeId(6),
                    children: vec![NodeId(10)],
                },
                SceneDelta::RemoveNode(NodeId(20)),
            ],
        })
        .unwrap();
        assert!(tree.node(NodeId(20)).is_none());
        assert_eq!(tree.parent(NodeId(10)), Some(NodeId(6)));
        assert_eq!(evaluated_ids(&tree), vec![NodeId(10)]);
        assert_eq!(tree.len(), 3);
    }

    #[test]
    fn a_failing_batch_undoes_resets_moves_removals_and_property_changes() {
        let mut tree = SceneTree::new(SceneId(5));
        tree.apply_batch(SceneDeltaBatch {
            scene_id: SceneId(5),
            sequence: 1,
            deltas: vec![
                SceneDelta::UpsertNode(solid_box(10, 0.0, 0.0, 4.0, 4.0, ColorRgba::WHITE)),
                SceneDelta::UpsertNode(solid_box(11, 4.0, 0.0, 4.0, 4.0, ColorRgba::WHITE)),
                SceneDelta::UpsertNode(group(
                    2,
                    Transform3D::IDENTITY,
                    None,
                    vec![NodeId(10), NodeId(11)],
                )),
                SceneDelta::UpsertNode(group(3, Transform3D::IDENTITY, None, vec![])),
                SceneDelta::UpsertNode(group(
                    1,
                    Transform3D::IDENTITY,
                    None,
                    vec![NodeId(2), NodeId(3)],
                )),
                SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        })
        .unwrap();
        let snapshot = tree.clone();

        let failing = |last: SceneDelta| SceneDeltaBatch {
            scene_id: SceneId(5),
            sequence: 2,
            deltas: vec![
                SceneDelta::SetChildren {
                    parent: NodeId(3),
                    children: vec![NodeId(11)],
                },
                SceneDelta::SetVisible {
                    node: NodeId(10),
                    visible: false,
                },
                SceneDelta::SetTransform {
                    node: NodeId(2),
                    transform: Transform3D::translation(5.0, 0.0, 0.0),
                },
                SceneDelta::SetOpacity {
                    node: NodeId(3),
                    opacity: 0.5,
                },
                SceneDelta::RemoveNode(NodeId(2)),
                SceneDelta::UpsertNode(glyph_run(12, 8)),
                SceneDelta::SetChildren {
                    parent: NodeId(1),
                    children: vec![NodeId(12), NodeId(3)],
                },
                SceneDelta::Reset {
                    scene_id: SceneId(5),
                },
                SceneDelta::UpsertNode(solid_box(10, 9.0, 9.0, 1.0, 1.0, ColorRgba::WHITE)),
                last,
            ],
        };
        assert_eq!(
            tree.apply_batch(failing(SceneDelta::SetRoot(Some(NodeId(999))))),
            Err(SceneError::NodeNotFound(NodeId(999)))
        );
        assert_eq!(tree, snapshot);
        assert_eq!(tree.parent(NodeId(11)), Some(NodeId(2)));
        assert_eq!(tree.total_bytes(), snapshot.total_bytes());

        tree.apply_batch(failing(SceneDelta::SetRoot(Some(NodeId(10)))))
            .unwrap();
        assert_eq!(tree.len(), 1);
        assert_eq!(
            tree.total_bytes(),
            tree.node(NodeId(10)).unwrap().approx_bytes()
        );
    }

    #[test]
    fn a_batch_that_leaves_a_subtree_too_deep_is_refused() {
        let budget = SceneBudget {
            max_depth: 3,
            ..SceneBudget::default()
        };
        let mut tree = SceneTree::with_budget(SceneId(6), budget);
        tree.apply_batch(SceneDeltaBatch {
            scene_id: SceneId(6),
            sequence: 1,
            deltas: vec![
                SceneDelta::UpsertNode(group(2, Transform3D::IDENTITY, None, vec![])),
                SceneDelta::UpsertNode(group(1, Transform3D::IDENTITY, None, vec![NodeId(2)])),
                SceneDelta::UpsertNode(group(4, Transform3D::IDENTITY, None, vec![])),
                SceneDelta::UpsertNode(group(3, Transform3D::IDENTITY, None, vec![NodeId(4)])),
            ],
        })
        .unwrap();
        let snapshot = tree.clone();
        assert_eq!(
            tree.apply_batch(SceneDeltaBatch {
                scene_id: SceneId(6),
                sequence: 2,
                deltas: vec![SceneDelta::SetChildren {
                    parent: NodeId(2),
                    children: vec![NodeId(3)],
                }],
            }),
            Err(SceneError::BudgetExceeded {
                resource: "max_depth",
                limit: 3,
                actual: 4,
            })
        );
        assert_eq!(tree, snapshot);
        tree.set_children(NodeId(2), vec![NodeId(4)]).unwrap();
        assert_eq!(tree.parent(NodeId(4)), Some(NodeId(2)));
        assert_eq!(group_children(tree.node(NodeId(3)).unwrap()), &[]);
    }

    #[test]
    fn a_tree_over_its_byte_budget_refuses_growth_but_may_shrink() {
        let one_run = glyph_run(1, 100).approx_bytes();
        let budget = SceneBudget {
            max_total_bytes: one_run * 3,
            ..SceneBudget::default()
        };
        let mut tree = SceneTree::with_budget(SceneId(7), budget);
        for id in 1..=3 {
            tree.upsert_node(glyph_run(id, 100)).unwrap();
        }
        assert_eq!(tree.total_bytes(), one_run * 3);
        let snapshot = tree.clone();
        assert_eq!(
            tree.apply_batch(SceneDeltaBatch {
                scene_id: SceneId(7),
                sequence: 1,
                deltas: vec![SceneDelta::UpsertNode(glyph_run(4, 100))],
            }),
            Err(SceneError::BudgetExceeded {
                resource: "max_total_bytes",
                limit: one_run * 3,
                actual: one_run * 4,
            })
        );
        assert_eq!(tree, snapshot);
        assert!(tree.upsert_node(glyph_run(3, 101)).is_err());
        tree.apply_batch(SceneDeltaBatch {
            scene_id: SceneId(7),
            sequence: 2,
            deltas: vec![
                SceneDelta::UpsertNode(glyph_run(4, 100)),
                SceneDelta::RemoveNode(NodeId(1)),
            ],
        })
        .unwrap();
        assert_eq!(tree.total_bytes(), one_run * 3);
    }

    /// Evaluation records every translucent group with the leaves it holds,
    /// in tree order, with its animated opacity and the opacity its leaves
    /// fold in from it and the groups around it; the leaves keep it folded.
    #[test]
    fn evaluation_records_translucent_groups_with_their_spans_and_opacities() {
        let translucent = |id: u64, opacity: f32, children: Vec<NodeId>| {
            let mut node = group(id, Transform3D::IDENTITY, None, children);
            if let NodeKind::Group { opacity: o, .. } = &mut node.kind {
                *o = opacity;
            }
            node
        };
        let mut tree = SceneTree::new(SceneId(9));
        for id in [1, 2, 3, 4, 6, 7, 8] {
            tree.upsert_node(solid_box(id, 0.0, 0.0, 4.0, 4.0, ColorRgba::WHITE))
                .unwrap();
        }
        tree.upsert_node(SceneNode::new(
            NodeId(5),
            NodeKind::ExternalSurface {
                surface_id: crate::SurfaceId(1),
                buffer_id: 1,
                bounds: RectF::new(0.0, 0.0, 4.0, 4.0),
                source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                opacity: 1.0,
                color_description_id: None,
            },
        ))
        .unwrap();
        let mut fading = translucent(20, 1.0, vec![NodeId(2), NodeId(3)]);
        bind_animation(
            &mut fading,
            AnimationBinding {
                property: AnimatableProperty::Opacity,
                track: AnimationTrack::Keyframes {
                    start_time_ns: 0,
                    duration_ns: 1_000,
                    loop_mode: LoopMode::Once,
                    keyframes: vec![
                        Keyframe {
                            offset: 0.0,
                            value: AnimationValue::Scalar(0.4),
                            curve: AnimationCurve::Linear,
                        },
                        Keyframe {
                            offset: 1.0,
                            value: AnimationValue::Scalar(0.4),
                            curve: AnimationCurve::Linear,
                        },
                    ],
                    reduce_motion_snap: false,
                },
            },
        );
        tree.upsert_node(fading).unwrap();
        tree.upsert_node(translucent(30, 0.5, vec![NodeId(4), NodeId(5)]))
            .unwrap();
        tree.upsert_node(translucent(40, 0.5, vec![NodeId(6)]))
            .unwrap();
        tree.upsert_node(translucent(50, 1.0, vec![NodeId(7), NodeId(8)]))
            .unwrap();
        tree.upsert_node(translucent(
            10,
            0.5,
            vec![NodeId(1), NodeId(20), NodeId(30), NodeId(40), NodeId(50)],
        ))
        .unwrap();
        tree.set_root(Some(NodeId(10))).unwrap();

        let scene = tree.evaluate(&FrameEvalContext {
            present_time_ns: 500,
            ..FrameEvalContext::default()
        });
        let spans: Vec<(u64, usize, usize, f32, f32)> = scene
            .groups
            .iter()
            .map(|g| (g.id.0, g.first, g.end, g.opacity, g.effective_opacity))
            .collect();
        assert_eq!(
            spans,
            vec![
                (10, 0, 8, 0.5, 0.5),
                (20, 1, 3, 0.4, 0.5 * 0.4),
                (30, 3, 5, 0.5, 0.25),
                (40, 5, 6, 0.5, 0.25),
            ]
        );
        assert!((scene.nodes[1].effective_opacity - 0.2).abs() < 1e-6);
        assert!((scene.nodes[6].effective_opacity - 0.5).abs() < 1e-6);
    }

    #[test]
    fn blind_shader_pointer_zeroes_shader_and_3d_pointer_inputs_without_stopping_scene_flair() {
        let mut tree = SceneTree::new(SceneId(1));

        // 1. Built-in pointer-flair box following live pointer position & velocity.
        let mut flair = SceneNode::new(
            NodeId(2),
            NodeKind::SdfBox {
                bounds: RectF::new(-2.0, -2.0, 4.0, 4.0),
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba::WHITE),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        );
        flair.animations.push(AnimationBinding {
            property: AnimatableProperty::TranslationX,
            track: AnimationTrack::Live {
                source: LiveSource::PointerX,
                scale: 1.0,
                bias: 0.0,
                min: None,
                max: None,
            },
        });
        flair.animations.push(AnimationBinding {
            property: AnimatableProperty::TranslationY,
            track: AnimationTrack::Live {
                source: LiveSource::PointerY,
                scale: 1.0,
                bias: 0.0,
                min: None,
                max: None,
            },
        });
        flair.animations.push(AnimationBinding {
            property: AnimatableProperty::ScaleX,
            track: AnimationTrack::Live {
                source: LiveSource::PointerVelocityX,
                scale: 0.01,
                bias: 1.0,
                min: None,
                max: None,
            },
        });

        // 2. MaterialPass binding LiveSource::Pointer* into shader uniforms.
        let mut shader = SceneNode::new(
            NodeId(3),
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 100.0, 100.0),
                shader_id: crate::ShaderId(77),
                uniforms: [0.0; 16],
                inputs: Vec::new(),
                ping_pong_id: None,
                quality_cost: 1,
            },
        );
        shader.animations.push(AnimationBinding {
            property: AnimatableProperty::Uniform(13),
            track: AnimationTrack::Live {
                source: LiveSource::PointerX,
                scale: 1.0,
                bias: 0.0,
                min: None,
                max: None,
            },
        });
        shader.animations.push(AnimationBinding {
            property: AnimatableProperty::Uniform(14),
            track: AnimationTrack::Live {
                source: LiveSource::PointerVelocityY,
                scale: 1.0,
                bias: 0.0,
                min: None,
                max: None,
            },
        });

        // 3. Mesh3D with a PointerBound light.
        let mesh = SceneNode::new(
            NodeId(4),
            NodeKind::Mesh3D {
                bounds: RectF::new(0.0, 0.0, 100.0, 100.0),
                vertices: Vec::new(),
                indices: Vec::new(),
                material: crate::MaterialRef::default(),
                lights: vec![LightSource::PointerBound {
                    z_height: 40.0,
                    color: ColorRgba::WHITE,
                    intensity: 1.0,
                    radius: 120.0,
                }],
            },
        );

        let root = SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children: vec![NodeId(2), NodeId(3), NodeId(4)],
            },
        );
        tree.upsert_node(flair).unwrap();
        tree.upsert_node(shader).unwrap();
        tree.upsert_node(mesh).unwrap();
        tree.upsert_node(root).unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let blinded = tree.evaluate(&FrameEvalContext {
            pointer_pos: [60.0, 80.0],
            pointer_vel: [50.0, 25.0],
            blind_shader_pointer: true,
            ..FrameEvalContext::default()
        });
        // Built-in flair still tracks the live pointer.
        let flair_node = blinded.nodes.iter().find(|n| n.id == NodeId(2)).unwrap();
        assert!((flair_node.world_bounds.center()[0] - 60.0).abs() < 1e-4);
        assert!((flair_node.world_bounds.center()[1] - 80.0).abs() < 1e-4);
        assert!((flair_node.world_bounds.width - 6.0).abs() < 1e-4);

        // Shader uniforms and 3D PointerBound light stay blinded at (0, 0).
        let shader_node = blinded.nodes.iter().find(|n| n.id == NodeId(3)).unwrap();
        let NodeKind::MaterialPass { uniforms, .. } = &shader_node.kind else {
            panic!("expected MaterialPass");
        };
        assert_eq!(uniforms[13], 0.0);
        assert_eq!(uniforms[14], 0.0);

        let mesh_node = blinded.nodes.iter().find(|n| n.id == NodeId(4)).unwrap();
        let NodeKind::Mesh3D { lights, .. } = &mesh_node.kind else {
            panic!("expected Mesh3D");
        };
        assert_eq!(
            lights[0],
            LightSource::Point {
                position: [0.0, 0.0, 40.0],
                color: ColorRgba::WHITE,
                intensity: 1.0,
                radius: 120.0,
            }
        );

        // When unblinded, shader uniforms and 3D light see the live pointer.
        let live = tree.evaluate(&FrameEvalContext {
            pointer_pos: [60.0, 80.0],
            pointer_vel: [50.0, 25.0],
            blind_shader_pointer: false,
            ..FrameEvalContext::default()
        });
        let NodeKind::MaterialPass { uniforms, .. } =
            &live.nodes.iter().find(|n| n.id == NodeId(3)).unwrap().kind
        else {
            panic!("expected MaterialPass");
        };
        assert_eq!(uniforms[13], 60.0);
        assert_eq!(uniforms[14], 25.0);
        let NodeKind::Mesh3D { lights, .. } =
            &live.nodes.iter().find(|n| n.id == NodeId(4)).unwrap().kind
        else {
            panic!("expected Mesh3D");
        };
        assert_eq!(
            lights[0],
            LightSource::Point {
                position: [60.0, 80.0, 40.0],
                color: ColorRgba::WHITE,
                intensity: 1.0,
                radius: 120.0,
            }
        );
    }
}

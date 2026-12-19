//! Translucent isolated groups render leaves to an offscreen layer and composite once so
//! overlapping leaves don't bleed through. Leaves divide out the enclosing layer's folded opacity
//! and layers divide out their parent layer's, matching Tier 0 so each group's opacity applies
//! once.

use seeddesk_scene::{
    visual_bounds, EvaluatedGroup, EvaluatedNode, EvaluatedScene, NodeKind, RectF,
    OPAQUE_GROUP_OPACITY,
};

/// BackdropBlur/MaterialPass need underlying backdrop, and client windows (including Deform
/// stand-ins) must composite directly.
pub(crate) fn isolates(group: &EvaluatedGroup, nodes: &[EvaluatedNode]) -> bool {
    let Some(leaves) = nodes.get(group.first..group.end) else {
        return false;
    };
    group.opacity > 0.0
        && group.opacity < OPAQUE_GROUP_OPACITY
        && group.effective_opacity > 0.0
        && leaves
            .iter()
            .filter(|leaf| !matches!(leaf.kind, NodeKind::ControlAnchorNode { .. }))
            .count()
            > 1
        && !leaves.iter().any(|leaf| {
            matches!(
                leaf.kind,
                NodeKind::BackdropBlur { .. }
                    | NodeKind::MaterialPass { .. }
                    | NodeKind::WaveField { .. }
                    | NodeKind::Optics { .. }
                    | NodeKind::ContourChart { .. }
                    | NodeKind::MagneticField { .. }
                    | NodeKind::ExternalSurface { .. }
            ) || crate::effects::builtin_of(&leaf.kind).is_some()
        })
}

/// `opacity` within layers whose folded opacity is `divisor`: Tier 0's
/// `draw_evaluated_node` arithmetic, which every tier shares.
pub(crate) fn within(opacity: f32, divisor: f32) -> f32 {
    if divisor > 0.0 && divisor < 1.0 {
        (opacity / divisor).clamp(0.0, 1.0)
    } else {
        opacity.clamp(0.0, 1.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GroupLayer {
    /// The group's leaves are `nodes[first..end]`.
    pub first: usize,
    pub end: usize,
    /// The opacity the layer composites at onto the layer around it, or
    /// the frame's target.
    pub opacity: f32,
    /// The group's folded opacity, which its leaves are drawn divided by.
    pub effective_opacity: f32,
    /// The whole pixels `[x0, y0, x1, y1]` the layer covers: its leaves'
    /// visual bounds on the viewport, the rectangle Tier 0 allocates for it.
    pub rect: [u32; 4],
    /// Whether a mesh is drawn into it, which needs a depth attachment.
    pub has_mesh: bool,
}

/// The layers of one frame, in tree order.
pub(crate) struct GroupLayers {
    layers: Vec<GroupLayer>,
}

impl GroupLayers {
    pub(crate) fn new(scene: &EvaluatedScene, viewport: [u32; 2]) -> Self {
        let mut layers = Vec::new();
        // The layers enclosing the group in hand: their ends and folded
        // opacities, innermost last.
        let mut around: Vec<(usize, f32)> = Vec::new();
        for group in &scene.groups {
            if !isolates(group, &scene.nodes) {
                continue;
            }
            let Some(rect) = layer_rect(scene, group.first, group.end, viewport) else {
                continue;
            };
            while around.last().is_some_and(|&(end, _)| end <= group.first) {
                around.pop();
            }
            let enclosing = around.last().map_or(1.0, |&(_, effective)| effective);
            layers.push(GroupLayer {
                first: group.first,
                end: group.end,
                opacity: within(group.effective_opacity, enclosing),
                effective_opacity: group.effective_opacity,
                rect,
                has_mesh: scene.nodes[group.first..group.end]
                    .iter()
                    .any(|leaf| matches!(leaf.kind, NodeKind::Mesh3D { .. })),
            });
            around.push((group.end, group.effective_opacity));
        }
        Self { layers }
    }

    pub(crate) fn walk(&self) -> LayerWalk<'_> {
        LayerWalk {
            layers: &self.layers,
            next: 0,
            open: Vec::new(),
        }
    }
}

/// The whole pixels the leaves `nodes[first..end]` cover on the viewport,
/// as Tier 0's `subtree_world_bounds` measures them.
fn layer_rect(
    scene: &EvaluatedScene,
    first: usize,
    end: usize,
    viewport: [u32; 2],
) -> Option<[u32; 4]> {
    let [width, height] = viewport;
    let on_screen = RectF::new(0.0, 0.0, width as f32, height as f32);
    let union = scene
        .nodes
        .get(first..end)?
        .iter()
        .filter_map(|leaf| visual_bounds(leaf, on_screen))
        .fold(RectF::EMPTY, RectF::union);
    if union.is_empty() {
        return None;
    }
    let x0 = union.x.floor().clamp(0.0, width as f32) as u32;
    let y0 = union.y.floor().clamp(0.0, height as f32) as u32;
    let x1 = union.right().ceil().clamp(0.0, width as f32) as u32;
    let y1 = union.bottom().ceil().clamp(0.0, height as f32) as u32;
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LayerStep {
    /// Start drawing into a new layer, transparent over its `rect`.
    Open(GroupLayer),
    /// Composite the innermost open layer at its `opacity` onto what it was
    /// opened over.
    Close(GroupLayer),
}

pub(crate) struct LayerWalk<'l> {
    layers: &'l [GroupLayer],
    next: usize,
    open: Vec<GroupLayer>,
}

impl LayerWalk<'_> {
    /// The steps to take before drawing node `index`: the layers ending
    /// there close, innermost first, then the layers starting there open,
    /// outermost first. Call it for every node index in order.
    pub(crate) fn before(&mut self, index: usize) -> Vec<LayerStep> {
        let mut steps = Vec::new();
        while let Some(&layer) = self.open.last() {
            if layer.end > index {
                break;
            }
            self.open.pop();
            steps.push(LayerStep::Close(layer));
        }
        while let Some(&layer) = self.layers.get(self.next) {
            if layer.first != index {
                break;
            }
            self.next += 1;
            self.open.push(layer);
            steps.push(LayerStep::Open(layer));
        }
        steps
    }

    pub(crate) fn leaf_opacity(&self, effective_opacity: f32) -> f32 {
        within(
            effective_opacity,
            self.open
                .last()
                .map_or(1.0, |layer| layer.effective_opacity),
        )
    }

    pub(crate) fn finish(&mut self) -> Vec<LayerStep> {
        self.open.drain(..).rev().map(LayerStep::Close).collect()
    }
}

#[cfg(test)]
mod tests {
    use seeddesk_scene::{
        ColorRgba, CornerSpec, FrameEvalContext, NodeId, NodeKind, SceneId, SceneNode, SceneTree,
        SurfaceId, TileCacheHint, Transform3D,
    };

    use super::*;
    use crate::test_support::{external_surface_node, solid_box};

    fn square(id: u64, at: f32) -> SceneNode {
        solid_box(id, RectF::new(at, at, 4.0, 4.0), ColorRgba::WHITE.0)
    }

    fn surface(id: u64) -> SceneNode {
        external_surface_node(
            id,
            SurfaceId(1),
            RectF::new(12.0, 12.0, 4.0, 4.0),
            RectF::new(0.0, 0.0, 0.0, 0.0),
            1.0,
        )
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

    fn walk_all(
        scene: &EvaluatedScene,
        layers: &GroupLayers,
    ) -> (Vec<(usize, LayerStep)>, Vec<f32>) {
        let mut walk = layers.walk();
        let mut steps = Vec::new();
        let mut drawn = Vec::new();
        for (index, node) in scene.nodes.iter().enumerate() {
            steps.extend(walk.before(index).into_iter().map(|step| (index, step)));
            drawn.push(walk.leaf_opacity(node.effective_opacity));
        }
        let end = scene.nodes.len();
        steps.extend(walk.finish().into_iter().map(|step| (end, step)));
        (steps, drawn)
    }

    #[test]
    fn nested_layers_open_and_close_around_their_leaves_and_fade_once_each() {
        let mut tree = SceneTree::new(SceneId(1));
        for (id, at) in [(1, 0.0), (2, 2.0), (3, 4.0), (4, 30.0)] {
            tree.upsert_node(square(id, at)).unwrap();
        }
        tree.upsert_node(group(20, 0.5, vec![NodeId(2), NodeId(3)]))
            .unwrap();
        tree.upsert_node(group(10, 0.8, vec![NodeId(1), NodeId(20)]))
            .unwrap();
        tree.upsert_node(group(30, 1.0, vec![NodeId(10), NodeId(4)]))
            .unwrap();
        tree.set_root(Some(NodeId(30))).unwrap();
        let scene = tree.evaluate(&FrameEvalContext::default());
        let layers = GroupLayers::new(&scene, [16, 16]);
        let (steps, drawn) = walk_all(&scene, &layers);
        assert_eq!(drawn, vec![1.0, 1.0, 1.0, 1.0]);
        let outer = GroupLayer {
            first: 0,
            end: 3,
            opacity: 0.8,
            effective_opacity: 0.8,
            rect: [0, 0, 8, 8],
            has_mesh: false,
        };
        let inner = GroupLayer {
            first: 1,
            end: 3,
            opacity: within(0.8 * 0.5, 0.8),
            effective_opacity: 0.8 * 0.5,
            rect: [2, 2, 8, 8],
            has_mesh: false,
        };
        assert!((inner.opacity - 0.5).abs() < 1e-6);
        assert_eq!(
            steps,
            vec![
                (0, LayerStep::Open(outer)),
                (1, LayerStep::Open(inner)),
                (3, LayerStep::Close(inner)),
                (3, LayerStep::Close(outer)),
            ]
        );
    }

    /// Guards against double-applying an enclosing non-isolated group's opacity (e.g. one holding a
    /// client surface): the inner layer must composite at both opacities while leaves inside carry
    /// neither.
    #[test]
    fn a_layer_under_a_translucent_group_drawn_straight_fades_at_both_opacities() {
        let mut tree = SceneTree::new(SceneId(2));
        tree.upsert_node(square(1, 0.0)).unwrap();
        tree.upsert_node(square(2, 2.0)).unwrap();
        tree.upsert_node(surface(3)).unwrap();
        tree.upsert_node(group(20, 0.5, vec![NodeId(1), NodeId(2)]))
            .unwrap();
        tree.upsert_node(group(10, 0.5, vec![NodeId(20), NodeId(3)]))
            .unwrap();
        tree.set_root(Some(NodeId(10))).unwrap();
        let scene = tree.evaluate(&FrameEvalContext::default());
        assert!(!isolates(&scene.groups[0], &scene.nodes));
        assert!(isolates(&scene.groups[1], &scene.nodes));

        let layers = GroupLayers::new(&scene, [16, 16]);
        let (steps, drawn) = walk_all(&scene, &layers);
        let layer = GroupLayer {
            first: 0,
            end: 2,
            opacity: 0.25,
            effective_opacity: 0.25,
            rect: [0, 0, 6, 6],
            has_mesh: false,
        };
        assert_eq!(
            steps,
            vec![(0, LayerStep::Open(layer)), (2, LayerStep::Close(layer))]
        );
        // Inside the layer at full opacity; the surface beside it carries
        // the outer group's half.
        assert_eq!(drawn, vec![1.0, 1.0, 0.5]);
    }

    #[test]
    fn a_scene_without_isolated_groups_opens_no_layer() {
        let mut tree = SceneTree::new(SceneId(3));
        tree.upsert_node(square(1, 0.0)).unwrap();
        tree.upsert_node(group(10, 0.5, vec![NodeId(1)])).unwrap();
        tree.set_root(Some(NodeId(10))).unwrap();
        let scene = tree.evaluate(&FrameEvalContext::default());
        let layers = GroupLayers::new(&scene, [16, 16]);
        let (steps, drawn) = walk_all(&scene, &layers);
        assert_eq!(steps, Vec::new());
        assert_eq!(drawn, vec![0.5]);
    }

    /// A group of `leaf` beside a box, at half opacity, inside a group at
    /// `outer` opacity: whether the inner group draws as one layer.
    fn isolates_beside_a_box(leaf: NodeKind, outer: f32) -> bool {
        let mut tree = SceneTree::new(SceneId(4));
        tree.upsert_node(square(1, 0.0)).unwrap();
        tree.upsert_node(SceneNode::new(NodeId(2), leaf)).unwrap();
        tree.upsert_node(group(20, 0.5, vec![NodeId(1), NodeId(2)]))
            .unwrap();
        tree.upsert_node(group(10, outer, vec![NodeId(20)]))
            .unwrap();
        tree.set_root(Some(NodeId(10))).unwrap();
        let scene = tree.evaluate(&FrameEvalContext::default());
        let inner = scene
            .groups
            .iter()
            .find(|g| g.id == NodeId(20))
            .expect("the inner group is translucent");
        isolates(inner, &scene.nodes)
    }

    fn mesh(shader_id: Option<seeddesk_scene::ShaderId>) -> NodeKind {
        let vertex = |x: f32, y: f32| seeddesk_scene::Vertex3D {
            pos: [x, y, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
        };
        NodeKind::Mesh3D {
            bounds: RectF::new(0.0, 0.0, 4.0, 4.0),
            vertices: vec![vertex(0.0, 0.0), vertex(4.0, 0.0), vertex(0.0, 4.0)],
            indices: vec![0, 1, 2],
            material: seeddesk_scene::MaterialRef {
                shader_id,
                albedo_texture: Some(seeddesk_scene::ResourceId(1)),
                ..seeddesk_scene::MaterialRef::default()
            },
            lights: Vec::new(),
        }
    }

    /// Only self-contained drawable groups isolate: backdrop blur, material pass, client surface,
    /// Deform-bent window, invisible outer group, or a non-drawing control anchor forces straight
    /// drawing, whereas a plain mesh isolates.
    #[test]
    fn groups_reading_the_backdrop_or_showing_a_window_are_drawn_straight() {
        let blur = NodeKind::BackdropBlur {
            bounds: RectF::new(0.0, 0.0, 4.0, 4.0),
            corners: [CornerSpec::Square; 4],
            blur_radius: 2.0,
            tint: ColorRgba::TRANSPARENT,
        };
        let pass = NodeKind::MaterialPass {
            bounds: RectF::new(0.0, 0.0, 4.0, 4.0),
            shader_id: seeddesk_scene::ShaderId(0x5eed_0009),
            uniforms: [0.0; 16],
            inputs: Vec::new(),
            ping_pong_id: None,
            quality_cost: 1,
        };
        let anchor = NodeKind::ControlAnchorNode {
            control_id: "button".into(),
            role: "push button".into(),
            name: "OK".into(),
            bounds: RectF::new(0.0, 0.0, 4.0, 4.0),
            source: None,
        };
        let bent = mesh(Some(crate::effects::BuiltinEffect::Deform.shader_id()));
        assert!(crate::effects::builtin_of(&bent).is_some());

        assert!(!isolates_beside_a_box(blur, 1.0), "a backdrop blur");
        assert!(!isolates_beside_a_box(pass, 1.0), "a material pass");
        assert!(
            !isolates_beside_a_box(surface(2).kind, 1.0),
            "a client surface"
        );
        assert!(!isolates_beside_a_box(bent, 1.0), "a bent window");
        assert!(!isolates_beside_a_box(anchor, 1.0), "a control anchor");
        assert!(isolates_beside_a_box(mesh(None), 1.0), "a plain mesh");
        assert!(isolates_beside_a_box(square(2, 2.0).kind, 1.0), "two boxes");
        assert!(
            !isolates_beside_a_box(square(2, 2.0).kind, 0.0),
            "inside an invisible group"
        );
    }
}

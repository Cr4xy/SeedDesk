//! Hard anti-UI-spoofing, exclusive-plane isolation, and unbreakable
//! accessibility sanitization for sandboxed Theme Bundles 2.0 decorations.

use std::collections::{HashMap, HashSet};

use seeddesk_scene::{NodeId, NodeKind, RectF, SceneBudget, SceneTree, Transform3D};

use crate::sandbox::host_api::{
    DecorationLayer, EmittedDecoration, MAX_SANDBOX_MATERIAL_PASSES, SANDBOX_FRAME_FILL_OUTPUTS,
    SANDBOX_NODE_ID_BASE,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SandboxPlanePolicy {
    #[default]
    Normal,
    /// Broker `ScenePlane::Exclusive` (lock screen, credentials, security prompts).
    /// Theme WebAssembly never runs and produces zero nodes under this policy.
    ExclusiveLock,
}

/// Semantic class of a host-owned protected region that theme overlays may never cover.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProtectedZoneKind {
    HostText,
    /// A live client surface: an application's window or popup, and so the
    /// Mutator with its approval cards and every application dialog.
    ClientWindow,
    ControlHitArea,
    SystemOverlay,
    /// A dialog the desktop shows itself, such as a confirmation or notice:
    /// an anchor of role [`seeddesk_scene::DIALOG_CONTROL_ROLE`] in the
    /// desktop's own tree.
    HostDialog,
    /// An administrator or credential prompt's curtain: an anchor of role
    /// [`seeddesk_scene::AUTHENTICATION_CONTROL_ROLE`] in the desktop's own
    /// tree. Suppresses every theme regardless of origin, alongside the
    /// exclusive plane.
    HostAuthentication,
    /// A window showing one of SeedDesk's own cards that asks the person
    /// something: a Mutator approval or question card, as the compositor
    /// learned from the Mutator itself.
    HostCard,
    /// The On-screen Keyboard: an anchor of role
    /// [`seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE`].
    HostKeyboard,
}

/// One host-owned protected rectangle in logical viewport coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostProtectedZone {
    pub kind: ProtectedZoneKind,
    pub bounds: RectF,
}

impl HostProtectedZone {
    fn is_authentication(&self) -> bool {
        self.kind == ProtectedZoneKind::HostAuthentication
            && self.bounds.is_valid()
            && !self.bounds.is_empty()
    }

    fn is_private_input(&self) -> bool {
        matches!(
            self.kind,
            ProtectedZoneKind::HostDialog
                | ProtectedZoneKind::HostAuthentication
                | ProtectedZoneKind::HostCard
                | ProtectedZoneKind::HostKeyboard
        ) && self.bounds.is_valid()
            && !self.bounds.is_empty()
    }
}

#[derive(Clone, Debug, Default)]
pub struct HostProtectedZones {
    pub zones: Vec<HostProtectedZone>,
}

impl HostProtectedZones {
    pub fn push(&mut self, kind: ProtectedZoneKind, bounds: RectF) {
        self.zones.push(HostProtectedZone { kind, bounds });
    }

    /// Live surfaces are spliced in after tree build, so the renderer adds their zones separately.
    pub fn from_scene_tree(tree: &SceneTree) -> Self {
        let mut out = Self::default();
        if let Some(root) = tree.root() {
            let mut visited = HashSet::new();
            out.walk_node(tree, root, Transform3D::IDENTITY, &mut visited);
        } else {
            for node in tree.nodes().values() {
                if !node.visible {
                    continue;
                }
                out.collect_node_zones(node, Transform3D::IDENTITY);
            }
        }
        out
    }

    fn walk_node(
        &mut self,
        tree: &SceneTree,
        id: NodeId,
        parent_transform: Transform3D,
        visited: &mut HashSet<NodeId>,
    ) {
        if !visited.insert(id) {
            return;
        }
        let Some(node) = tree.node(id) else {
            return;
        };
        if !node.visible {
            return;
        }
        let node_transform = match &node.kind {
            NodeKind::Group { transform, .. } => parent_transform.then(*transform),
            _ => parent_transform,
        };
        self.collect_node_zones(node, node_transform);
        if let NodeKind::Group { children, .. } = &node.kind {
            for &child in children {
                self.walk_node(tree, child, node_transform, visited);
            }
        }
    }

    fn collect_node_zones(
        &mut self,
        node: &seeddesk_scene::SceneNode,
        world_transform: Transform3D,
    ) {
        match &node.kind {
            NodeKind::GlyphRun {
                bounds, shown_line, ..
            } => {
                let effective = match shown_line {
                    Some(line) if line.bounds.is_valid() && !line.bounds.is_empty() => {
                        bounds.union(line.bounds)
                    }
                    _ => *bounds,
                };
                let world = world_transform.transform_rect_aabb(effective);
                if world.is_valid() && !world.is_empty() {
                    self.push(ProtectedZoneKind::HostText, world);
                }
            }
            NodeKind::ControlAnchorNode { bounds, role, .. } => {
                let world = world_transform.transform_rect_aabb(*bounds);
                if world.is_valid() && !world.is_empty() {
                    let kind = match role.as_str() {
                        seeddesk_scene::DIALOG_CONTROL_ROLE => ProtectedZoneKind::HostDialog,
                        seeddesk_scene::AUTHENTICATION_CONTROL_ROLE => {
                            ProtectedZoneKind::HostAuthentication
                        }
                        seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE => {
                            ProtectedZoneKind::HostKeyboard
                        }
                        _ => ProtectedZoneKind::ControlHitArea,
                    };
                    self.push(kind, world);
                }
            }
            NodeKind::ExternalSurface { bounds, .. } => {
                let world = world_transform.transform_rect_aabb(*bounds);
                if world.is_valid() && !world.is_empty() {
                    self.push(ProtectedZoneKind::ClientWindow, world);
                }
            }
            _ => {}
        }
        if let Some(anchor) = &node.control_anchor {
            if !matches!(node.kind, NodeKind::ControlAnchorNode { .. }) {
                let world = world_transform.transform_rect_aabb(anchor.bounds);
                if world.is_valid() && !world.is_empty() {
                    self.push(ProtectedZoneKind::ControlHitArea, world);
                }
            }
        }
    }

    /// A desktop without a module only needs its private input marks. Most
    /// trees have none. Only do the full visibility and transform walk when
    /// a mark exists, including marks retained under a hidden group.
    pub fn private_input_from_scene_tree(tree: &SceneTree) -> Self {
        if !tree.nodes().values().any(|node| {
            matches!(
                &node.kind,
                NodeKind::ControlAnchorNode { role, .. } if matches!(
                    role.as_str(),
                    seeddesk_scene::DIALOG_CONTROL_ROLE
                        | seeddesk_scene::AUTHENTICATION_CONTROL_ROLE
                        | seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE
                )
            )
        }) {
            return Self::default();
        }
        let mut zones = Self::from_scene_tree(tree);
        zones.zones.retain(HostProtectedZone::is_private_input);
        zones
    }

    /// An output showing an administrator or credential prompt cannot carry
    /// any theme's effects, regardless of theme origin.
    pub fn shows_authentication_surface(&self, output: RectF) -> bool {
        self.zones
            .iter()
            .any(|zone| zone.is_authentication() && zone.bounds.intersect(output).is_some())
    }

    /// Whether any display shows an administrator or credential prompt.
    pub fn shows_authentication(&self) -> bool {
        self.zones.iter().any(HostProtectedZone::is_authentication)
    }

    /// An output showing private input cannot carry repository theme effects.
    pub fn shows_protected_surface(&self, output: RectF) -> bool {
        self.zones
            .iter()
            .any(|zone| zone.is_private_input() && zone.bounds.intersect(output).is_some())
    }

    /// The pointer can reveal a choice on another display, too.
    pub fn shows_private_input(&self) -> bool {
        self.zones.iter().any(HostProtectedZone::is_private_input)
    }

    pub fn intersects(&self, rect: RectF) -> bool {
        if !rect.is_valid() || rect.is_empty() {
            return false;
        }
        self.zones.iter().any(|zone| {
            zone.bounds.is_valid()
                && !zone.bounds.is_empty()
                && rect.intersect(zone.bounds).is_some()
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SanitizeStats {
    pub kept: usize,
    pub stripped_spoof_overlap: usize,
    pub stripped_forbidden_kind: usize,
    pub stripped_disallowed_layer: usize,
    /// Decorations lying wholly outside the output.
    pub stripped_offscreen: usize,
    /// Decorations past the frame's material-pass or fill budget.
    pub stripped_over_budget: usize,
    pub suppressed_by_accessibility: usize,
    pub suppressed_by_exclusive_plane: bool,
}

impl SanitizeStats {
    /// Adds what a later pass over the decorations this pass kept stripped,
    /// leaving that pass's count of what it kept.
    pub fn absorb(&mut self, later: Self) {
        self.kept = later.kept;
        self.stripped_spoof_overlap += later.stripped_spoof_overlap;
        self.stripped_forbidden_kind += later.stripped_forbidden_kind;
        self.stripped_disallowed_layer += later.stripped_disallowed_layer;
        self.stripped_offscreen += later.stripped_offscreen;
        self.stripped_over_budget += later.stripped_over_budget;
        self.suppressed_by_accessibility += later.suppressed_by_accessibility;
        self.suppressed_by_exclusive_plane |= later.suppressed_by_exclusive_plane;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropReason {
    ForbiddenKind,
    DisallowedLayer,
    Accessibility,
    SpoofOverlap,
    Offscreen,
    OverBudget,
}

/// Enforces anti-spoofing, kind/ID/layer/accessibility/exclusive-plane invariants and output bounds
/// (viewport_size px): every layer's decorations must lie on the output, at most
/// MAX_SANDBOX_MATERIAL_PASSES draw, and cost-weighted area <= SANDBOX_FRAME_FILL_OUTPUTS outputs
/// (excess dropped in emission order).
pub fn sanitize_decorations(
    emitted: Vec<EmittedDecoration>,
    allowed_layers: &[DecorationLayer],
    protected: &HostProtectedZones,
    accessibility: crate::AccessibilityOverrides,
    plane: SandboxPlanePolicy,
    viewport_size: [f32; 2],
) -> (Vec<EmittedDecoration>, SanitizeStats) {
    let mut stats = SanitizeStats::default();

    if plane == SandboxPlanePolicy::ExclusiveLock {
        stats.suppressed_by_exclusive_plane = true;
        return (Vec::new(), stats);
    }

    if accessibility.high_contrast {
        stats.suppressed_by_accessibility = emitted.len();
        return (Vec::new(), stats);
    }

    if emitted.is_empty() {
        return (Vec::new(), stats);
    }

    let budget = SceneBudget::default();
    let world_transforms = compute_world_transforms(&emitted);
    let output = RectF::new(
        0.0,
        0.0,
        finite_extent(viewport_size[0]),
        finite_extent(viewport_size[1]),
    );
    let fill_budget =
        (f64::from(output.width) * f64::from(output.height)) * SANDBOX_FRAME_FILL_OUTPUTS as f64;
    let mut fill_used = 0.0f64;
    let mut material_passes = 0usize;

    // Record original group children so we can prune foreground/chrome groups
    // whose children were all stripped.
    let mut original_group_children: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
    for dec in &emitted {
        if let NodeKind::Group { children, .. } = &dec.node.kind {
            original_group_children.insert(dec.node.id, children.clone());
        }
    }
    for dec in &emitted {
        if let Some(pid) = dec.parent_id {
            if let Some(list) = original_group_children.get_mut(&pid) {
                if !list.contains(&dec.node.id) {
                    list.push(dec.node.id);
                }
            }
        }
    }

    let mut dropped: HashMap<NodeId, DropReason> = HashMap::new();
    let mut candidates: Vec<EmittedDecoration> = Vec::with_capacity(emitted.len());

    for dec in emitted {
        let id = dec.node.id;

        if !is_allowed_sandbox_node(&dec.node, &budget) {
            stats.stripped_forbidden_kind += 1;
            dropped.insert(id, DropReason::ForbiddenKind);
            continue;
        }

        if !allowed_layers.contains(&dec.layer) {
            stats.stripped_disallowed_layer += 1;
            dropped.insert(id, DropReason::DisallowedLayer);
            continue;
        }

        if accessibility.screen_effects_off
            && (matches!(dec.node.kind, NodeKind::MaterialPass { .. })
                || dec.layer == DecorationLayer::AmbientForeground)
        {
            stats.suppressed_by_accessibility += 1;
            dropped.insert(id, DropReason::Accessibility);
            continue;
        }
        if accessibility.reduce_motion
            && (dec.layer == DecorationLayer::AmbientForeground
                || matches!(dec.node.kind, NodeKind::MaterialPass { .. }))
        {
            stats.suppressed_by_accessibility += 1;
            dropped.insert(id, DropReason::Accessibility);
            continue;
        }

        let world_xform = world_transforms
            .get(&id)
            .copied()
            .unwrap_or(Transform3D::IDENTITY);
        if let Some(local_bounds) = dec.node.kind.local_bounds() {
            let world_bounds = world_xform.transform_rect_aabb(local_bounds);
            if !world_bounds.is_valid() {
                stats.stripped_forbidden_kind += 1;
                dropped.insert(id, DropReason::ForbiddenKind);
                continue;
            }
            let Some(on_screen) = world_bounds.intersect(output) else {
                stats.stripped_offscreen += 1;
                dropped.insert(id, DropReason::Offscreen);
                continue;
            };

            // 5. Anti-UI-spoofing overlap check for foreground & chrome
            // layers. Background decorations stay strictly behind host
            // surfaces and are never elevated above host UI.
            if matches!(
                dec.layer,
                DecorationLayer::AmbientForeground | DecorationLayer::WindowChromeDecoration
            ) && protected.intersects(world_bounds)
            {
                stats.stripped_spoof_overlap += 1;
                dropped.insert(id, DropReason::SpoofOverlap);
                continue;
            }

            let weight = match dec.node.kind {
                NodeKind::MaterialPass { quality_cost, .. } => {
                    if material_passes >= MAX_SANDBOX_MATERIAL_PASSES {
                        stats.stripped_over_budget += 1;
                        dropped.insert(id, DropReason::OverBudget);
                        continue;
                    }
                    f64::from(quality_cost.max(1))
                }
                _ => 1.0,
            };
            let fill = f64::from(on_screen.width) * f64::from(on_screen.height) * weight;
            if fill_used + fill > fill_budget {
                stats.stripped_over_budget += 1;
                dropped.insert(id, DropReason::OverBudget);
                continue;
            }
            fill_used += fill;
            if matches!(dec.node.kind, NodeKind::MaterialPass { .. }) {
                material_passes += 1;
            }
        } else if let NodeKind::Group { clip, opacity, .. } = &dec.node.kind {
            if !opacity.is_finite() || !(0.0..=1.0).contains(opacity) {
                stats.stripped_forbidden_kind += 1;
                dropped.insert(id, DropReason::ForbiddenKind);
                continue;
            }
            if let Some(clip_shape) = clip {
                let clip_world = world_xform.transform_rect_aabb(clip_shape.bounds());
                if !clip_world.is_valid() {
                    stats.stripped_forbidden_kind += 1;
                    dropped.insert(id, DropReason::ForbiddenKind);
                    continue;
                }
            }
        }

        candidates.push(dec);
    }

    // Fixed-point pruning: drops children of stripped parents, and drops any
    // AmbientForeground/WindowChromeDecoration Group that originally had children when all of them
    // were stripped.
    loop {
        let surviving_ids: HashSet<NodeId> = candidates.iter().map(|d| d.node.id).collect();
        let mut to_remove: Vec<(NodeId, DropReason)> = Vec::new();

        for dec in &candidates {
            if let Some(pid) = dec.parent_id {
                if !surviving_ids.contains(&pid) {
                    let reason = dropped
                        .get(&pid)
                        .copied()
                        .unwrap_or(DropReason::ForbiddenKind);
                    to_remove.push((dec.node.id, reason));
                    continue;
                }
            }
            if matches!(
                dec.layer,
                DecorationLayer::AmbientForeground | DecorationLayer::WindowChromeDecoration
            ) && matches!(dec.node.kind, NodeKind::Group { .. })
            {
                if let Some(orig_children) = original_group_children.get(&dec.node.id) {
                    if !orig_children.is_empty()
                        && !orig_children.iter().any(|cid| surviving_ids.contains(cid))
                    {
                        let reason = orig_children
                            .iter()
                            .find_map(|cid| dropped.get(cid).copied())
                            .unwrap_or(DropReason::SpoofOverlap);
                        to_remove.push((dec.node.id, reason));
                    }
                }
            }
        }

        if to_remove.is_empty() {
            break;
        }

        let remove_ids: HashSet<NodeId> = to_remove.iter().map(|(id, _)| *id).collect();
        for (id, reason) in to_remove {
            dropped.insert(id, reason);
            match reason {
                DropReason::ForbiddenKind => stats.stripped_forbidden_kind += 1,
                DropReason::DisallowedLayer => stats.stripped_disallowed_layer += 1,
                DropReason::Accessibility => stats.suppressed_by_accessibility += 1,
                DropReason::SpoofOverlap => stats.stripped_spoof_overlap += 1,
                DropReason::Offscreen => stats.stripped_offscreen += 1,
                DropReason::OverBudget => stats.stripped_over_budget += 1,
            }
        }
        candidates.retain(|dec| !remove_ids.contains(&dec.node.id));
    }

    let final_ids: HashSet<NodeId> = candidates.iter().map(|d| d.node.id).collect();
    for dec in &mut candidates {
        if let NodeKind::Group { children, .. } = &mut dec.node.kind {
            children.retain(|cid| final_ids.contains(cid));
        }
    }

    stats.kept = candidates.len();
    (candidates, stats)
}

fn finite_extent(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

fn is_allowed_sandbox_node(node: &seeddesk_scene::SceneNode, budget: &SceneBudget) -> bool {
    if node.id.0 < SANDBOX_NODE_ID_BASE {
        return false;
    }
    // Sandboxed themes may never smuggle fake host text or control anchors.
    if node.shown_text.is_some() || node.control_anchor.is_some() {
        return false;
    }
    if matches!(
        node.kind,
        NodeKind::GlyphRun { .. }
            | NodeKind::ControlAnchorNode { .. }
            | NodeKind::ExternalSurface { .. }
            | NodeKind::BackdropBlur { .. }
            | NodeKind::WaveField { .. }
            | NodeKind::Optics { .. }
            | NodeKind::ContourChart { .. }
            | NodeKind::MagneticField { .. }
    ) {
        return false;
    }
    node.validate(budget).is_ok()
}

/// Resolves world transforms for every emitted node by following `parent_id`
/// chains with cycle protection, so a parent `Group` translation cannot hide
/// an overlapping child from anti-spoofing bounds checks.
fn compute_world_transforms(emitted: &[EmittedDecoration]) -> HashMap<NodeId, Transform3D> {
    let mut parent_map: HashMap<NodeId, Option<NodeId>> = HashMap::with_capacity(emitted.len());
    let mut local_group_xform: HashMap<NodeId, Transform3D> = HashMap::new();

    for dec in emitted {
        parent_map.insert(dec.node.id, dec.parent_id);
        if let NodeKind::Group { transform, .. } = dec.node.kind {
            local_group_xform.insert(dec.node.id, transform);
        }
    }

    let mut resolved: HashMap<NodeId, Transform3D> = HashMap::with_capacity(emitted.len());
    for dec in emitted {
        let mut chain: Vec<NodeId> = Vec::new();
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut cursor = Some(dec.node.id);
        while let Some(id) = cursor {
            if !seen.insert(id) {
                break;
            }
            chain.push(id);
            cursor = parent_map.get(&id).copied().flatten();
        }
        let mut xform = Transform3D::IDENTITY;
        for id in chain.into_iter().rev() {
            if let Some(&group_xform) = local_group_xform.get(&id) {
                if group_xform.is_finite() {
                    xform = xform.then(group_xform);
                }
            }
        }
        resolved.insert(dec.node.id, xform);
    }

    resolved
}

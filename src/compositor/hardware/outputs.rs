use super::hardware_broker_frames::{log_drawer_change, BrokerDraw, Drawer, SurfaceFacts};
use super::hardware_sdr_baseline::establish_sdr_baseline;
use super::hardware_state::realtime_rest::{BeforeFrame, LOOP_REST};
use super::*;
use crate::desktop_protocol::{
    recovery_display_configuration, validate_output_colors, OutputColorDeclaration,
    MAX_DISPLAY_TRIAL_SECONDS, MAX_PERSISTENT_STATE_BYTES,
};
use crate::performance::BrokerFrameReason;
use seeddesk_core::renderer_protocol::ThemeBundleTrustMode;
use smithay::reexports::drm::control::Device as _;

#[derive(Clone)]
pub(super) struct DisplayTrial {
    id: u64,
    deadline: Instant,
    previous: Vec<DisplayConfiguration>,
    inventory: Vec<DesktopDisplay>,
    proposed_state: serde_json::Value,
    original_state: serde_json::Value,
    previous_colors: Vec<OutputColorDeclaration>,
    previous_color_inventory: Vec<DesktopDisplay>,
    previous_store: DesktopStoreContents,
    previous_color_resources: Vec<(OutputKey, OutputColorStage)>,
    proposed_colors: Vec<OutputColorDeclaration>,
    color_requested: bool,
    rollback_reason: Option<DisplayChangeOutcome>,
    invalidated: bool,
}

/// Kept display transaction whose layout is live while its durable disk write is still pending;
/// finishes once written.
pub(super) struct DisplaySave {
    id: u64,
    pending: PendingSave,
    color_rollback: Option<DisplayTrial>,
    phase: DisplaySavePhase,
}

#[derive(Clone, Copy)]
enum DisplaySavePhase {
    Keep,
    Restoring {
        reason: DisplayChangeOutcome,
        live_restored: bool,
    },
}

enum ActivationDiscoveryTarget {
    ScanDevice(DrmNode),
    EnsureDevice(PathBuf),
}

impl DisplayTrial {
    fn live_at(&self, now: Instant) -> bool {
        !self.invalidated && now < self.deadline
    }

    fn accepts_resolution(&self, id: u64, now: Instant) -> bool {
        self.id == id && self.live_at(now)
    }
}

fn configured_output_grid(
    slots: &[DisplayConfiguration],
    rectangles: &[crate::model::Rect],
    name: &str,
    use_mirror_source: bool,
) -> scene::OutputGrid {
    let index = slots
        .iter()
        .position(|slot| slot.name == name)
        .expect("validated output configuration");
    let source_index = slots[index]
        .mirror_of
        .as_ref()
        .and_then(|mirror| slots.iter().position(|slot| &slot.name == mirror))
        .unwrap_or(index);
    let geometry_index = if use_mirror_source {
        source_index
    } else {
        index
    };
    let slot = &slots[geometry_index];
    let (device_width, device_height) = slot.orientation.size(slot.mode.width, slot.mode.height);
    scene::OutputGrid {
        rectangle: rectangles[geometry_index],
        device_width,
        device_height,
        scale_percent: slots[source_index].scale_percent,
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_renderer_managed_grids<'a>(
    raster_textures: &mut RasterTextureCache,
    renderer: &mut GlesRenderer,
    surfaces: impl Iterator<Item = &'a SurfaceRuntime>,
    pointer: crate::model::Point,
    state: &DesktopState,
    gpu_scene: &crate::desktop_protocol::GpuScene,
    source_grids: &[(OutputKey, scene::OutputGrid)],
    grids: &[(OutputKey, String, scene::OutputGrid)],
    matches_owner: impl Fn(OutputKey) -> bool,
) -> Result<()> {
    if !raster_textures.source_management_ready() {
        return Ok(());
    }
    let owner_source_grids: Vec<_> = source_grids
        .iter()
        .filter(|(key, _)| matches_owner(*key))
        .map(|(_, grid)| *grid)
        .collect();
    raster_textures.prepare_generation_sources(renderer, state, &owner_source_grids)?;
    for grid in &owner_source_grids {
        let count = owner_source_grids
            .iter()
            .filter(|g| {
                g.device_width == grid.device_width && g.device_height == grid.device_height
            })
            .count();
        raster_textures.managed.prepare_workload_counted(
            renderer,
            *grid,
            &state.appearance.gpu_scene,
            count,
        )?;
    }
    let current: Vec<_> = surfaces
        .map(|s| (s.output.name(), effect_grid(s, s.grid(), pointer).0))
        .collect();
    raster_textures.managed.retain_grids(&current);
    for (key, name, grid) in grids {
        if matches_owner(*key) {
            raster_textures
                .managed
                .prepare_grid(renderer, *grid, name)?;
            raster_textures
                .managed
                .prepare_workload(renderer, *grid, gpu_scene)?;
        }
    }
    Ok(())
}

fn color_requests_for(
    requests: &[(OutputKey, OutputColorDeclaration, scene::OutputGrid)],
    matches_owner: impl Fn(OutputKey) -> bool,
) -> Vec<(OutputColorDeclaration, scene::OutputGrid)> {
    requests
        .iter()
        .filter(|(key, _, _)| matches_owner(*key))
        .map(|(_, value, grid)| (value.clone(), *grid))
        .collect()
}

fn prepare_renderer_output_colors(
    raster_textures: &mut RasterTextureCache,
    renderer: &mut GlesRenderer,
    values: &[(OutputColorDeclaration, scene::OutputGrid)],
    active: &[OutputColorDeclaration],
) -> Result<()> {
    let _color_scope = raster_textures.managed.enter(renderer)?;
    raster_textures
        .output_colors
        .prepare(renderer, values, active)
}

fn adopt_surface_output_color(
    surface: &mut SurfaceRuntime,
    raster_textures: Option<&RasterTextureCache>,
    pointer: crate::model::Point,
    colors: &[OutputColorDeclaration],
    revision: u64,
) {
    let inventory = surface.inventory_entry();
    let declaration = colors
        .iter()
        .find(|value| value.target.matches_display(&inventory))
        .cloned();
    let grid = effect_grid(surface, surface.grid(), pointer).0;
    surface.output_color.managed_off =
        raster_textures.and_then(|textures| textures.managed.output_for_grid(grid));
    let prepared = declaration
        .as_ref()
        .filter(|value| !value.is_identity())
        .and_then(|value| {
            raster_textures.and_then(|textures| textures.output_colors.get(value, grid))
        });
    if !surface.sdr_baseline_owned {
        surface.output_color.unavailable(
            crate::desktop_protocol::OutputColorUnavailableReason::HardwareStateUnknown,
        );
        return;
    }
    surface
        .output_color
        .select(declaration, prepared, &inventory, revision);
}

impl Runtime {
    /// Cold full-path readiness. Call before publishing source management;
    /// failures leave the existing fallback honest and publication unavailable.
    pub(in crate::compositor) fn prepare_source_management(&mut self) -> Result<()> {
        // Before publication an unverified output can still use the ordinary
        // SDR desktop path. Do not enable a managed renderer, or promise clients
        // source conversion, until every native baseline has been verified.
        for key in self.sorted_surface_keys() {
            let surface = self.surface(key).expect("known source output");
            ensure!(
                surface.sdr_baseline_owned,
                "source-aware output {} has no verified native SDR baseline",
                surface.output.name()
            );
        }
        let scene = self.wayland.desktop_appearance.gpu_scene.clone();
        for device in self.devices.values_mut() {
            device
                .raster_textures
                .prepare_source_management(&mut device.renderer, &scene)?;
        }
        #[cfg(test)]
        if let Some(rendering) = self.software_rendering.as_mut() {
            rendering
                .raster_textures
                .prepare_source_management(&mut rendering.renderer, &scene)?;
        }
        let colors = self.wayland.desktop_appearance.output_colors.clone();
        self.prepare_output_colors(&colors, None)?;
        ensure!(
            self.source_management_ready(),
            "source-aware paths were not prepared for every live output"
        );
        Ok(())
    }

    pub(in crate::compositor) fn source_management_ready(&self) -> bool {
        let mut any = false;
        for device in self.devices.values() {
            any = true;
            if !device.raster_textures.source_paths_ready()
                || device.surfaces.values().any(|s| {
                    !s.sdr_baseline_owned
                        || !device
                            .raster_textures
                            .managed
                            .ready_for_grid(effect_grid(s, s.grid(), self.model.pointer()).0)
                })
            {
                return false;
            }
        }
        #[cfg(test)]
        if let Some(rendering) = self.software_rendering.as_ref() {
            any = true;
            if !rendering.raster_textures.source_paths_ready()
                || self.virtual_outputs.values().any(|s| {
                    !s.sdr_baseline_owned
                        || !rendering
                            .raster_textures
                            .managed
                            .ready_for_grid(effect_grid(s, s.grid(), self.model.pointer()).0)
                })
            {
                return false;
            }
        }
        any
    }
    /// Publication is sticky. A later incapable renderer must recover this
    /// path before submitting or capturing; it cannot re-enter the encoded path.
    pub(in crate::compositor) fn require_source_management(&mut self) {
        rendering::managed::require_future_renderers();
        let mut transitioned = false;
        for device in self.devices.values_mut() {
            transitioned |= device.raster_textures.require_source_management();
            for surface in device.surfaces.values_mut() {
                surface.output_color.interrupted();
            }
        }
        #[cfg(test)]
        {
            if let Some(rendering) = self.software_rendering.as_mut() {
                transitioned |= rendering.raster_textures.require_source_management();
            }
            for surface in self.virtual_outputs.values_mut() {
                surface.output_color.interrupted();
            }
        }
        if transitioned {
            self.wayland.state_revision = self.wayland.state_revision.saturating_add(1);
        }
        self.invalidate_source_color_content();
    }
    /// Nominal commits change content, never a buffer arrival or output era.
    /// Prepared shaders/LUTs survive. The next composition fully damages the
    /// decoded source and every retained intermediate that sampled it.
    pub(in crate::compositor) fn invalidate_source_color_content(&mut self) {
        self.wayland.state_revision = self.wayland.state_revision.saturating_add(1);
        for device in self.devices.values_mut() {
            device.raster_textures.managed.invalidate_content();
            for surface in device.surfaces.values_mut() {
                surface.flip.damaged();
            }
        }
        #[cfg(test)]
        {
            if let Some(rendering) = self.software_rendering.as_mut() {
                rendering.raster_textures.managed.invalidate_content();
            }
            for surface in self.virtual_outputs.values_mut() {
                surface.flip.damaged();
            }
        }
    }

    /// Remember the accepted physical target before a power boundary retires
    /// its frame era. Recovery rebases only that known connector's resources.
    pub(super) fn remember_output_color_inventory(&mut self) {
        let keys = self.sorted_surface_keys();
        self.remember_output_color_inventory_for(&keys);
    }

    pub(super) fn remember_output_color_inventory_for(&mut self, keys: &[OutputKey]) {
        let colors = self.wayland.desktop_appearance.output_colors.clone();
        for &key in keys {
            if let Some(surface) = self.surface_mut(key) {
                let current = surface.inventory_entry();
                if surface.color_resume_inventory.is_none()
                    || colors
                        .iter()
                        .any(|color| color.target.matches_display(&current))
                {
                    // A generation can adopt a fresh declaration while Off.
                    // Only an exact current target replaces the prior proof;
                    // neither a name nor an unknown monitor authorizes rebase.
                    surface.color_resume_inventory = Some(current);
                }
                surface.output_color.interrupted();
                surface.reset_jit_vblank();
            }
        }
    }
    /// Restore only color custody after power has retired frame incarnations.
    /// Unlike a topology rebuild this never enters a generation exchange: the
    /// caller may already be applying that generation's power action batch.
    pub(super) fn restore_power_output_color_resources(&mut self) -> Result<()> {
        let keys = self.sorted_surface_keys();
        self.restore_power_output_color_resources_for(&keys)
    }

    pub(super) fn restore_power_output_color_resources_for(
        &mut self,
        keys: &[OutputKey],
    ) -> Result<()> {
        let inventory: Vec<_> = self
            .sorted_surface_keys()
            .into_iter()
            .filter_map(|key| self.surface(key))
            .map(|surface| {
                surface
                    .color_resume_inventory
                    .clone()
                    .unwrap_or_else(|| surface.inventory_entry())
            })
            .collect();
        let colors = self.wayland.desktop_appearance.output_colors.clone();
        let resources = self.snapshot_output_color_resources();
        let ready = self.restore_output_color_resources(&colors, &inventory, &resources);
        for &key in keys {
            if let Some(surface) = self.surface_mut(key) {
                surface.color_resume_inventory = None;
                surface.reset_jit_vblank();
            }
        }
        self.wayland.state_revision = self.wayland.state_revision.saturating_add(1);
        self.update_desktop_environment();
        for &key in keys {
            if let Some(surface) = self.surface_mut(key) {
                surface.flip.damaged();
            }
        }
        ensure!(
            ready,
            "accepted physical color resources are unavailable after power recovery"
        );
        Ok(())
    }
    fn snapshot_output_color_resources(&self) -> Vec<(OutputKey, OutputColorStage)> {
        self.sorted_surface_keys()
            .into_iter()
            .filter_map(|key| self.surface(key).map(|s| (key, s.output_color.clone())))
            .collect()
    }

    /// Only an internally owned lifetime transition gets this rebase. An old
    /// declaration must match the entire prior target first; names/indices or
    /// an unknown EDID never authorize external retargeting.
    pub(super) fn rebase_output_color_targets(
        before: &[DesktopDisplay],
        after: &[DesktopDisplay],
        colors: &[OutputColorDeclaration],
    ) -> (Vec<OutputColorDeclaration>, Vec<String>) {
        let mut rebased = Vec::new();
        let mut stale = Vec::new();
        for color in colors {
            let previous = before.iter().find(|d| color.target.matches_display(d));
            let current = previous.and_then(|previous| {
                after.iter().find(|current| {
                    previous.name == current.name
                        && previous
                            .physical
                            .as_ref()
                            .zip(current.physical.as_ref())
                            .is_some_and(|(a, b)| {
                                color.target.matches_display(current)
                                    || (matches!(
                                        a.monitor,
                                        crate::desktop_protocol::DisplayMonitorIdentity::Edid { .. }
                                    ) && a.monitor == b.monitor
                                        && a.capability_revision == b.capability_revision)
                            })
                })
            });
            if let Some(target) = current.and_then(DesktopDisplay::physical_target) {
                let mut color = color.clone();
                color.target = target;
                rebased.push(color);
            } else {
                stale.push(color.target.name.clone());
            }
        }
        (rebased, stale)
    }

    fn restore_output_color_resources(
        &mut self,
        colors: &[OutputColorDeclaration],
        inventory: &[DesktopDisplay],
        resources: &[(OutputKey, OutputColorStage)],
    ) -> bool {
        let current = self.display_inventory();
        let (colors, stale) = Self::rebase_output_color_targets(inventory, &current, colors);
        for (key, stage) in resources {
            let Some(surface) = self.surface(*key) else {
                continue;
            };
            let Some(value) = colors
                .iter()
                .find(|value| value.target.name == surface.output.name())
            else {
                continue;
            };
            let grid = effect_grid(surface, surface.grid(), self.model.pointer()).0;
            let Some(prepared) = stage.prepared.as_ref().and_then(|p| p.rebound(value, grid))
            else {
                continue;
            };
            match *key {
                OutputKey::Kms(node, _) => {
                    if let Some(device) = self.devices.get_mut(&node) {
                        device
                            .raster_textures
                            .output_colors
                            .keep(prepared, device.renderer.context_id());
                    }
                }
                #[cfg(test)]
                OutputKey::Virtual(_) => {
                    if let Some(rendering) = &mut self.software_rendering {
                        rendering
                            .raster_textures
                            .output_colors
                            .keep(prepared, rendering.renderer.context_id());
                    }
                }
            }
        }
        let ready = self.prepare_output_colors(&colors, None);
        if let Err(error) = &ready {
            warn!(event="output_color_recovery_failed", error=%format_args!("{error:#}"));
        }
        // Select each output independently from resources actually available.
        // One failed connector must not withdraw another monitor's retained,
        // verified pipeline, or mark ordinary Off as requiring preparation.
        self.adopt_output_colors(&colors, self.wayland.state_revision.saturating_add(1));
        for name in &stale {
            for key in self.sorted_surface_keys() {
                if let Some(surface) = self.surface_mut(key).filter(|s| s.output.name() == *name) {
                    surface.output_color.unavailable(
                        crate::desktop_protocol::OutputColorUnavailableReason::StaleTarget,
                    );
                }
            }
        }
        self.wayland.desktop_appearance.output_colors = colors;
        ready.is_ok() && stale.is_empty()
    }
    /// Native preparation uses fresh broker inventory, never the snapshot a
    /// generation echoed or cached discovery metadata's old lifetime.
    pub(super) fn prepare_source_resource_transaction<T>(
        &mut self,
        prepare: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let snapshots: Vec<_> = self
            .devices
            .iter()
            .map(|(node, device)| (*node, device.raster_textures.source_checkpoint()))
            .collect();
        #[cfg(test)]
        let software = self
            .software_rendering
            .as_ref()
            .map(|r| r.raster_textures.source_checkpoint());
        let result = prepare(self);
        if result.is_err() {
            for (node, snapshot) in snapshots {
                if let Some(device) = self.devices.get_mut(&node) {
                    device.raster_textures.rollback_source_resources(snapshot);
                }
            }
            #[cfg(test)]
            if let (Some(rendering), Some(snapshot)) = (self.software_rendering.as_mut(), software)
            {
                rendering
                    .raster_textures
                    .rollback_source_resources(snapshot);
            }
        }
        result
    }
    pub(super) fn prepare_output_colors(
        &mut self,
        colors: &[OutputColorDeclaration],
        configuration: Option<&[DisplayConfiguration]>,
    ) -> Result<()> {
        self.prepare_source_resource_transaction(|runtime| {
            runtime.prepare_output_colors_inner(colors, configuration)
        })
    }
    fn prepare_output_colors_inner(
        &mut self,
        colors: &[OutputColorDeclaration],
        configuration: Option<&[DisplayConfiguration]>,
    ) -> Result<()> {
        let inventory = self.connected_display_inventory();
        validate_output_colors(colors, &inventory)?;
        if let Some(slots) = configuration {
            validate_display_configuration(&inventory, slots)?;
        }
        // Geometry is explicitly active-only. Never zip a filtered rectangle
        // list with the complete connected inventory or request by index.
        let active_configuration = configuration.map(|slots| {
            slots
                .iter()
                .filter(|slot| slot.enabled)
                .cloned()
                .collect::<Vec<_>>()
        });
        let configuration = active_configuration.as_deref();
        self.prepare_output_color_descriptions(colors)?;
        // A paused worker can update valid policy and prepare renderer-owned
        // resources while DRM is released. Selection remains unavailable until
        // activation verifies the native baseline; no paused frame can submit.
        let paused =
            self.input_suspended && self.model.session() == crate::model::SessionState::Inactive;
        for surface in self
            .sorted_surface_keys()
            .into_iter()
            .filter_map(|key| self.surface(key))
        {
            if colors
                .iter()
                .any(|value| !value.is_identity() && value.target.name == surface.output.name())
            {
                ensure!(
                    surface.sdr_baseline_owned || paused,
                    "physical color cannot run over an unverified native SDR baseline"
                );
            }
        }
        let rectangles = configuration
            .map(|slots| {
                crate::desktop_protocol::display_layout(slots)
                    .context("invalid active display geometry")
            })
            .transpose()?;
        let pointer = self.model.pointer();
        let grids: Vec<_> = self
            .sorted_surface_keys()
            .into_iter()
            .filter(|key| {
                configuration.is_none_or(|slots| {
                    slots
                        .iter()
                        .any(|slot| slot.name == self.surface(*key).unwrap().output.name())
                })
            })
            .map(|key| {
                let surface = self.surface(key).expect("known output");
                let name = surface.output.name();
                let grid = match (configuration, &rectangles) {
                    (Some(slots), Some(rectangles)) => {
                        configured_output_grid(slots, rectangles, &name, false)
                    }
                    _ => effect_grid(surface, surface.grid(), pointer).0,
                };
                (key, name, grid)
            })
            .collect();
        let source_grids: Vec<_> = grids
            .iter()
            .map(|(key, name, _)| {
                let surface = self.surface(*key).expect("known source output");
                let grid = match (configuration, &rectangles) {
                    (Some(slots), Some(rectangles)) => {
                        configured_output_grid(slots, rectangles, name, true)
                    }
                    _ => surface.grid(),
                };
                (*key, grid)
            })
            .collect();
        let state = self.wayland.desktop_snapshot();
        let gpu_scene = &self.wayland.desktop_appearance.gpu_scene;
        for (node, device) in &mut self.devices {
            prepare_renderer_managed_grids(
                &mut device.raster_textures,
                &mut device.renderer,
                device.surfaces.values(),
                pointer,
                &state,
                gpu_scene,
                &source_grids,
                &grids,
                |key| key.kms().is_some_and(|(owner, _)| owner == *node),
            )?;
        }
        #[cfg(test)]
        if let Some(rendering) = self.software_rendering.as_mut() {
            prepare_renderer_managed_grids(
                &mut rendering.raster_textures,
                &mut rendering.renderer,
                self.virtual_outputs.values(),
                pointer,
                &state,
                gpu_scene,
                &source_grids,
                &grids,
                |key| matches!(key, OutputKey::Virtual(_)),
            )?;
        }
        let requests: Vec<_> = colors
            .iter()
            .filter(|value| !value.is_identity())
            .filter_map(|value| {
                grids
                    .iter()
                    .find(|(_, name, _)| *name == value.target.name)
                    .map(|(key, _, grid)| (*key, value.clone(), *grid))
            })
            .collect();
        // A modeset/layout rebuild must not discard the frozen resources that
        // were prepared before this trial. Recovery also inserts retained
        // rollback resources under their internally rebased exact target.
        let mut active = self.wayland.desktop_appearance.output_colors.clone();
        if let Some(trial) = &self.display_trial {
            active.extend(trial.proposed_colors.iter().cloned());
        }
        active.extend(colors.iter().cloned());
        for (node, device) in &mut self.devices {
            let values = color_requests_for(&requests, |key| {
                key.kms().is_some_and(|(owner, _)| owner == *node)
            });
            prepare_renderer_output_colors(
                &mut device.raster_textures,
                &mut device.renderer,
                &values,
                &active,
            )?;
        }
        #[cfg(test)]
        {
            let values = color_requests_for(&requests, |key| matches!(key, OutputKey::Virtual(_)));
            if !values.is_empty() {
                let rendering = self
                    .software_rendering
                    .as_mut()
                    .context("physical color needs a prepared renderer")?;
                prepare_renderer_output_colors(
                    &mut rendering.raster_textures,
                    &mut rendering.renderer,
                    &values,
                    &active,
                )?;
            }
        }
        Ok(())
    }

    /// Infallible selection after native preparation in this same loop turn.
    pub(super) fn adopt_output_colors(&mut self, colors: &[OutputColorDeclaration], revision: u64) {
        if let Err(error) = self.adopt_output_color_descriptions(colors) {
            warn!(event="output_color_description_unavailable", error=%format_args!("{error:#}"));
            for key in self.sorted_surface_keys() {
                if let Some(surface) = self.surface_mut(key) {
                    surface.output_color.unavailable(
                        crate::desktop_protocol::OutputColorUnavailableReason::PreparationFailed,
                    );
                }
            }
            return;
        }
        let pointer = self.model.pointer();
        for device in self.devices.values_mut() {
            for surface in device.surfaces.values_mut() {
                adopt_surface_output_color(
                    surface,
                    Some(&device.raster_textures),
                    pointer,
                    colors,
                    revision,
                );
            }
            if let Some(daemon) = device.render_daemon() {
                let updates: Vec<(u32, rendering::daemon_host::OutputColorState)> = device
                    .surfaces
                    .iter()
                    .map(|(crtc, surface)| (u32::from(*crtc), daemon_output_color(surface, daemon)))
                    .collect();
                if let Some(daemon) = device.render_daemon_mut() {
                    for (output_id, color_state) in updates {
                        if daemon.output_color_state(output_id) != Some(&color_state) {
                            if let Err(error) = daemon.set_output_color(output_id, color_state) {
                                warn!(
                                    event = "render_daemon_output_color_sync_failed",
                                    output_id,
                                    error = %format_args!("{error:#}"),
                                    "failed to sync output color transform to render daemon"
                                );
                            }
                        }
                    }
                }
            }
        }
        #[cfg(test)]
        {
            let raster_textures = self
                .software_rendering
                .as_ref()
                .map(|rendering| &rendering.raster_textures);
            for surface in self.virtual_outputs.values_mut() {
                adopt_surface_output_color(surface, raster_textures, pointer, colors, revision);
            }
        }
    }

    pub(super) fn sorted_device_nodes(&self) -> Vec<DrmNode> {
        let mut devices = self
            .devices
            .iter()
            .map(|(node, device)| (device.path.clone(), *node))
            .collect::<Vec<_>>();
        devices.sort_by(|left, right| left.0.cmp(&right.0));
        devices.into_iter().map(|(_, node)| node).collect()
    }

    pub(super) fn surface_count(&self) -> usize {
        let count = self
            .devices
            .values()
            .map(|device| device.surfaces.len())
            .sum::<usize>();
        #[cfg(test)]
        let count = count + self.virtual_outputs.len();
        count
    }

    pub(super) fn scan_connectors(&mut self, node: DrmNode) -> Result<()> {
        let existing = self
            .devices
            .get(&node)
            .map(|device| device.surfaces.keys().copied().collect::<Vec<_>>())
            .unwrap_or_default();
        let (newly_connected, infos) = {
            let device = self
                .devices
                .get_mut(&node)
                .with_context(|| format!("scan unknown DRM device {node:?}"))?;
            let scan = device
                .scanner
                .scan_connectors(device.manager.device())
                .with_context(|| format!("scan DRM connectors on {}", device.path.display()))?;
            (
                scan.connected
                    .into_iter()
                    .map(|(info, _)| u32::from(info.handle()))
                    .collect::<BTreeSet<_>>(),
                device
                    .scanner
                    .connectors()
                    .values()
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        };
        // Stored disable is connector intent, never a fabricated unplug. It
        // participates in allocation before a managed output is initialized.
        for info in &infos {
            let name = self.connector_name(node, info);
            if self
                .desktop_store
                .display(&name)
                .is_some_and(|slot| !slot.enabled)
                && !self.sorted_surface_keys().iter().any(|key| {
                    self.surface(*key)
                        .is_some_and(|surface| surface.output.name() == name)
                })
            {
                self.devices
                    .get_mut(&node)
                    .unwrap()
                    .scanner
                    .crtc_mapper_mut()
                    .set_enabled(info.handle(), false);
            }
        }
        {
            use smithay_drm_extras::drm_scanner::CrtcMapper;
            let device = self.devices.get_mut(&node).unwrap();
            device
                .scanner
                .crtc_mapper_mut()
                .map(device.manager.device(), infos.iter());
        }
        let mut removals = Vec::new();
        let mut additions = Vec::new();
        for info in &infos {
            let device = self.devices.get(&node).unwrap();
            let present = device
                .scanner
                .crtc_mapper()
                .connector_is_current(info.handle());
            let assigned = device.scanner.crtc_for_connector(&info.handle());
            let active =
                device
                    .surfaces
                    .iter()
                    .find_map(|(crtc, surface)| match &surface.backing {
                        OutputBacking::Kms { connector, .. } if *connector == info.handle() => {
                            Some(*crtc)
                        }
                        _ => None,
                    });
            if let Some(crtc) = active.filter(|crtc| {
                Some(*crtc) != assigned
                    || !present
                    || info.state() == connector::State::Disconnected
            }) {
                removals.push(DrmScanEvent::Disconnected {
                    connector: info.clone(),
                    crtc: Some(crtc),
                });
            }
            if !present {
                self.disabled_outputs
                    .remove(&self.connector_name(node, info));
                continue;
            }
            if info.state() == connector::State::Connected
                && (active != assigned
                    || (active.is_none()
                        && (newly_connected.contains(&u32::from(info.handle()))
                            || !self
                                .disabled_outputs
                                .contains_key(&self.connector_name(node, info)))))
            {
                additions.push(DrmScanEvent::Connected {
                    connector: info.clone(),
                    crtc: assigned,
                });
            } else if info.state() == connector::State::Disconnected {
                self.disabled_outputs
                    .remove(&self.connector_name(node, info));
            }
        }
        // A CRTC released by one connector is never presented as occupied by
        // its replacement. Independent additions still run after any failure.
        let events = removals.into_iter().chain(additions);
        let result = self.apply_connector_changes(events, |runtime, event| match event {
            DrmScanEvent::Connected {
                connector,
                crtc: Some(crtc),
            } => {
                let result = runtime.connect_output(node, connector.clone(), crtc);
                if result.is_err() {
                    // A rejected scanout still represents connected hardware
                    // that Settings can retry independently. Preserve the
                    // original per-event initialization failure.
                    if let Err(error) = runtime.remember_disabled_connector(node, &connector) {
                        warn!(event = "disabled_connector_inventory_failed", error = %format_args!("{error:#}"));
                    }
                }
                result
            }
            DrmScanEvent::Disconnected {
                connector: _,
                crtc: Some(crtc),
            } => {
                runtime.disconnect_output(OutputKey::Kms(node, crtc));
                Ok(())
            }
            DrmScanEvent::Connected {
                connector,
                crtc: None,
            } => {
                let name = runtime.connector_name(node, &connector);
                runtime.remember_disabled_connector(node, &connector)?;
                if runtime
                    .desktop_store
                    .display(&name)
                    .is_some_and(|slot| !slot.enabled)
                    || runtime.devices[&node]
                        .scanner
                        .crtc_mapper()
                        .is_disabled(connector.handle())
                {
                    Ok(())
                } else {
                    bail!(
                        "connected connector {:?} on {node:?} has no available CRTC",
                        connector.handle()
                    )
                }
            }
            DrmScanEvent::Disconnected { .. } => Ok(()),
        });
        for crtc in existing {
            if self
                .devices
                .get(&node)
                .is_some_and(|device| device.surfaces.contains_key(&crtc))
            {
                self.refresh_display_hardware(OutputKey::Kms(node, crtc));
            }
        }
        // A rejected addition must not discard this device's established or
        // newly usable outputs. A wholly unusable new device still fails
        // preparation, so its renderer and event source can be retired.
        if self
            .devices
            .get(&node)
            .is_some_and(|device| device.surfaces.is_empty())
        {
            return result;
        } else if let Err(error) = result {
            self.report_topology_failure(&error);
        }
        Ok(())
    }

    pub(super) fn apply_connector_changes<E>(
        &mut self,
        events: impl IntoIterator<Item = E>,
        mut apply: impl FnMut(&mut Self, E) -> Result<()>,
    ) -> Result<()> {
        let mut failures = Vec::new();
        for event in events {
            if let Err(error) = apply(self, event) {
                warn!(event = "connector_change_failed", error = %format_args!("{error:#}"));
                failures.push(format!("{error:#}"));
            }
        }
        if !failures.is_empty() {
            bail!("{}", failures.join("; "));
        }
        Ok(())
    }

    fn report_topology_failure(&mut self, error: &anyhow::Error) {
        error!(event = "drm_topology_change_failed", error = %format_args!("{error:#}"));
        self.wayland.pending_client_events.push(DesktopEvent::OperationalNotice {
            summary: "Display change could not be completed".to_owned(),
            body: format!("{error:#}. Other usable displays remain available. Check the display connection or choose another display arrangement."),
        });
    }

    pub(super) fn connect_output(
        &mut self,
        node: DrmNode,
        connector: connector::Info,
        crtc: crtc::Handle,
    ) -> Result<()> {
        let device_name = self
            .devices
            .get(&node)
            .and_then(|device| device.path.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or("drm");
        let connector_name = format!(
            "{}-{}",
            connector.interface().as_str(),
            connector.interface_id()
        );
        let output_name = format!("{device_name}-{connector_name}");
        ensure!(
            self.devices
                .get(&node)
                .is_none_or(|device| !device.surfaces.contains_key(&crtc)),
            "DRM device {node:?} assigned output {output_name} to an occupied CRTC"
        );
        info!(
            event = "connector_modes",
            device = ?node,
            connector = %connector_name,
            modes = ?connector.modes()
        );
        let discovered = select_drm_mode(connector.modes()).with_context(|| {
            format!("connected output {output_name} advertises no usable display mode")
        })?;
        // Re-derives any stored arrangement against live hardware: mode must still be advertised,
        // scale must leave a usable desktop, and rebuild_output_layout drops remembered positions
        // whole if no longer gapless.
        let stored = stored_display_arrangement(
            self.desktop_store.display(&output_name),
            connector.modes(),
            discovered,
            display_mode_of,
        );
        let drm_mode = stored.mode;
        let (width_mm, height_mm) = connector.size().unwrap_or((0, 0));
        let output = Output::new(
            output_name.clone(),
            PhysicalProperties {
                size: (
                    i32::try_from(width_mm).context("physical output width exceeds i32")?,
                    i32::try_from(height_mm).context("physical output height exceeds i32")?,
                )
                    .into(),
                subpixel: connector.subpixel().into(),
                make: "DRM/KMS".to_owned(),
                model: connector_name,
            },
        );
        for advertised in connector.modes().iter().copied() {
            output.add_mode(OutputMode::from(advertised));
        }
        let mode = OutputMode::from(drm_mode);
        let preferred = connector
            .modes()
            .iter()
            .copied()
            .filter(|candidate| candidate.mode_type().contains(ModeTypeFlags::PREFERRED))
            .max_by_key(resolution_rank)
            .unwrap_or(drm_mode);
        output.set_preferred(OutputMode::from(preferred));
        output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
        let device = self
            .devices
            .get_mut(&node)
            .with_context(|| format!("initialize output on unknown DRM device {node:?}"))?;
        let planes = device
            .manager
            .device()
            .planes(&crtc)
            .with_context(|| format!("query planes for {output_name}"))?;
        let overlay_planes = planes.overlay.len();
        let cursor_planes = planes.cursor.len();
        // The largest image this device's cursor plane can hold. Every plane
        // on it takes the same one, and a display with no cursor plane
        // composes its pointer the way it always did.
        let cursor_size = device.manager.device().cursor_size();
        let cursor_plane = match (
            cursor_planes > 0,
            i32::try_from(cursor_size.w),
            i32::try_from(cursor_size.h),
        ) {
            (true, Ok(width), Ok(height)) => {
                CursorPlaneState::on_plane(SmithaySize::from((width, height)))
            }
            _ => CursorPlaneState::composited(),
        };
        // No managed queue exists for this newly discovered CRTC yet.
        let sdr_baseline_owned = match establish_sdr_baseline(
            device.manager.device(),
            connector.handle(),
            crtc,
        ) {
            Ok(()) => true,
            Err(error) => {
                warn!(event = "native_sdr_baseline_unavailable", output = %output_name, error = %format_args!("{error:#}"));
                false
            }
        };
        let managed = device
            .manager
            .initialize_output::<GlesRenderer, SeedDeskRenderElement>(
                crtc,
                drm_mode,
                &[connector.handle()],
                &output,
                Some(planes),
                &mut device.renderer,
                &DrmOutputRenderElements::default(),
            )
            .with_context(|| format!("initialize DRM output {output_name}"))?;
        if self.wayland.desktop_power.display_power == crate::desktop_protocol::DisplayPower::Off
            || self.wayland.desktop_power.lock_required
        {
            managed
                .with_compositor(|compositor| compositor.clear())
                .context("keep a newly connected output in the protected power state")?;
        }
        let (monitor, capabilities) =
            query_display_hardware(device.manager.device(), connector.handle(), crtc, &managed);
        let physical = Some(physical_display_info(monitor, capabilities));
        let global = self.wayland.create_color_tracked_output_global(&output);
        let size = mode.size;
        device.surfaces.insert(
            crtc,
            SurfaceRuntime {
                physical,
                sdr_baseline_owned,
                color_resume_inventory: None,
                backing: OutputBacking::Kms {
                    connector: connector.handle(),
                    managed,
                    jit_vblank: Box::new(JitVblankPacer::new()),
                    cursor_lut: Box::new(rendering::cursor_lut::CursorLutCache::new()),
                    daemon_scanout: Box::default(),
                },
                output,
                global: Some(global),
                model_index: 0,
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: size.w,
                    height: size.h,
                },
                flip: FlipState::new(),
                modes: reportable_modes(connector.modes(), drm_mode),
                mode: drm_mode,
                // A display nobody has arranged starts unscaled and
                // unplaced; the layout rebuild gives it its real geometry.
                scale_percent: stored.scale_percent,
                orientation: stored.orientation,
                mirror_of: stored.mirror_of,
                adaptive_sync: {
                    let mut adaptive_sync = AdaptiveSync::default();
                    adaptive_sync.set_preference(stored.adaptive_sync);
                    adaptive_sync
                },
                mirror_grid: None,
                mirror_background: SolidColorBuffer::default(),
                primary: stored.primary,
                position: stored.position,
                effect_watchdog: EffectWatchdog::default(),
                background_layer: Default::default(),
                output_color: OutputColorStage::default(),
                scene_art: ShellArtState::scene(),
                background_art: ShellArtState::scene(),
                cursor_art: ShellArtState::cursor(),
                cursor_plane,
                foreground_art: ShellArtState::scene(),
                overlay_art: ShellArtState::scene(),
                unmagnified_art: ShellArtState::unmagnified(),
                daemon_upload: None,
                daemon_background: Default::default(),
                overlay_planes,
                cursor_planes,
                scanout: None,
                displayed_client_buffers: Vec::new(),
                presentation_sequence: PresentationSequence::default(),
                frame_observation: frame_observation::OutputFrameObservation::default(),
                flip_cadence: FlipCadence::default(),
                pending_lock_frame: false,
                daemon_had_particles: false,
                daemon_owes_frame: false,
            },
        );
        self.disabled_outputs.remove(&output_name);
        info!(event = "output_connected", device = ?node, output = %output_name, width = size.w, height = size.h, refresh_mhz = mode.refresh, restored = stored.position.is_some());
        Ok(())
    }

    pub(super) fn disconnect_output(&mut self, key: OutputKey) {
        self.disabled_outputs
            .retain(|_, disabled| match (&disabled.connection, key) {
                (
                    DisabledConnection::Kms { node, connector },
                    OutputKey::Kms(removed_node, crtc),
                ) => {
                    !(*node == removed_node
                        && self.devices.get(node).is_some_and(|device| {
                            device.scanner.crtc_for_connector(connector) == Some(crtc)
                        }))
                }
                #[cfg(test)]
                (DisabledConnection::Virtual { index, .. }, OutputKey::Virtual(removed)) => {
                    *index != removed
                }
                #[cfg(test)]
                _ => true,
            });
        if let Some(cursor_lut) = self.cursor_lut_mut(key) {
            cursor_lut.invalidate();
        }
        let surface = match key {
            OutputKey::Kms(node, crtc) => self
                .devices
                .get_mut(&node)
                .and_then(|device| device.surfaces.remove(&crtc)),
            #[cfg(test)]
            OutputKey::Virtual(index) => self.virtual_outputs.remove(&index),
        };
        if let Some(mut surface) = surface {
            surface.reset_jit_vblank();
            if let Some(global) = surface.global {
                self.wayland.retire_color_tracked_output_global(global);
            }
            match key {
                OutputKey::Kms(node, _) => {
                    info!(event = "output_disconnected", device = ?node, output = %surface.output.name());
                }
                #[cfg(test)]
                OutputKey::Virtual(_) => {
                    info!(event = "output_disconnected", output = %surface.output.name());
                }
            }
            self.clear_lock_frame_grace_if_satisfied();
        }
        // After the display stopped scanning out, its daemon buffers go.
        if let Some((node, crtc)) = key.kms() {
            self.forget_render_daemon_output(node, crtc);
        }
    }

    /// Releases an unplugged/disabled display's render daemon swapchain and stops a device's daemon
    /// once no displays remain, so an idle daemon cannot pin imported buffers and block
    /// retained-scene history pruning.
    pub(super) fn forget_render_daemon_output(&mut self, node: DrmNode, crtc: crtc::Handle) {
        let Some(device) = self.devices.get_mut(&node) else {
            return;
        };
        let no_display_left = device.surfaces.is_empty();
        let Some(daemon) = device.render_daemon.as_mut() else {
            return;
        };
        daemon.remove_output_swapchain(u32::from(crtc));
        let world_timer = device
            .world_wakes
            .output_gone(u32::from(crtc), crate::clock::behaviour());
        if no_display_left {
            if let Some(token) = device.render_daemon_frame_wake.take() {
                self.loop_handle.remove(token);
            }
            if let Some(mut daemon) = device.render_daemon.take() {
                daemon.shutdown();
                info!(
                    event = "render_daemon_stopped_without_displays",
                    ?node,
                    "the graphics device has no display left; its render daemon stopped"
                );
            }
        }
        self.set_world_timer(node, world_timer);
    }

    /// Orders connected displays (independent sources before mirrors, each by DRM device path then
    /// connector name); layout index, model index, DesktopState::outputs, and
    /// DesktopState::displays all share this order.
    pub(super) fn sorted_surface_keys(&self) -> Vec<OutputKey> {
        let mut surfaces = self
            .devices
            .iter()
            .flat_map(|(node, device)| {
                device.surfaces.iter().map(move |(crtc, surface)| {
                    (
                        device.path.clone(),
                        surface.output.name(),
                        OutputKey::Kms(*node, *crtc),
                    )
                })
            })
            .collect::<Vec<_>>();
        #[cfg(test)]
        surfaces.extend(self.virtual_outputs.iter().map(|(index, surface)| {
            (
                PathBuf::new(),
                surface.output.name(),
                OutputKey::Virtual(*index),
            )
        }));
        surfaces.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
        // Independent sources precede their mirrors so geometry ties always
        // choose a real client workspace and its single frame clock.
        surfaces.sort_by_key(|(_, _, key)| {
            self.surface(*key)
                .is_some_and(|surface| surface.mirror_of.is_some())
        });
        surfaces.into_iter().map(|(_, _, key)| key).collect()
    }

    pub(super) fn shortest_refresh_period(&self) -> Option<Duration> {
        let surfaces = self
            .devices
            .values()
            .flat_map(|device| device.surfaces.values());
        #[cfg(test)]
        let surfaces = surfaces.chain(self.virtual_outputs.values());
        surfaces.map(|surface| refresh_period(surface.mode)).min()
    }

    pub(super) fn surface(&self, key: OutputKey) -> Option<&SurfaceRuntime> {
        match key {
            OutputKey::Kms(node, crtc) => self
                .devices
                .get(&node)
                .and_then(|device| device.surfaces.get(&crtc)),
            #[cfg(test)]
            OutputKey::Virtual(index) => self.virtual_outputs.get(&index),
        }
    }

    pub(super) fn surface_mut(&mut self, key: OutputKey) -> Option<&mut SurfaceRuntime> {
        match key {
            OutputKey::Kms(node, crtc) => self
                .devices
                .get_mut(&node)
                .and_then(|device| device.surfaces.get_mut(&crtc)),
            #[cfg(test)]
            OutputKey::Virtual(index) => self.virtual_outputs.get_mut(&index),
        }
    }

    pub(super) fn display_inventory(&self) -> Vec<DesktopDisplay> {
        self.sorted_surface_keys()
            .into_iter()
            .filter_map(|key| self.surface(key))
            .map(SurfaceRuntime::inventory_entry)
            .collect()
    }

    /// Integer scale for a new X server, taken from actually scanning-out displays rather than
    /// generation-requested scales that the broker may have refused.
    pub(super) fn x_device_scale(&self) -> u32 {
        x_device_scale(
            self.sorted_surface_keys()
                .into_iter()
                .filter_map(|key| self.surface(key))
                .filter(|surface| surface.mirror_of.is_none())
                .map(|surface| surface.scale_percent),
        )
    }

    /// Re-announces every display's render scale: Smithay resolves per-connection scale when output
    /// state is restated rather than on first bind, so clients whose scale was set pre-bind need
    /// this restatement.
    pub(super) fn restate_display_scales(&mut self) {
        for key in self.sorted_surface_keys() {
            let Some(surface) = self.surface_mut(key) else {
                continue;
            };
            let scale = OutputScale::Fractional(surface.scale());
            surface
                .output
                .change_current_state(None, None, Some(scale), None);
        }
    }

    /// The connected output the desktop currently marks primary, or the first
    /// output when a transient hardware state has not marked one yet.
    pub(super) fn primary_output(&self) -> Option<Output> {
        let keys = self.sorted_surface_keys();
        keys.iter()
            .copied()
            .find_map(|key| {
                self.surface(key)
                    .filter(|surface| surface.primary)
                    .map(|surface| surface.output.clone())
            })
            .or_else(|| {
                keys.first()
                    .and_then(|key| self.surface(*key))
                    .map(|surface| surface.output.clone())
            })
    }

    /// Publishes the desktop's primary display through every running X
    /// server. Each launch has private XRandR state, so none inherits this
    /// choice from another application or from a machine-wide X server.
    pub(super) fn synchronize_x_randr_primary_outputs(&mut self) {
        let primary = self.primary_output();
        let pass = self.begin_x_server_pass();
        for instance in &mut self.wayland.xwayland {
            if instance.xwm.is_none() {
                continue;
            }
            if pass
                .as_ref()
                .is_some_and(super::application_x_server_waits::XServerPass::exhausted)
            {
                warn!(
                    event = "xwayland_primary_output_unpublished",
                    display_number = instance.display_number,
                    output = primary
                        .as_ref()
                        .map(Output::name)
                        .as_deref()
                        .unwrap_or("none"),
                    error = "cumulative X server wait budget exhausted",
                    "this application's X11 programs may select the wrong display for fullscreen"
                );
                continue;
            }
            publish_x_randr_primary_output(instance, primary.as_ref());
        }
    }

    /// Recomputes logical output layout; honors a generation-requested layout only while every
    /// connected display has a position and remains gapless and non-overlapping, else falls back to
    /// a left-to-right row with one primary.
    pub(super) fn rebuild_output_layout(&mut self) -> Result<()> {
        self.cancel_direct_input(
            None,
            crate::desktop_protocol::InputCancelReason::OutputChanged,
        );
        let color_inventory: Vec<_> = self
            .sorted_surface_keys()
            .into_iter()
            .filter_map(|key| {
                self.surface(key).map(|surface| {
                    surface
                        .color_resume_inventory
                        .clone()
                        .unwrap_or_else(|| surface.inventory_entry())
                })
            })
            .collect();
        let colors = self.wayland.desktop_appearance.output_colors.clone();
        let color_resources = self.snapshot_output_color_resources();
        let keys = self.sorted_surface_keys();
        let mut sizes = Vec::with_capacity(keys.len());
        for key in keys.iter().copied() {
            let surface = self
                .surface(key)
                .with_context(|| format!("layout lost output {key:?}"))?;
            sizes.push(surface.logical_size()?);
        }
        let requested = self.requested_layout(&keys, &sizes);
        let honored = requested.is_some();
        if !honored
            && keys.iter().any(|key| {
                self.surface(*key)
                    .is_some_and(|surface| surface.mirror_of.is_some())
            })
        {
            for key in keys {
                let surface = self.surface_mut(key).unwrap();
                surface.mirror_of = None;
                surface.mirror_grid = None;
                surface.position = None;
            }
            return self.rebuild_output_layout();
        }
        let rectangles = match requested {
            Some(rectangles) => rectangles,
            None => default_output_layout(&sizes)?,
        };
        let primary = self.elect_primary_display(&keys);
        for key in keys.iter().copied() {
            self.surface_mut(key).unwrap().mirror_grid = None;
        }
        let mut named_rectangles = Vec::with_capacity(keys.len());
        for (index, key) in keys.iter().copied().enumerate() {
            let rectangle = rectangles[index];
            let mirror_grid = honored
                .then(|| self.surface(key)?.mirror_of.as_ref())
                .flatten()
                .and_then(|name| {
                    keys.iter().find_map(|key| {
                        let source = self.surface(*key)?;
                        (source.output.name() == *name).then(|| source.grid())
                    })
                });
            let previous = self.surface(key).context("layout lost its output")?;
            let output = previous.output.clone();
            let mirror = honored && previous.mirror_of.is_some();
            let global = match (mirror, previous.global.clone()) {
                (true, Some(global)) => {
                    self.wayland.retire_color_tracked_output_global(global);
                    None
                }
                (false, None) => Some(self.wayland.create_color_tracked_output_global(&output)),
                (_, global) => global,
            };
            let surface = self
                .surface_mut(key)
                .with_context(|| format!("layout lost output {key:?}"))?;
            if !honored {
                surface.position = None;
                surface.mirror_of = None;
            }
            surface.mirror_grid = mirror_grid;
            surface.global = global;
            surface.primary = index == primary;
            // Wayland derives every client-visible logical size from the mode
            // and the scale, so both belong on the output global.
            surface.output.change_current_state(
                None,
                Some(surface.orientation.transform()),
                Some(OutputScale::Fractional(surface.scale())),
                Some((rectangle.x, rectangle.y).into()),
            );
            surface.model_index = index;
            surface.rectangle = rectangle;
            surface.frame_observation.invalidate();
            surface.output_color.interrupted();
            surface.color_resume_inventory = None;
            surface.flip.damaged();
            named_rectangles.push((surface.output.name(), rectangle));
        }
        // Must run only after primary flags and output states agree: X11 games read this global
        // choice for fullscreen monitor selection, which would otherwise shift with connector
        // enumeration order.
        self.synchronize_x_randr_primary_outputs();
        if let Some(moved) = self.model.reconfigure_outputs(rectangles) {
            // A topology clamp is a broker placement, not an early reading of
            // a physical event still waiting in the input queue.
            self.wayland.pointer_positions.deliver(moved.current);
        }
        performance::cursor_wait_abandoned();
        self.wayland.physical_pointer.name_outputs(named_rectangles);
        let mappings = self
            .sorted_surface_keys()
            .into_iter()
            .filter_map(|key| {
                let surface = self.surface(key)?;
                let grid = surface.grid();
                let native = surface.mode.size();
                let (target_width, target_height) = surface
                    .orientation
                    .size(i32::from(native.0), i32::from(native.1));
                Some((
                    surface.output.name(),
                    crate::desktop_protocol::DisplayInputMapping {
                        rectangle: surface.rectangle,
                        orientation: surface.orientation,
                        target_width,
                        target_height,
                        source_width: grid.device_width,
                        source_height: grid.device_height,
                    },
                ))
            })
            .collect::<Vec<_>>();
        self.wayland.physical_pointer.map_display_inputs(mappings);
        self.restore_output_color_resources(&colors, &color_inventory, &color_resources);
        self.update_desktop_environment();
        self.try_publish_source_color_management();
        self.wayland.state_revision = self.wayland.state_revision.saturating_add(1);
        if self.desktop_restored && self.wayland.desktop_error.is_none() {
            self.reconcile_active_desktop_state()
                .context("migrate desktop state after output topology change")?;
        }
        info!(
            event = "output_layout_changed",
            outputs = self.surface_count(),
            requested = honored,
            bounds = ?output_bounds(&self.model.outputs())
        );
        Ok(())
    }

    fn requested_layout(&self, keys: &[OutputKey], _sizes: &[(i32, i32)]) -> Option<Vec<Rect>> {
        let mut requested = Vec::with_capacity(keys.len());
        for key in keys.iter().copied() {
            let surface = self.surface(key)?;
            let (x, y) = surface.position?;
            requested.push(DisplayConfiguration {
                adaptive_sync: surface.adaptive_sync.preference(),
                enabled: true,
                orientation: surface.orientation,
                mirror_of: surface.mirror_of.clone(),
                name: surface.output.name(),
                x,
                y,
                mode: display_mode_of(&surface.mode),
                scale_percent: surface.scale_percent,
                primary: surface.primary,
            });
        }
        let inventory = self.display_inventory();
        if inventory.len() != requested.len() {
            return None;
        }
        // The remembered positions are only trusted as geometry: which display
        // is primary is elected separately and must not veto a valid layout.
        let mut checked = requested.clone();
        for (index, display) in checked.iter_mut().enumerate() {
            display.primary = index == 0;
        }
        let rectangles = match validate_display_configuration(&inventory, &checked) {
            Ok(rectangles) => rectangles,
            Err(error) => {
                info!(
                    event = "requested_output_layout_dropped",
                    reason = %format_args!("{error:#}")
                );
                return None;
            }
        };
        Some(rectangles)
    }

    fn elect_primary_display(&self, keys: &[OutputKey]) -> usize {
        keys.iter()
            .copied()
            .position(|key| self.surface(key).is_some_and(|surface| surface.primary))
            .unwrap_or(0)
    }

    pub(super) fn apply_display_configuration(
        &mut self,
        requested: &[DisplayConfiguration],
    ) -> Result<()> {
        let inventory = self.connected_display_inventory();
        validate_display_configuration(&inventory, requested)
            .context("validate the requested display configuration against connected hardware")?;
        let colors = self.wayland.desktop_appearance.output_colors.clone();
        self.prepare_output_colors(&colors, Some(requested))?;
        self.apply_output_enablement(requested)?;
        // Enable re-reads real connector modes before creating its native
        // resource. A swap between validation and allocation must roll back,
        // never reach the mode lookup under stale inventory assumptions.
        validate_display_configuration(&self.connected_display_inventory(), requested)
            .context("display capabilities changed while enabling scanout")?;
        let keys = self.sorted_surface_keys();
        let inventory = self.display_inventory();
        let mut modesets = Vec::new();
        for (key, known) in keys.iter().copied().zip(inventory.iter()) {
            let slot = requested
                .iter()
                .find(|display| display.name == known.name)
                .expect("a validated configuration covers every connected display");
            let surface = self
                .surface_mut(key)
                .expect("the inventory was built from these surfaces");
            surface.scale_percent = slot.scale_percent;
            surface.orientation = slot.orientation;
            surface.mirror_of.clone_from(&slot.mirror_of);
            surface.primary = slot.primary;
            surface.position = Some((slot.x, slot.y));
            surface.adaptive_sync.set_preference(slot.adaptive_sync);
            if display_mode_of(&surface.mode) != slot.mode {
                let drm_mode = *surface
                    .modes
                    .iter()
                    .find(|candidate| display_mode_of(candidate) == slot.mode)
                    .expect("a validated configuration only names advertised modes");
                modesets.push((key, drm_mode));
            }
        }
        // The layout is rebuilt even when a modeset failed, so the desktop's
        // geometry always describes the modes that are really scanning out.
        // The modeset's own error is the more informative one, so it wins.
        let modeset = self.apply_display_modes(&modesets);
        for key in keys {
            let surface = self.surface_mut(key).expect("known output");
            if oriented_display_size(
                display_mode_of(&surface.mode),
                surface.scale_percent,
                surface.orientation,
            )
            .is_none()
            {
                surface.scale_percent = 100;
            }
        }
        let rebuild = self.rebuild_output_layout();
        modeset.and(rebuild)
    }

    /// Writes the durable desktop store and logs errors without ending the session; keeping the
    /// desktop alive with an unsaved arrangement beats terminating on disk failure.
    pub(super) fn persist_desktop_store_for_response(
        &self,
        what: &str,
        preferences: &mut PreparedPreferenceWrite,
        trigger: PreferenceWriteTrigger,
    ) {
        let _span = performance::span(Phase::StorePersist);
        self.report_desktop_store_result(
            what,
            preferences.save(
                &self.desktop_store,
                trigger,
                self.display_trial.is_none() && self.display_save.is_none(),
            ),
        );
    }

    fn report_desktop_store_result(&self, what: &str, result: Result<()>) {
        if let Err(error) = result {
            error!(
                event = "desktop_store_write_failed",
                path = %self.desktop_store.path.display(),
                what,
                error = %format_args!("{error:#}"),
                "the session keeps this change; the next one will not see it"
            );
        }
    }

    fn apply_display_modes(&mut self, modesets: &[(OutputKey, DrmMode)]) -> Result<()> {
        let started = crate::clock::measurement();
        let mut failure = None;
        // The index is read by the fault-injection build alone, which fails
        // the second output's modeset on request.
        #[allow(clippy::unused_enumerate_index)]
        for (_index, (key, drm_mode)) in modesets.iter().copied().enumerate() {
            #[cfg(feature = "fault-injection")]
            if _index == 1
                && self.display_trial.is_some()
                && self.application_session.injected_fault().as_deref()
                    == Some("display-modeset-after-first")
            {
                bail!("injected second-output modeset failure after the first output changed");
            }
            let surface = match key {
                OutputKey::Kms(node, crtc) => {
                    let device = self
                        .devices
                        .get_mut(&node)
                        .with_context(|| format!("set a mode on unknown DRM device {node:?}"))?;
                    let surface = device.surfaces.get_mut(&crtc).with_context(|| {
                        format!("set a mode on unknown output {node:?}/{crtc:?}")
                    })?;
                    let name = surface.output.name();
                    if let Err(error) = surface
                        .managed()
                        .use_mode::<GlesRenderer, SeedDeskRenderElement>(
                            drm_mode,
                            &mut device.renderer,
                            &DrmOutputRenderElements::default(),
                        )
                        .map_err(|error| anyhow!("{error}"))
                        .with_context(|| format!("scan out a new mode on {name}"))
                    {
                        failure.get_or_insert(error);
                        continue;
                    }
                    surface
                }
                // A virtual display scans nothing out, so its mode is simply
                // the one it now reports.
                #[cfg(test)]
                OutputKey::Virtual(index) => self
                    .virtual_outputs
                    .get_mut(&index)
                    .with_context(|| format!("set a mode on unknown output {key:?}"))?,
            };
            let name = surface.output.name();
            surface.mode = drm_mode;
            surface
                .output
                .change_current_state(Some(OutputMode::from(drm_mode)), None, None, None);
            // A modeset replaces the scanout buffers, so nothing on screen
            // survives it and the whole display has to be drawn again.
            surface.flip.damaged();
            if let Some(cursor_lut) = surface.cursor_lut_mut() {
                cursor_lut.invalidate();
            }
            // The refresh period this display's cadence is counted in has just
            // changed, so the gap across the modeset belongs to neither mode.
            surface.flip_cadence.interrupted();
            // A new mode can accept adaptive sync a previous one refused, and
            // the modeset may have reset what the hardware held.
            surface.adaptive_sync.reset();
            surface.reset_jit_vblank();
            // Likewise a daemon swapchain KMS refused in the old mode.
            if let Some(state) = surface.daemon_scanout_mut() {
                state.forget_scanout_proofs();
            }
            let (width, height) = drm_mode.size();
            info!(
                event = "output_mode_changed",
                output = %name,
                width,
                height,
                refresh_mhz = OutputMode::from(drm_mode).refresh
            );
        }
        // A modeset runs on the loop thread and holds everything else while it
        // does; how long the whole set took is what a stalled trial is read by.
        info!(
            event = "display_modes_applied",
            outputs = modesets.len(),
            millis = crate::clock::measured_since(started).as_millis(),
            failed = failure.is_some()
        );
        failure.map_or(Ok(()), Err)
    }

    /// Returns the kernel's active VT; under #[cfg(test)] headless sessions own no VT and query the
    /// test harness instead.
    pub(super) fn active_vt(&self) -> Option<i32> {
        #[cfg(test)]
        if let Some(harness) = &self.application_session.harness {
            return Some(harness.active_vt());
        }
        kernel_active_vt()
    }

    pub(super) fn activate_session(&mut self) {
        if self.seat_lost_at.is_some() {
            self.maintain_lost_seat();
            return;
        }
        match self.active_vt() {
            Some(vt) if vt == compositor_vt() => {}
            Some(active_vt) => {
                warn!(
                    event = "stale_session_activation_ignored",
                    active_vt,
                    "libseat reported activation while the kernel still names another VT"
                );
                self.rollback_session_activation();
                return;
            }
            None => {
                self.rollback_session_activation();
                error!(
                    event = "session_activation_failed",
                    stage = "verify_kernel_vt_before_activation",
                    "cannot prove that VT9 is active"
                );
                self.running.store(false, Ordering::SeqCst);
                return;
            }
        }

        if self.input_suspended {
            if let Err(error) = self.input.resume(&mut self.session) {
                self.finish_session_activation_failure("resume_libinput", format!("{error:#}"));
                return;
            }
            self.input_suspended = false;
        }
        if let Err(error) = self.activate_graphics() {
            self.finish_session_activation_failure("activate_graphics", format!("{error:#}"));
            return;
        }

        if !self.confirm_activation_still_on_session_vt("commit_graphics_activation") {
            return;
        }
        self.model.activate();
        if !self.desktop_restored {
            if let Err(error) = self.synchronize_active_desktop() {
                self.finish_session_activation_failure(
                    "restore_initial_desktop",
                    format!("{error:#}"),
                );
                return;
            }
        }
        if !self.commit_session_activation("publish_session_activation") {
            return;
        }
        // Reconcile declared raw HID products that arrived while inactive.
        // Sound/render nodes require no refresh: host group access lasts.
        self.refresh_session_hid_access();
        info!(
            event = "session_activated",
            initial = false,
            devices = self.devices.len(),
            outputs = self.surface_count()
        );
        // Whatever KMS accepted or refused before the VT switch is unknown now.
        self.forget_daemon_scanout_proofs();
        self.redraw_all();
    }

    fn confirm_activation_still_on_session_vt(&mut self, stage: &'static str) -> bool {
        match self.active_vt() {
            Some(vt) if vt == compositor_vt() => true,
            Some(active_vt) => {
                self.rollback_session_activation();
                warn!(
                    event = "session_activation_interrupted",
                    stage,
                    active_vt,
                    "the kernel left VT9 during activation; resources were returned to the paused state"
                );
                false
            }
            None => {
                self.rollback_session_activation();
                error!(
                    event = "session_activation_failed",
                    stage, "cannot verify the active VT after partially activating resources"
                );
                self.running.store(false, Ordering::SeqCst);
                false
            }
        }
    }

    fn commit_session_activation(&mut self, stage: &'static str) -> bool {
        let active_vt = self.active_vt();
        if self
            .render_submission
            .complete_session_activation(active_vt)
        {
            return true;
        }

        self.rollback_session_activation();
        match active_vt {
            Some(active_vt) => {
                warn!(
                    event = "session_activation_interrupted",
                    stage,
                    active_vt,
                    "the kernel left VT9 before activation could be published; resources were returned to the paused state"
                );
            }
            None => {
                error!(
                    event = "session_activation_failed",
                    stage, "cannot verify the active VT before publishing activation"
                );
                self.running.store(false, Ordering::SeqCst);
            }
        }
        false
    }

    pub(super) fn handle_session_event(&mut self, event: SessionEvent) {
        match event {
            SessionEvent::PauseSession => self.pause_session(),
            SessionEvent::ActivateSession => self.activate_session(),
            SessionEvent::SessionLost { errno } => self.session_authority_failed(errno),
        }
    }

    fn session_authority_failed(&mut self, errno: i32) {
        self.seat_lost_at
            .get_or_insert_with(crate::clock::behaviour);
        self.power.set_active(false);
        self.finish_session_activation_failure(
            "seat_authority",
            io::Error::from_raw_os_error(errno).to_string(),
        );
    }

    /// libseat removed its notifier, so poll the kernel VT without taking a new seat and tear down
    /// on VT return, unreadable VT, or after 30s while a foreign desktop keeps its devices.
    pub(super) fn maintain_lost_seat(&mut self) {
        let Some(lost_at) = self.seat_lost_at else {
            return;
        };
        let active_vt = self.active_vt();
        if active_vt.is_none_or(|vt| vt == compositor_vt())
            || crate::clock::behaviour().saturating_duration_since(lost_at)
                >= Duration::from_secs(30)
        {
            error!(
                event = "lost_seat_session_ending",
                ?active_vt,
                "ending the session after its seat authority was lost"
            );
            self.running.store(false, Ordering::SeqCst);
        }
    }

    fn finish_session_activation_failure(&mut self, stage: &'static str, failure: String) {
        let active_vt = self.active_vt();
        self.rollback_session_activation();
        if let Some(active_vt) = active_vt.filter(|vt| *vt != compositor_vt()) {
            warn!(
                event = "session_activation_interrupted",
                stage,
                active_vt,
                error = %failure,
                "activation failed after the kernel left VT9; resources were returned to the paused state"
            );
        } else {
            error!(
                event = "session_activation_failed",
                stage,
                ?active_vt,
                error = %failure
            );
            self.running.store(false, Ordering::SeqCst);
        }
    }

    fn activate_graphics(&mut self) -> Result<()> {
        self.activate_graphics_with(
            Self::refresh_rendering_policy,
            Self::activate_open_drm_devices,
            Self::activation_discovery_targets,
            Self::apply_activation_discovery_target,
            Self::restore_stored_output_enablement,
        )
    }

    pub(super) fn activate_graphics_with<T>(
        &mut self,
        refresh_policy: impl FnOnce(&mut Self) -> Result<bool>,
        activate_devices: impl FnOnce(&mut Self) -> Result<()>,
        discovery_targets: impl FnOnce(&Self) -> Vec<T>,
        apply_target: impl FnMut(&mut Self, T) -> Result<()>,
        restore_enablement: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let mut discovery_failures = Vec::new();
        let policy_rebuilt = match refresh_policy(self) {
            Ok(rebuilt) => rebuilt,
            Err(error) => {
                discovery_failures.push(format!("{error:#}"));
                true
            }
        };
        // DRM master activation and protected-state clears remain strictly
        // fatal so the session never resumes with unactivated devices or
        // unprotected framebuffer contents.
        activate_devices(self)?;
        if !policy_rebuilt {
            let targets = discovery_targets(self);
            if let Err(error) = self.apply_connector_changes(targets, apply_target) {
                discovery_failures.push(format!("{error:#}"));
            }
        }
        #[cfg(test)]
        for surface in self.virtual_outputs.values_mut() {
            // Virtual activation models a successful native baseline reset.
            // Pause must still discard that proof, just like a real device.
            surface.sdr_baseline_owned = true;
        }
        if let Err(error) = restore_enablement(self) {
            discovery_failures.push(format!("{error:#}"));
        }
        self.restore_stored_display_layout();
        self.rebuild_output_layout()?;
        if !discovery_failures.is_empty() {
            self.report_topology_failure(&anyhow!("{}", discovery_failures.join("; ")));
        }
        // Rebuild establishes the final resumed output lifetimes. Its queued
        // answer must finish before rollback selects accepted color resources;
        // otherwise an intermediate target can arrive after the next lifetime.
        self.finish_outstanding_desktop_work();
        self.maintain_display_trial();
        if self.surface_count() == 0 {
            warn!(
                event = "active_without_outputs",
                "waiting for a monitor to be connected"
            );
        }
        Ok(())
    }

    fn activate_open_drm_devices(&mut self) -> Result<()> {
        for device in self.devices.values_mut() {
            device
                .manager
                .activate(true)
                .with_context(|| format!("activate DRM device {}", device.path.display()))?;
            // activate(true) disabled the connectors and reset managed queues;
            // establish the baseline before any new frame can be submitted.
            for (crtc, surface) in &mut device.surfaces {
                let connector = match &surface.backing {
                    OutputBacking::Kms { connector, .. } => *connector,
                    #[cfg(test)]
                    OutputBacking::Virtual => unreachable!("KMS device contains a virtual output"),
                };
                // The baseline below turns adaptive sync off behind Smithay's
                // back; the next frame states it again.
                surface.adaptive_sync.reset();
                surface.reset_jit_vblank();
                surface.sdr_baseline_owned = match establish_sdr_baseline(
                    device.manager.device(),
                    connector,
                    *crtc,
                ) {
                    Ok(()) => true,
                    Err(error) => {
                        warn!(event="native_sdr_resume_unavailable", error=%format_args!("{error:#}"));
                        false
                    }
                };
            }
            if self.wayland.desktop_power.display_power
                == crate::desktop_protocol::DisplayPower::Off
                || self.wayland.desktop_power.lock_required
            {
                for surface in device.surfaces.values_mut() {
                    surface
                        .managed()
                        .with_compositor(|compositor| compositor.clear())
                        .context("retain the protected display state during VT activation")?;
                    abandon_surface_frame(surface);
                }
            }
        }
        Ok(())
    }

    fn activation_discovery_targets(&self) -> Vec<ActivationDiscoveryTarget> {
        let mut targets: Vec<ActivationDiscoveryTarget> = self
            .sorted_device_nodes()
            .into_iter()
            .map(ActivationDiscoveryTarget::ScanDevice)
            .collect();
        let mut missing = self
            .device_paths
            .values()
            .filter(|path| {
                has_connected_connector(path)
                    && !self.devices.values().any(|device| device.path == **path)
            })
            .cloned()
            .collect::<Vec<_>>();
        missing.sort();
        targets.extend(
            missing
                .into_iter()
                .map(ActivationDiscoveryTarget::EnsureDevice),
        );
        targets
    }

    fn apply_activation_discovery_target(
        &mut self,
        target: ActivationDiscoveryTarget,
    ) -> Result<()> {
        match target {
            ActivationDiscoveryTarget::ScanDevice(node) => self.scan_connectors(node),
            ActivationDiscoveryTarget::EnsureDevice(path) => {
                self.ensure_graphics_device(&path).map(|_| ())
            }
        }
    }

    pub(super) fn pause_session(&mut self) {
        self.cancel_direct_input(
            None,
            crate::desktop_protocol::InputCancelReason::SessionSuspended,
        );
        self.retire_virtual_input();
        self.invalidate_display_trial();
        self.power.set_active(false);
        self.rollback_session_activation();
        info!(event = "session_paused");
    }

    fn rollback_session_activation(&mut self) {
        self.wayland.stop_keyboard_delivery(true, true);
        if !self.input_suspended && self.desktop_restored && self.wayland.desktop_error.is_none() {
            // Synchronous suspend boundary: visible-session capabilities must disappear while
            // renderer objects and desktop state still exist to validate the generation's answer.
            self.dispatch_desktop_event(DesktopEvent::SessionSuspending);
        }
        // Security boundary: revoke portal descriptors and stop captures before releasing DRM/input
        // so returning to the VT cannot revive stale pre-blackout frames without fresh consent.
        self.revoke_all_service_sockets();
        self.stop_all_service_captures();
        // Wait for the pointer thread to release every device even if libseat lost its notifier or
        // did not ack, since the console may already belong to another session.
        if let Err(error) = self.input.suspend(&mut self.session) {
            error!(
                event = "input_suspend_failed",
                error = %format_args!("{error:#}"),
                "the pointer input thread did not confirm that it released its devices"
            );
            self.running.store(false, Ordering::SeqCst);
        }
        self.input_suspended = true;
        // Clear held pointer buttons on suspend: libinput misses releases while inactive, which
        // would otherwise leave stuck buttons across VT switches.
        self.wayland.pressed_pointer_buttons.clear();
        self.suspend_worlds();
        self.wayland.held_pointer_presses.clear();
        self.wayland.kept_pointer_click = None;
        self.wayland.pressed_pointer_origin = None;
        self.wayland.modal_pointer_buttons.clear();
        self.wayland.triggered_pointer_buttons.clear();
        if let Some(time) = self.wayland.pointer_swipe_routed.take() {
            let pointer = self.wayland.pointer.clone();
            pointer.gesture_swipe_end(
                &mut self.wayland,
                &SeatGestureSwipeEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled: true,
                },
            );
        }
        if let Some(time) = self.wayland.pointer_pinch_routed.take() {
            let pointer = self.wayland.pointer.clone();
            pointer.gesture_pinch_end(
                &mut self.wayland,
                &SeatGesturePinchEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled: true,
                },
            );
        }
        self.cancel_direct_input(
            None,
            crate::desktop_protocol::InputCancelReason::SessionSuspended,
        );
        for device in self.devices.values_mut() {
            for surface in device.surfaces.values_mut() {
                // Drop pending flip state on VT release: the vblank for an in-flight flip is lost
                // across suspend, and leaving it pending freezes the output for the rest of the
                // session.
                surface.color_resume_inventory = Some(surface.inventory_entry());
                surface.output_color.interrupted();
                surface.sdr_baseline_owned = false;
                surface.reset_jit_vblank();
                if let Some(cursor_lut) = surface.cursor_lut_mut() {
                    cursor_lut.invalidate();
                }
                abandon_surface_frame(surface);
            }
            debug!(
                event = "device_cursor_lut_invalidated",
                hits = device.cursor_lut().cache_hits(),
                misses = device.cursor_lut().cache_misses(),
                identity_bypasses = device.cursor_lut().identity_bypasses(),
                color_active = device
                    .cursor_lut()
                    .cached_color_key()
                    .is_some_and(|key| key.active),
                "invalidated device cursor LUT cache on session pause"
            );
            device.cursor_lut_mut().invalidate();
            device.manager.pause();
        }
        #[cfg(test)]
        for surface in self.virtual_outputs.values_mut() {
            surface.color_resume_inventory = Some(surface.inventory_entry());
            surface.output_color.interrupted();
            surface.sdr_baseline_owned = false;
            surface.frame_observation.invalidate();
        }
        self.model.deactivate();
        self.render_submission.mark_session_inactive();
    }

    pub(super) fn process_udev(&mut self, event: UdevEvent) {
        let result = match event {
            UdevEvent::Added { device_id, path } => {
                info!(event = "drm_device_discovered", ?device_id, path = %path.display());
                self.device_paths.insert(device_id, path);
                self.refresh_graphics_device(device_id)
            }
            UdevEvent::Changed { device_id } => self.refresh_graphics_device(device_id),
            UdevEvent::Removed { device_id } => self.remove_graphics_device(device_id),
        };
        self.finish_udev_change(result);
    }

    pub(super) fn finish_udev_change(&mut self, result: Result<()>) {
        if let Err(error) = result {
            self.report_topology_failure(&error);
            // Discovery may have applied partial removals/additions before failing; reconcile
            // surviving resources without ending the session.
            if let Err(error) = self.finish_topology_change() {
                self.report_topology_failure(&error);
            }
        }
    }

    fn refresh_graphics_device(&mut self, device_id: libc::dev_t) -> Result<()> {
        if self.model.session() != crate::model::SessionState::Active {
            debug!(event = "drm_change_deferred", ?device_id);
            return Ok(());
        }
        if self.refresh_rendering_policy()? {
            return self.finish_topology_change();
        }
        if let Some(node) = self
            .devices
            .keys()
            .copied()
            .find(|node| node.dev_id() == device_id)
        {
            self.scan_connectors(node)?;
        } else if let Some(path) = self.device_paths.get(&device_id).cloned() {
            self.ensure_graphics_device(&path)?;
        }
        self.finish_topology_change()
    }

    fn refresh_rendering_policy(&mut self) -> Result<bool> {
        if !self.gpu_policy.refresh() {
            return Ok(false);
        }
        // A render-only GPU arrival/removal still changes where all outputs render; drain
        // output/renderer resources while keeping WaylandState clients and windows alive.
        self.withdraw_dmabuf_global();
        for (_, mut device) in self.devices.drain() {
            self.loop_handle.remove(device.event_source);
            if let Some((_, wake)) = device.render_daemon_wake.take() {
                self.loop_handle.remove(wake);
            }
            if let Some(token) = device.render_daemon_frame_wake.take() {
                self.loop_handle.remove(token);
            }
            if let Some(token) = device.world_wake_timer.take() {
                self.loop_handle.remove(token);
            }
            for surface in device.surfaces.values_mut() {
                surface.reset_jit_vblank();
                abandon_surface_frame(surface);
            }
            for surface in device.surfaces.into_values() {
                if let Some(global) = surface.global {
                    self.wayland.retire_color_tracked_output_global(global);
                }
            }
        }
        let mut paths = self.device_paths.values().cloned().collect::<Vec<_>>();
        paths.sort();
        // A new unusable GPU must not prevent the already usable cards from
        // being reconstructed after the rendering preference changed.
        let result = self.apply_connector_changes(paths, |runtime, path| {
            runtime.ensure_graphics_device(&path).map(|_| ())
        });
        self.reconcile_dmabuf_global();
        result.map(|()| true)
    }

    pub(super) fn ensure_graphics_device(&mut self, path: &Path) -> Result<Option<DrmNode>> {
        if !has_connected_connector(path) {
            return Ok(None);
        }
        let node = DrmNode::from_path(path)
            .with_context(|| format!("resolve hotplugged DRM node {}", path.display()))?;
        if self.devices.contains_key(&node) {
            return Ok(Some(node));
        }
        let mut candidates = self.gpu_policy.render_paths.clone();
        // DRM-only and software test devices may expose no Vulkan PCI identity.
        // Their connector-local renderer remains an explicit compatibility case.
        candidates.push(path.to_path_buf());
        let mut failures = Vec::new();
        for render_path in candidates {
            let result = self
                .session
                .libseat()
                .and_then(|session| create_device(&self.loop_handle, session, path, &render_path))
                .and_then(|mut device| {
                    device.raster_textures.gpu.prepare(
                        &mut device.renderer,
                        &self.wayland.desktop_appearance.gpu_scene,
                        Some(&self.wayland.desktop_appearance.gpu_scene),
                    )?;
                    self.devices.insert(node, device);
                    self.scan_connectors(node)
                });
            match result {
                Ok(()) => {
                    info!(event = "compositor_gpu_selected", scanout = ?node,
                        render = ?self.devices[&node].render_node.unwrap_or(node));
                    info!(event = "device_added", path = %path.display(), node = ?node, render_path = %render_path.display());
                    self.reconcile_dmabuf_global();
                    return Ok(Some(node));
                }
                Err(error) => {
                    warn!(event = "compositor_gpu_rejected", render_path = %render_path.display(), error = %format_args!("{error:#}"));
                    failures.push(format!("{}: {error:#}", render_path.display()));
                    self.disabled_outputs.retain(|_, disabled| {
                        !matches!(disabled.connection, DisabledConnection::Kms { node: owned, .. } if owned == node)
                    });
                    if let Some(mut device) = self.devices.remove(&node) {
                        self.loop_handle.remove(device.event_source);
                        if let Some((_, wake)) = device.render_daemon_wake.take() {
                            self.loop_handle.remove(wake);
                        }
                        if let Some(token) = device.render_daemon_frame_wake.take() {
                            self.loop_handle.remove(token);
                        }
                        if let Some(token) = device.world_wake_timer.take() {
                            self.loop_handle.remove(token);
                        }
                        for surface in device.surfaces.into_values() {
                            if let Some(global) = surface.global {
                                self.wayland.retire_color_tracked_output_global(global);
                            }
                        }
                    }
                }
            }
        }
        bail!(
            "no rendering device can drive {}: {}",
            path.display(),
            failures.join("; ")
        );
    }

    /// Keeps zwp_linux_dmabuf_v1 advertised only for an active device whose renderer can import the
    /// advertised formats (otherwise clients draw nothing instead of falling back to SHM); if only
    /// the scanout node changes with identical render node and formats, retains
    /// DmabufGlobal/DrmSyncobjState and updates dmabuf_device.
    pub(super) fn reconcile_dmabuf_global(&mut self) {
        let advertisable = self.advertisable_render_device();
        let mut next_device = advertisable.as_ref().map(|(node, _, _)| *node);
        let offer_input =
            advertisable.map(|(node, offer, formats)| (node.dev_id(), offer, formats));
        self.reconcile_dmabuf_offer(
            offer_input,
            |runtime, _scanout_dev_id, retained| {
                let previous = runtime.wayland.dmabuf_device;
                runtime.wayland.dmabuf_device = next_device.take();
                if retained && previous != runtime.wayland.dmabuf_device {
                    info!(
                        event = "dmabuf_global_retained",
                        ?previous,
                        node = ?runtime.wayland.dmabuf_device,
                        render_node = ?runtime.wayland.dmabuf_offer.as_ref().map(|offer| offer.render_node),
                        formats = runtime.wayland.dmabuf_offer.as_ref().map_or(0, |offer| offer.formats.len())
                    );
                }
            },
            |runtime| {
                if let Some(node) = runtime.wayland.dmabuf_device {
                    runtime.publish_explicit_sync_global(node);
                }
            },
        );
    }

    pub(super) fn reconcile_dmabuf_offer<F>(
        &mut self,
        advertisable: Option<(libc::dev_t, DmabufOffer, F)>,
        update_device: impl FnOnce(&mut Self, libc::dev_t, bool),
        publish_explicit_sync: impl FnOnce(&mut Self),
    ) where
        F: IntoIterator<Item = smithay::backend::allocator::Format>,
    {
        let Some((scanout_dev_id, offer, formats)) = advertisable else {
            self.withdraw_dmabuf_global();
            info!(
                event = "dmabuf_global_declined",
                devices = self.devices.len(),
                "clients are not told which device to draw on and fall back to software"
            );
            return;
        };
        if self.wayland.dmabuf_global.is_some()
            && self.wayland.dmabuf_offer.as_ref() == Some(&offer)
        {
            update_device(self, scanout_dev_id, true);
            return;
        }
        if let Some(global) = self.wayland.dmabuf_global.as_ref().filter(|_| {
            self.wayland
                .dmabuf_offer
                .as_ref()
                .is_some_and(|current| current.same_buffers(&offer))
        }) {
            // Only the preference moved: every client keeps its global and
            // the buffers it made, and is told which to make next.
            let formats: Vec<_> = formats.into_iter().collect();
            match dmabuf_feedback(&offer, formats.iter().copied())
                .and_then(|feedback| Ok((feedback, x_server_dmabuf_feedback(&offer, &formats)?)))
            {
                Ok((feedback, x_feedback)) => {
                    self.wayland.dmabuf.set_default_feedback(global, &feedback);
                    self.state_x_server_dmabuf_feedback(&x_feedback);
                    info!(
                        event = "dmabuf_feedback_preference_changed",
                        render_node = offer.render_node,
                        formats = offer.formats.len(),
                        preferred = offer.preferred.len()
                    );
                    self.wayland.dmabuf_offer = Some(offer);
                }
                Err(error) => warn!(
                    event = "dmabuf_feedback_failed",
                    render_node = offer.render_node,
                    %error,
                    "clients keep the preference they were told before"
                ),
            }
            update_device(self, scanout_dev_id, true);
            return;
        }
        self.withdraw_dmabuf_global();
        let render_node = offer.render_node;
        let format_count = offer.formats.len();
        let formats: Vec<_> = formats.into_iter().collect();
        let (feedback, x_feedback) = match dmabuf_feedback(&offer, formats.iter().copied())
            .and_then(|feedback| Ok((feedback, x_server_dmabuf_feedback(&offer, &formats)?)))
        {
            Ok(feedback) => feedback,
            Err(error) => {
                warn!(
                    event = "dmabuf_feedback_failed",
                    render_node,
                    %error,
                    "clients are not told which device to draw on and fall back to software"
                );
                return;
            }
        };
        let global = self
            .wayland
            .dmabuf
            .create_global_with_filter_and_default_feedback::<WaylandState, _>(
                &self.wayland.display_handle,
                &feedback,
                |client| !is_x_server(client),
            );
        // Made with every format the broker imports, so a buffer an X program
        // allocated before its server heard of fewer is still taken, and told
        // at once which to allocate.
        let x_global = self
            .wayland
            .dmabuf
            .create_global_with_filter_and_default_feedback::<WaylandState, _>(
                &self.wayland.display_handle,
                &feedback,
                is_x_server,
            );
        self.wayland.dmabuf_global = Some(global);
        self.wayland.x_dmabuf_global = Some(x_global);
        self.wayland.dmabuf_offer = Some(offer);
        self.state_x_server_dmabuf_feedback(&x_feedback);
        update_device(self, scanout_dev_id, false);
        info!(
            event = "dmabuf_global_published",
            node = ?self.wayland.dmabuf_device,
            render_node,
            formats = format_count,
            preferred = self.wayland.dmabuf_offer.as_ref().map_or(0, |offer| offer.preferred.len())
        );
        publish_explicit_sync(self);
    }

    /// Restates feedback on X servers and existing X windows so windows mapped before the render
    /// daemon was ready reallocate onto daemon-importable buffers.
    fn state_x_server_dmabuf_feedback(
        &mut self,
        feedback: &smithay::wayland::dmabuf::DmabufFeedback,
    ) {
        let Some(global) = self.wayland.x_dmabuf_global.as_ref() else {
            return;
        };
        self.wayland.dmabuf.set_default_feedback(global, feedback);
        let override_redirect = self
            .wayland
            .xwayland
            .iter()
            .flat_map(|instance| &instance.override_redirect)
            .filter_map(X11Surface::wl_surface);
        let surfaces: Vec<_> = self
            .wayland
            .windows
            .iter()
            .filter_map(|window| window.shell.surface())
            .chain(override_redirect)
            .filter(|surface| surface.client().as_ref().is_some_and(is_x_server))
            .collect();
        for surface in surfaces {
            smithay::wayland::compositor::with_states(&surface, |states| {
                if let Some(state) =
                    smithay::wayland::dmabuf::SurfaceDmabufFeedbackState::from_states(states)
                {
                    state.set_feedback(feedback);
                }
            });
        }
    }

    /// Publishes explicit sync tied to the dmabuf offer's device; withheld when the kernel cannot
    /// wake on timeline points so clients do not hang waiting for signals and instead fall back to
    /// implicit fences.
    fn publish_explicit_sync_global(&mut self, node: DrmNode) {
        let Some(device) = self.devices.get(&node) else {
            return;
        };
        if !supports_syncobj_eventfd(&device.render_device_fd) {
            info!(
                event = "explicit_sync_global_declined",
                ?node,
                "clients cannot state when a buffer is drawn and are held on its implicit fences"
            );
            return;
        }
        self.wayland.explicit_sync = Some(DrmSyncobjState::new::<WaylandState>(
            &self.wayland.display_handle,
            device.render_device_fd.clone(),
        ));
        info!(event = "explicit_sync_global_published", ?node);
    }

    /// Returns the canonical advertisable render device and formats only when every output renderer
    /// imports the same buffers; incompatible multi-GPU setups fall back to the SHM bridge.
    fn advertisable_render_device(&self) -> Option<(DrmNode, DmabufOffer, FormatSet)> {
        let node = self.sorted_device_nodes().into_iter().next()?;
        let device = self.devices.get(&node)?;
        let render_node = device.render_node?;
        if self
            .devices
            .values()
            .any(|other| other.render_node != Some(render_node))
        {
            return None;
        }
        // A renderer that can import nothing has nothing to advertise, and
        // feedback listing no format is one no client can allocate against.
        let formats = device.renderer.dmabuf_formats();
        let offer = DmabufOffer::new(render_node.dev_id(), formats.iter().copied())?;
        // What the render daemon imports too goes first. Without a running
        // daemon the preference stands as it was, so a daemon restarting
        // does not send every client off to make new buffers twice.
        let preferred = match device
            .render_daemon()
            .and_then(rendering::daemon_host::RenderDaemonHost::active_capabilities)
        {
            Some(caps) => daemon_importable_client_formats(caps, &offer.formats),
            None => self
                .wayland
                .dmabuf_offer
                .as_ref()
                .filter(|current| current.same_buffers(&offer))
                .map(|current| current.preferred.clone())
                .unwrap_or_default(),
        };
        Some((node, offer.preferring(preferred), formats))
    }

    fn withdraw_dmabuf_global(&mut self) {
        // The sync offer goes first, and it goes whenever the buffers it
        // answers for do: a timeline imported on a device this session no
        // longer draws on can be waited on by nobody.
        if let Some(explicit_sync) = self.wayland.explicit_sync.take() {
            self.wayland
                .display_handle
                .remove_global::<WaylandState>(explicit_sync.into_global());
            info!(
                event = "explicit_sync_global_withdrawn",
                node = ?self.wayland.dmabuf_device
            );
        }
        if let Some(global) = self.wayland.dmabuf_global.take() {
            self.wayland
                .dmabuf
                .destroy_global::<WaylandState>(&self.wayland.display_handle, global);
            info!(
                event = "dmabuf_global_withdrawn",
                node = ?self.wayland.dmabuf_device
            );
        }
        if let Some(global) = self.wayland.x_dmabuf_global.take() {
            self.wayland
                .dmabuf
                .destroy_global::<WaylandState>(&self.wayland.display_handle, global);
        }
        self.wayland.dmabuf_device = None;
        self.wayland.dmabuf_offer = None;
        // Nothing will ever answer these now, and a notifier dropped unanswered
        // is a client left waiting on a buffer it can neither use nor discard.
        for (_, notifier) in std::mem::take(&mut self.wayland.pending_dmabuf_imports) {
            notifier.failed();
        }
    }

    /// Imports pending client dmabufs into the advertised renderer and fails any the renderer
    /// refuses immediately rather than accepting and silently skipping them on every frame.
    pub(super) fn import_pending_dmabufs(&mut self) {
        if self.wayland.pending_dmabuf_imports.is_empty() {
            return;
        }
        let mut renderer = self
            .wayland
            .dmabuf_device
            .and_then(|node| self.devices.get_mut(&node))
            .map(|device| &mut device.renderer);
        for (dmabuf, notifier) in std::mem::take(&mut self.wayland.pending_dmabuf_imports) {
            #[cfg(test)]
            if self.wayland.imports_every_dmabuf {
                let _ = notifier.successful::<WaylandState>();
                continue;
            }
            let Some(renderer) = renderer.as_deref_mut() else {
                notifier.failed();
                continue;
            };
            match renderer.import_dmabuf(&dmabuf, None) {
                // The texture is dropped, not kept: the renderer caches it
                // against the buffer, and this import exists to decide whether
                // the buffer can be read at all.
                Ok(_texture) => {
                    if let Err(error) = notifier.successful::<WaylandState>() {
                        debug!(event = "dmabuf_import_unclaimed", %error);
                    }
                }
                Err(error) => {
                    warn!(event = "dmabuf_import_rejected", %error);
                    notifier.failed();
                }
            }
        }
    }

    fn remove_graphics_device(&mut self, device_id: libc::dev_t) -> Result<()> {
        self.device_paths.remove(&device_id);
        let node = self
            .devices
            .keys()
            .copied()
            .find(|node| node.dev_id() == device_id);
        if let Some(node) = node {
            self.disabled_outputs
                .retain(|_, disabled| match disabled.connection {
                    DisabledConnection::Kms { node: owned, .. } => owned != node,
                    #[cfg(test)]
                    DisabledConnection::Virtual { .. } => true,
                });
            let mut device = self
                .devices
                .remove(&node)
                .context("DRM device disappeared during removal")?;
            self.loop_handle.remove(device.event_source);
            if let Some((_, wake)) = device.render_daemon_wake.take() {
                self.loop_handle.remove(wake);
            }
            if let Some(token) = device.render_daemon_frame_wake.take() {
                self.loop_handle.remove(token);
            }
            if let Some(token) = device.world_wake_timer.take() {
                self.loop_handle.remove(token);
            }
            for surface in device.surfaces.into_values() {
                if let Some(global) = surface.global {
                    self.wayland.retire_color_tracked_output_global(global);
                }
            }
            info!(event = "device_removed", ?node, path = %device.path.display());
        }
        let policy_result = if self.model.session() == crate::model::SessionState::Active {
            self.refresh_rendering_policy().map(|_| ())
        } else {
            Ok(())
        };
        self.reconcile_dmabuf_global();
        match policy_result {
            Ok(()) => self.finish_topology_change(),
            Err(error) => Err(error),
        }
    }

    pub(super) fn finish_topology_change(&mut self) -> Result<()> {
        self.invalidate_display_trial();
        let enabled = self.restore_stored_output_enablement();
        self.restore_stored_display_layout();
        let rebuilt = self.rebuild_output_layout();
        enabled.and(rebuilt)?;
        if self.surface_count() == 0 {
            warn!(
                event = "all_outputs_disconnected",
                "waiting for a monitor or GPU to be connected"
            );
        } else if self.render_submission.may_submit(&self.model) {
            self.redraw_all();
        }
        Ok(())
    }

    /// Reapplies kept connector layout preferences once hardware changes without altering saved
    /// preferences, restoring positions/mirrors on surviving connectors cleared by a temporary
    /// fallback.
    fn restore_stored_display_layout(&mut self) {
        // Rollback owns a pending trial's layout. Its exact snapshot must not
        // be replaced by an older stored choice during topology recovery.
        if self.display_trial.is_some() {
            return;
        }
        let inventory = self.connected_display_inventory();
        let mut requested = self.current_display_configuration();
        let mut remembered = false;
        for slot in &mut requested {
            if let Some(stored) = self.desktop_store.display(&slot.name) {
                remembered = true;
                slot.x = stored.x;
                slot.y = stored.y;
                slot.mirror_of.clone_from(&stored.mirror_of);
                slot.primary = stored.primary;
            }
            if !slot.enabled {
                slot.primary = false;
                slot.mirror_of = None;
            }
        }
        if !remembered {
            return;
        }
        // A missing primary is independent of otherwise usable geometry.
        // Modes, scales and orientations remain the live, independently
        // validated values rather than reintroducing an unsupported mode.
        let primary = requested
            .iter()
            .position(|slot| slot.enabled && slot.primary && slot.mirror_of.is_none())
            .or_else(|| {
                requested
                    .iter()
                    .position(|slot| slot.enabled && slot.mirror_of.is_none())
            });
        for (index, slot) in requested.iter_mut().enumerate() {
            slot.primary = Some(index) == primary;
        }
        if validate_display_configuration(&inventory, &requested).is_err() {
            return;
        }
        for key in self.sorted_surface_keys() {
            let surface = self.surface_mut(key).expect("known output");
            let slot = requested
                .iter()
                .find(|slot| slot.name == surface.output.name())
                .expect("validated configuration covers every output");
            surface.position = Some((slot.x, slot.y));
            surface.mirror_of.clone_from(&slot.mirror_of);
            surface.primary = slot.primary;
        }
    }

    pub(super) fn redraw_all(&mut self) {
        self.redraw_outputs(|_| true);
    }

    pub(super) fn redraw_outputs(&mut self, changed: impl FnMut(Rect) -> bool) {
        self.damage_outputs(changed);
        self.draw_damaged_outputs();
    }

    pub(super) fn damage_all_outputs(&mut self) {
        self.damage_outputs(|_| true);
    }

    /// Damaging an unchanged output queues no flip and gets no vblank throttling, so high-rate
    /// pointer events on one output would saturate the event loop recomposing another (e.g.
    /// text-heavy menus).
    pub(super) fn damage_outputs(&mut self, mut changed: impl FnMut(Rect) -> bool) {
        for device in self.devices.values_mut() {
            for surface in device.surfaces.values_mut() {
                if changed(surface.rectangle) {
                    surface.flip.damaged();
                }
            }
        }
        // A headless session's displays owe frames by the same rule, so its
        // tests can see which changes a display would be drawn again for.
        #[cfg(test)]
        for surface in self.virtual_outputs.values_mut() {
            if changed(surface.rectangle) {
                surface.flip.damaged();
            }
        }
    }

    /// Draws every output that owes a frame — including one that already held
    /// damage nothing drew yet, so a targeted redraw can only add work, never
    /// drop a deferred frame.
    pub(super) fn draw_damaged_outputs(&mut self) {
        let mut outputs = Vec::new();
        for (node, device) in &self.devices {
            for (crtc, surface) in &device.surfaces {
                if surface.flip.may_render() {
                    outputs.push((*node, *crtc));
                }
            }
        }
        for (node, crtc) in outputs {
            if !self.schedule_or_render(node, crtc, "render_failed") {
                break;
            }
        }
    }

    fn output_wants_vrr_or_tearing(&self, node: DrmNode, crtc: crtc::Handle) -> bool {
        let Some(surface) = self.surface(OutputKey::Kms(node, crtc)) else {
            return false;
        };
        if surface.adaptive_sync.active() {
            return true;
        }
        if self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive {
            return false;
        }
        let presentation = self.wayland.output_presentation(surface.rectangle);
        if presentation.tearing
            && matches!(
                &surface.backing,
                OutputBacking::Kms { managed, .. }
                    if managed.with_compositor(|compositor| compositor.tearing_available())
            )
        {
            return true;
        }
        if presentation.immersive {
            let output_name = surface.output.name();
            let independent = surface.mirror_of.is_none()
                && !self.devices.values().any(|device| {
                    device
                        .surfaces
                        .values()
                        .any(|other| other.mirror_of.as_deref() == Some(output_name.as_str()))
                });
            if surface
                .adaptive_sync
                .wanted(surface.adaptive_sync_advertised(), independent, true)
            {
                return true;
            }
        }
        false
    }

    pub(in crate::compositor) fn attach_render_daemon(
        &mut self,
        node: DrmNode,
        daemon: rendering::daemon_host::RenderDaemonHost,
    ) -> bool {
        let Some(device) = self.devices.get_mut(&node) else {
            return false;
        };
        device.attach_render_daemon(daemon);
        true
    }

    pub(in crate::compositor) fn render_daemon_mut(
        &mut self,
        node: DrmNode,
    ) -> Option<&mut rendering::daemon_host::RenderDaemonHost> {
        self.devices
            .get_mut(&node)
            .and_then(DeviceRuntime::render_daemon_mut)
    }

    pub(in crate::compositor) fn cursor_lut_mut(
        &mut self,
        key: OutputKey,
    ) -> Option<&mut rendering::cursor_lut::CursorLutCache> {
        self.surface_mut(key)
            .and_then(SurfaceRuntime::cursor_lut_mut)
    }

    fn undriven_reason(&self, node: DrmNode, crtc: crtc::Handle) -> Option<BrokerFrameReason> {
        if !self.render_daemon_drives_kms_scanout(node, crtc) {
            let refused = self
                .surface(OutputKey::Kms(node, crtc))
                .and_then(SurfaceRuntime::daemon_scanout)
                .is_some_and(|state| state.failed_generation.is_some());
            return Some(if refused {
                BrokerFrameReason::SwapchainRefused
            } else {
                BrokerFrameReason::NotScannedOut
            });
        }
        if self
            .wayland
            .desktop_appearance
            .gpu_scene
            .retained_scene
            .is_none()
        {
            return Some(BrokerFrameReason::NoScene);
        }
        let runnable = self
            .devices
            .get(&node)
            .is_some_and(|device| device.render_daemon().is_some())
            || self.active_renderer_executable().is_file();
        (!runnable).then_some(BrokerFrameReason::DaemonUnavailable)
    }

    /// Whether `(node, crtc)` scans out the render daemon's swapchain, so that
    /// handing it the retained scene is the frame rather than a second copy of
    /// the one the broker's own renderer draws.
    pub(in crate::compositor) fn render_daemon_drives_kms_scanout(
        &self,
        node: DrmNode,
        crtc: crtc::Handle,
    ) -> bool {
        let Some(device) = self.devices.get(&node) else {
            return false;
        };
        let generation = device
            .render_daemon()
            .and_then(|daemon| daemon.swapchain_generation(u32::from(crtc)));
        // A swapchain KMS refused is never offered again, so its display is
        // the broker's to draw, over the daemon's background at most.
        let kms_output = device.surfaces.get(&crtc).is_some_and(|surface| {
            matches!(surface.backing, OutputBacking::Kms { .. })
                && surface.daemon_scanout().is_none_or(|state| {
                    state.failed_generation.is_none() || state.failed_generation != generation
                })
        });
        render_daemon_drives_output(render_daemon_kms_scanout_wired(), kms_output)
    }

    /// Whether `(node, crtc)` shows what the render daemon draws: its own
    /// frames, or on a display whose swapchain KMS refused, the background
    /// behind the broker's.
    fn render_daemon_draws_for(&self, node: DrmNode, crtc: crtc::Handle) -> bool {
        self.render_daemon_drives_kms_scanout(node, crtc)
            || self
                .devices
                .get(&node)
                .and_then(DeviceRuntime::render_daemon)
                .is_some_and(|daemon| daemon.drew_output(u32::from(crtc)))
    }

    fn any_output_driven_by_daemon(&self, node: DrmNode) -> bool {
        self.devices.get(&node).is_some_and(|device| {
            device
                .surfaces
                .keys()
                .any(|&crtc| self.render_daemon_draws_for(node, crtc))
        })
    }

    pub(in crate::compositor) fn direct_scanout_bypass_for_output(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        single_fullscreen_surface: bool,
        surface_opaque: bool,
        scanout_plane_compatible: bool,
        has_overlay_elements: bool,
    ) -> bool {
        let Some(rectangle) = self
            .surface(OutputKey::Kms(node, crtc))
            .map(|surface| surface.rectangle)
        else {
            return false;
        };
        let exclusive_plane_active =
            self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive;
        let presentation = if exclusive_plane_active {
            OutputPresentation::default()
        } else {
            self.wayland.output_presentation(rectangle)
        };
        let magnification_active =
            self.wayland.desktop_appearance.zoom_percent.unwrap_or(100) > 100;
        let effects_disabled = self.effects_disabled;
        let effect = self.wayland.desktop_appearance.gpu_scene.effect.as_ref();
        let Some(surface) = self
            .devices
            .get_mut(&node)
            .and_then(|device| device.surfaces.get_mut(&crtc))
        else {
            return false;
        };
        let tearing_active = presentation.tearing
            && matches!(
                &surface.backing,
                OutputBacking::Kms { managed, .. }
                    if managed.with_compositor(|compositor| compositor.tearing_available())
            );
        let screen_effect_active =
            !effects_disabled && !exclusive_plane_active && surface.effect_watchdog.enabled(effect);
        let output_color_requires_composition =
            rendering::managed::active() || surface.output_color.prepared.is_some();
        let mirrored_or_incompatible_transform =
            surface.mirror_of.is_some() || surface.orientation != DisplayOrientation::Landscape;

        let candidate = rendering::daemon_host::DirectScanoutCandidate {
            exclusive_plane_active,
            single_fullscreen_surface,
            surface_opaque,
            scanout_plane_compatible,
            has_overlay_elements,
            magnification_active,
            screen_effect_active,
            output_color_requires_composition,
            mirrored_or_incompatible_transform,
            vrr_active: surface.adaptive_sync.active(),
            tearing_active,
            zero_composition_fullscreen_media: presentation.immersive,
        };
        rendering::daemon_host::DirectScanoutPolicy::should_bypass_renderer(&candidate)
    }

    /// Watches node's render-daemon frame wake so outputs redraw once when a previously omitted
    /// pipeline finishes building rather than every refresh; the fd persists across respawns and
    /// hot reloads.
    fn watch_render_daemon_frame_wake(&mut self, node: DrmNode) {
        let Some(device) = self.devices.get_mut(&node) else {
            return;
        };
        if let Some(token) = device.render_daemon_frame_wake.take() {
            self.loop_handle.remove(token);
        }
        let Some(wake) = device
            .render_daemon()
            .and_then(rendering::daemon_host::RenderDaemonHost::frame_wake)
        else {
            return;
        };
        let watched = wake
            .try_clone_to_owned()
            .map_err(anyhow::Error::from)
            .and_then(|wake| {
                self.loop_handle
                    .insert_source(
                        smithay::reexports::calloop::generic::Generic::new(
                            wake,
                            smithay::reexports::calloop::Interest::READ,
                            smithay::reexports::calloop::Mode::Level,
                        ),
                        move |_, _, runtime| {
                            runtime.render_daemon_woke(node);
                            Ok(smithay::reexports::calloop::PostAction::Continue)
                        },
                    )
                    .map_err(|error| anyhow!("watch the render daemon frame wake: {error}"))
            });
        match watched {
            Ok(token) => device.render_daemon_frame_wake = Some(token),
            Err(error) => warn!(
                event = "render_daemon_frame_wake_unwatched",
                ?node,
                error = %format_args!("{error:#}"),
                "frames the render daemon drew without a pipeline still building wait for other damage"
            ),
        }
    }

    fn render_daemon_woke(&mut self, node: DrmNode) {
        let Some(device) = self.devices.get_mut(&node) else {
            return;
        };
        let Some(daemon) = device.render_daemon_mut() else {
            return;
        };
        if !daemon.take_frame_wake() {
            return;
        }
        let crtcs: Vec<crtc::Handle> = device.surfaces.keys().copied().collect();
        for crtc in crtcs {
            if self.render_daemon_draws_for(node, crtc) {
                if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                    surface.flip.damaged();
                }
            }
        }
        self.draw_damaged_outputs();
    }

    /// Lazily attaches a RenderDaemonHost for node and warms it off the loop; the broker renderer
    /// draws every frame until is_running() becomes true.
    fn ensure_device_render_daemon(&mut self, node: DrmNode) -> bool {
        if self
            .devices
            .get(&node)
            .is_some_and(|device| device.render_daemon().is_some())
        {
            if self.poll_render_daemon_warmup(node) {
                self.reconcile_dmabuf_global();
            }
            return self
                .devices
                .get(&node)
                .is_some_and(|device| device.render_daemon().is_some());
        }
        let render_mode = self.render_mode.mode();
        if !render_mode.runs_daemon() {
            return false;
        }
        let renderer_binary = self.active_renderer_executable().to_path_buf();
        if !renderer_binary.is_file() {
            return false;
        }
        if self.devices.get(&node).is_some_and(|device| {
            device.render_daemon_failed_binary.as_deref() == Some(renderer_binary.as_path())
        }) {
            return false;
        }
        let config = rendering::daemon_host::RenderDaemonConfig {
            color_managed: rendering::managed::active(),
            device: format!("{node:?}"),
            forced_tier: render_mode.forced_tier(),
            ..rendering::daemon_host::RenderDaemonConfig::default()
        };
        let mut daemon = rendering::daemon_host::RenderDaemonHost::new(config);
        if let Some(wake) = self.render_daemon_wake(node) {
            daemon.set_wake(std::sync::Arc::new(move || wake.ping()));
        }
        if let Err(error) = daemon.start(renderer_binary.clone()) {
            if let Some(device) = self.devices.get_mut(&node) {
                device.render_daemon_failed_binary = Some(renderer_binary.clone());
            }
            warn!(
                event = "render_daemon_start_failed",
                ?node,
                binary = %renderer_binary.display(),
                error = %format_args!("{error:#}"),
                "render daemon startup failed; continuing on broker KMS path without dropping clients"
            );
            return false;
        }
        info!(
            event = "render_daemon_starting",
            ?node,
            render_mode = render_mode.word(),
            binary = %renderer_binary.display(),
            "the render daemon warms up off the loop; the broker draws every display meanwhile"
        );
        let attached = self.attach_render_daemon(node, daemon);
        self.watch_render_daemon_frame_wake(node);
        attached
    }

    fn render_daemon_wake(
        &mut self,
        node: DrmNode,
    ) -> Option<smithay::reexports::calloop::ping::Ping> {
        if let Some((ping, _)) = self
            .devices
            .get(&node)
            .and_then(|device| device.render_daemon_wake.as_ref())
        {
            return Some(ping.clone());
        }
        let (ping, source) = match make_ping() {
            Ok(made) => made,
            Err(error) => {
                // Frames still take a finished warmup, only later.
                warn!(event = "render_daemon_wake_unavailable", %error);
                return None;
            }
        };
        let token = match self
            .wayland
            .loop_handle
            .insert_source(source, move |(), _, runtime| {
                runtime.render_daemon_warmup_ended(node);
            }) {
            Ok(token) => token,
            Err(error) => {
                warn!(event = "render_daemon_wake_unavailable", error = %error.error);
                return None;
            }
        };
        let device = self.devices.get_mut(&node)?;
        device.render_daemon_wake = Some((ping.clone(), token));
        Some(ping)
    }

    /// A warmup round of `node`'s render daemon ended on its thread: take
    /// its outcome, redraw so a daemon that took over draws, and let a
    /// generation reload waiting for its candidate renderer go on.
    pub(super) fn render_daemon_warmup_ended(&mut self, node: DrmNode) {
        if self.poll_render_daemon_warmup(node) {
            self.wayland.redraw_requested.everything();
            // A daemon that took over may import other buffers than the one
            // before it: clients are told which to make from now on.
            self.reconcile_dmabuf_global();
        }
        self.maybe_reload_desktop();
    }

    /// [`Self::take_render_daemon_warmup`], after which no timer waits for a world that went with
    /// its daemon.
    fn poll_render_daemon_warmup(&mut self, node: DrmNode) -> bool {
        let changed = self.take_render_daemon_warmup(node);
        if changed {
            self.settle_world_wakes(node);
        }
        changed
    }

    /// Takes a finished daemon warmup: detaches on initial start failure or gives up renderer on
    /// restart failure, and never retries the failed binary until a generation brings a new one.
    fn take_render_daemon_warmup(&mut self, node: DrmNode) -> bool {
        let render_mode = self.render_mode.mode().word();
        let Some(device) = self.devices.get_mut(&node) else {
            return false;
        };
        let Some(daemon) = device.render_daemon.as_mut() else {
            return false;
        };
        let changed = daemon.poll_warmup();
        // The binary that failed, never whichever renderer is active when the
        // failure is taken: a later generation's may already be.
        if let Some((failed_binary, error)) = daemon.take_start_failure() {
            device.render_daemon = None;
            if let Some(token) = device.render_daemon_frame_wake.take() {
                self.loop_handle.remove(token);
            }
            device.render_daemon_failed_binary = Some(failed_binary);
            warn!(
                event = "render_daemon_start_failed",
                ?node,
                render_mode,
                error = %format_args!("{error:#}"),
                "render daemon startup failed; continuing on broker KMS path without dropping clients"
            );
            return true;
        }
        // Keeps the daemon host alive on restart failure so displayed swapchain slots stay valid
        // until broker frames replace them, while latching the failed binary until a new
        // generation.
        if rendering::daemon_host::reload::note_restart_failure(
            node,
            daemon,
            &mut device.render_daemon_failed_binary,
        ) {
            return true;
        }
        if changed {
            if let Some(caps) = daemon.active_capabilities() {
                info!(
                    event = "render_daemon_started",
                    ?node,
                    render_mode,
                    backend = ?caps.backend,
                    transport = ?caps.transport,
                    device_identity = %caps.device_identity,
                    fp16_linear_verified = caps.fp16_linear_verified,
                    importable_formats = caps.importable_formats.len(),
                    build_id = %caps.build_id,
                    "a warmed render daemon draws for this graphics device"
                );
            }
        }
        changed
    }

    /// Ensures `(node, crtc)` has a 3-slot swapchain of the shape it needs now
    /// ([`daemon_output_shape`]) and the current output color transform
    /// configured on its device's [`rendering::daemon_host::RenderDaemonHost`].
    fn sync_render_daemon_output_swapchain(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
    ) -> Result<()> {
        use rendering::daemon_host::{
            RenderDaemonHost, SwapchainBacking, OFFSCREEN_SWAPCHAIN_FLAGS, SCANOUT_SWAPCHAIN_FLAGS,
        };
        use seeddesk_core::renderer_protocol::TransportKind;
        let output_id = u32::from(crtc);
        let Some(device) = self.devices.get_mut(&node) else {
            return Ok(());
        };
        let Some(surface) = device.surfaces.get(&crtc) else {
            return Ok(());
        };
        let Some(daemon) = device
            .render_daemon()
            .filter(|daemon| RenderDaemonHost::is_running(daemon))
        else {
            return Ok(());
        };
        let shape = daemon_output_shape(surface);
        let (width, height) = (shape.width, shape.height);
        let color_state = daemon_output_color(surface, daemon);

        if let Some(wanted_transport) = needed_swapchain(surface, daemon, output_id) {
            let backing = if wanted_transport == TransportKind::DmaBufSyncFile {
                // What shows the slots decides their layout: the primary
                // plane, or the broker's own renderer on the same GPU.
                let (shown_formats, flags): (Vec<_>, _) = match &surface.backing {
                    OutputBacking::Kms { managed, .. } if shape.scans_out => (
                        managed.with_compositor(|compositor| {
                            compositor
                                .surface()
                                .plane_info()
                                .formats
                                .iter()
                                .copied()
                                .collect()
                        }),
                        SCANOUT_SWAPCHAIN_FLAGS,
                    ),
                    _ => (
                        device.renderer.dmabuf_formats().iter().copied().collect(),
                        OFFSCREEN_SWAPCHAIN_FLAGS,
                    ),
                };
                let require_linear_fallback =
                    shape.scans_out && is_foreign_render_node(node, device.render_node);
                let candidates = rendering::daemon_host::negotiate_scanout_formats(
                    shown_formats,
                    daemon
                        .active_capabilities()
                        .map_or(&[][..], |caps| caps.importable_formats.as_slice()),
                    require_linear_fallback,
                );
                debug!(
                    event = "render_daemon_scanout_formats_negotiated",
                    output_id,
                    scans_out = shape.scans_out,
                    require_linear_fallback,
                    ?candidates,
                    "intersected the formats a swapchain is shown by with renderer import formats"
                );
                let gbm_result = smithay::backend::allocator::gbm::GbmDevice::new(
                    device.render_device_fd.clone(),
                )
                .context("open GBM device for render daemon swapchain")
                .and_then(|gbm| {
                    let mut allocator =
                        smithay::backend::allocator::gbm::GbmAllocator::new(gbm, flags);
                    SwapchainBacking::allocate_gbm_dmabuf(
                        &mut allocator,
                        width,
                        height,
                        &candidates,
                        flags,
                    )
                });
                match gbm_result {
                    Ok(dmabuf_backing) => dmabuf_backing,
                    Err(error) => {
                        warn!(
                            event = "render_daemon_dmabuf_swapchain_fallback",
                            output_id,
                            width,
                            height,
                            scans_out = shape.scans_out,
                            error = %format_args!("{error:#}"),
                            "GBM DMA-BUF swapchain allocation failed; falling back to MemfdShm"
                        );
                        SwapchainBacking::allocate_memfd_shm(width, height, None)?
                    }
                }
            } else {
                SwapchainBacking::allocate_memfd_shm(width, height, None)?
            };
            let transport = backing.transport_kind();
            let linear_fallback = backing.is_linear_fallback();
            if let Some(daemon) = device.render_daemon_mut() {
                let failures_before = daemon.total_failures();
                if let Err(error) = daemon.configure_output_swapchain(output_id, shape, backing) {
                    if transport == TransportKind::DmaBufSyncFile
                        && daemon.total_failures() == failures_before
                        && daemon.is_running()
                    {
                        warn!(
                            event = "render_daemon_dmabuf_import_fallback",
                            output_id,
                            width,
                            height,
                            error = %format_args!("{error:#}"),
                            "render daemon declined DMA-BUF swapchain; retrying with MemfdShm"
                        );
                        let shm_backing =
                            SwapchainBacking::allocate_memfd_shm(width, height, None)?;
                        daemon.configure_output_swapchain(output_id, shape, shm_backing)?;
                    } else {
                        return Err(error);
                    }
                }
                // Only a display that scans the slots out needs them as
                // framebuffers; the broker's renderer samples the others.
                if shape.scans_out && transport == TransportKind::DmaBufSyncFile {
                    let scanout_fd = device.manager.device().device_fd().clone();
                    let same_device = scanout_fd.as_fd().as_raw_fd()
                        == device.render_device_fd.as_fd().as_raw_fd();
                    if let Some(daemon) = device.render_daemon_mut() {
                        if daemon.output_swapchain(output_id).is_some_and(|backing| {
                            backing.transport_kind() == TransportKind::DmaBufSyncFile
                        }) {
                            if let Err(error) = daemon.attach_output_framebuffers(
                                output_id,
                                &scanout_fd,
                                same_device,
                            ) {
                                warn!(
                                    event = "render_daemon_swapchain_framebuffer_failed",
                                    output_id,
                                    same_device,
                                    error = %format_args!("{error:#}"),
                                    "the render daemon's swapchain cannot be scanned out; the broker draws this display"
                                );
                            }
                        }
                    }
                }
                debug!(
                    event = "render_daemon_swapchain_configured",
                    output_id,
                    ?shape,
                    ?transport,
                    linear_fallback,
                    "configured 3-slot swapchain on render daemon"
                );
            }
        }

        if let Some(daemon) = device.render_daemon_mut() {
            if daemon.output_color_state(output_id) != Some(&color_state) {
                daemon.set_output_color(output_id, color_state)?;
            }
        }
        Ok(())
    }

    /// Synchronizes active Wayland `wp_color_management_v1` source color
    /// descriptions for live windows into `node`'s attached render daemon.
    /// Answers `false` if the daemon failed/respawned during synchronization.
    fn sync_render_daemon_source_colors(
        &mut self,
        node: DrmNode,
        surfaces: &[(u64, WlSurface)],
    ) -> bool {
        let Some(daemon) = self.render_daemon_mut(node) else {
            return false;
        };
        let mut live_ids = std::collections::BTreeSet::new();
        let existing_ids: std::collections::BTreeSet<u64> =
            daemon.source_color_ids().into_iter().collect();
        let mut daemon_healthy = true;
        for (_, surface) in surfaces {
            let committed = wayland_color_management::committed_surface_color(surface);
            if let Some(record) = committed.description {
                let id = record.identity();
                live_ids.insert(id);
                if !existing_ids.contains(&id) {
                    let trc = record.description().matrix_trc();
                    let luts = trc.decode_trcs();
                    let state = rendering::daemon_host::SourceColorState {
                        matrix_3x3: trc.device_to_d50().shader_values(),
                        decode_luts: Some([
                            luts[0].samples().to_vec(),
                            luts[1].samples().to_vec(),
                            luts[2].samples().to_vec(),
                        ]),
                        premultiplied: true,
                    };
                    let failures_before = daemon.total_failures();
                    if let Err(error) = daemon.set_source_color_description(id, state) {
                        let daemon_failed = daemon.total_failures() != failures_before;
                        warn!(
                            event = "render_daemon_source_color_sync_failed",
                            description_id = id,
                            daemon_failed,
                            error = %format_args!("{error:#}"),
                            "failed to forward source color description to render daemon"
                        );
                        if daemon_failed {
                            daemon_healthy = false;
                            break;
                        }
                    }
                }
            }
        }
        if daemon_healthy {
            for stale_id in existing_ids.difference(&live_ids) {
                let _ = daemon.drop_source_color_description(*stale_id);
            }
        }
        daemon_healthy
    }

    /// Uploads every desktop raster image the visible scene, the capture
    /// scene and the background place to `node`'s render daemon under the ID
    /// its retained scene names it by, and releases those no longer placed.
    /// An image already uploaded costs nothing, so a still desktop sends no
    /// pixels at all.
    ///
    /// Answers whether every live image is registered. A frame drawn while one
    /// is missing would show a hole where a wallpaper or icon belongs, so a
    /// refusal hands the frame to the broker's renderer instead.
    #[must_use]
    fn sync_render_daemon_rasters(&mut self, node: DrmNode) -> bool {
        let mut live = std::collections::BTreeMap::new();
        for raster in self
            .wayland
            .desktop_scene_rasters
            .iter()
            .chain(&self.wayland.desktop_capture_scene_rasters)
            .chain(&self.wayland.desktop_background_rasters)
        {
            if raster.image.is_held() || raster.image.width == 0 || raster.image.height == 0 {
                continue;
            }
            live.entry(raster_resource_id(&raster.image.id))
                .or_insert_with(|| raster.image.clone());
        }
        let Some(daemon) = self
            .devices
            .get_mut(&node)
            .and_then(DeviceRuntime::render_daemon_mut)
        else {
            return false;
        };
        for stale in daemon.raster_image_ids() {
            if !live.contains_key(&stale) {
                let _ = daemon.release_raster_image(stale);
            }
        }
        // A raster the daemon refused stays refused, without another upload,
        // until a release frees room; frames showing it are the broker's.
        let mut all_registered = true;
        for (resource_id, image) in live {
            match daemon.register_raster_image(
                resource_id,
                image.width,
                image.height,
                &image.pixels,
                true,
            ) {
                Ok(true) => {}
                Ok(false) => all_registered = false,
                Err(error) => {
                    all_registered = false;
                    warn!(
                        event = "render_daemon_raster_register_failed",
                        resource_id,
                        width = image.width,
                        height = image.height,
                        error = %format_args!("{error:#}"),
                        "render daemon failed while registering a desktop raster image; the broker draws this frame"
                    );
                    break;
                }
            }
        }
        all_registered
    }

    fn daemon_composited_surfaces(
        &mut self,
        windows: &[WindowSnapshot],
        inlays: &[InlaySnapshot],
        client_dnd_icon: Option<&ClientDndIconSnapshot>,
    ) -> Vec<(u64, WlSurface)> {
        let mut roots: Vec<&WlSurface> = Vec::new();
        for window in windows {
            roots.push(&window.surface);
            roots.extend(window.popups.iter().map(|popup| &popup.surface));
        }
        roots.extend(inlays.iter().map(|inlay| &inlay.surface));
        roots.extend(client_dnd_icon.map(|icon| &icon.surface));
        let mut surfaces = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for root in roots {
            if !root.is_alive() {
                continue;
            }
            for surface in surface_tree_back_to_front(root) {
                let surface_id = self.wayland.renderer_surface_id(&surface);
                if seen.insert(surface_id) {
                    surfaces.push((surface_id, surface));
                }
            }
        }
        surfaces
    }

    /// Requests a full-reset visible retained scene and wakes seeddesk-desktop if newly raised;
    /// without a wake, the request only rides on the next desktop request, leaving an idle desktop
    /// on the broker renderer.
    pub(in crate::compositor) fn request_visible_scene_reset(&mut self) -> bool {
        let raised = self.wayland.retained_scene_history.request_visible_reset();
        raised && self.wake_desktop_for_scene_reset()
    }

    pub(in crate::compositor) fn request_capture_scene_reset(&mut self) -> bool {
        let raised = self.wayland.retained_scene_history.request_capture_reset();
        raised && self.wake_desktop_for_scene_reset()
    }

    /// Queues a generation wake matching deliver_desktop_wake preconditions: skipped when
    /// suspended, not yet restored, or errored.
    fn wake_desktop_for_scene_reset(&mut self) -> bool {
        if self.input_suspended || !self.desktop_restored || self.wayland.desktop_error.is_some() {
            return false;
        }
        self.desktop_wake_clock
            .get_or_insert_with(crate::clock::behaviour);
        self.queue_desktop_work(DesktopWork::Wake);
        true
    }

    /// Oldest scene revision applied by every daemon actively driving a display (for pruning
    /// retained-scene history); idle daemons are excluded so they cannot pin history forever and
    /// catch up via full reset.
    fn min_applied_scene_revision(
        &self,
        plane: seeddesk_core::renderer_protocol::ScenePlaneKind,
        for_capture: bool,
        scene_id: u32,
    ) -> Option<rendering::daemon_host::SceneStreamStamp> {
        const NONE_DRAWS: rendering::daemon_host::SceneStreamStamp = (u64::MAX, u64::MAX);
        let min = self
            .devices
            .iter()
            .filter(|(node, _)| self.any_output_driven_by_daemon(**node))
            .filter_map(|(_, device)| device.render_daemon())
            .filter(|daemon| daemon.is_running())
            .map(|daemon| daemon.applied_scene_revision(plane, for_capture, scene_id))
            .try_fold(NONE_DRAWS, |acc, applied| applied.map(|a| acc.min(a)))?;
        (min != NONE_DRAWS).then_some(min)
    }

    fn prune_applied_scene_history(
        &mut self,
        plane: seeddesk_core::renderer_protocol::ScenePlaneKind,
        for_capture: bool,
        scene_id: u32,
    ) {
        if let Some(min_applied) = self.min_applied_scene_revision(plane, for_capture, scene_id) {
            self.wayland.retained_scene_history.prune_applied(
                plane,
                for_capture,
                scene_id,
                min_applied,
            );
        }
    }

    pub(in crate::compositor) fn active_theme_listing(
        &self,
        watched: bool,
    ) -> ThemeRepositoryListing<'_> {
        let hint = self
            .wayland
            .desktop_appearance
            .gpu_scene
            .theme_hint
            .as_ref();
        theme_repository_listing(&self.user_applications.listing, watched, hint)
    }

    #[must_use]
    fn sync_render_daemon_theme_bundle(&mut self, node: DrmNode) -> bool {
        let hint = self
            .wayland
            .desktop_appearance
            .gpu_scene
            .theme_hint
            .as_ref();
        let listing = theme_repository_listing(
            &self.user_applications.listing,
            self.repository_listing.watched(),
            hint,
        );
        let Some(device) = self.devices.get_mut(&node) else {
            return true;
        };
        let Some(daemon) = device.render_daemon.as_mut() else {
            return true;
        };
        sync_theme_bundle(
            &mut device.theme_bundle,
            daemon,
            &self.application_session.home,
            hint,
            listing,
        )
    }

    /// If `node`'s render daemon failed/respawned since `failures_at_start`,
    /// requests fresh visible and capture full-reset scenes so even an idle
    /// desktop wakes and feeds the respawned daemon immediately.
    fn request_scene_resets_if_daemon_failed(&mut self, node: DrmNode, failures_at_start: u64) {
        let current_failures = self
            .devices
            .get(&node)
            .and_then(DeviceRuntime::render_daemon)
            .map_or(
                failures_at_start,
                rendering::daemon_host::RenderDaemonHost::total_failures,
            );
        if current_failures != failures_at_start {
            self.settle_world_wakes(node);
            self.request_visible_scene_reset();
            self.request_capture_scene_reset();
        }
    }

    /// Forwards retained_scene to node's render daemon for (node, crtc), for `scope`; returns
    /// Ok(Err(reason)) when the broker renderer should draw instead.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::compositor) fn submit_retained_scene_frame(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        windows: &[WindowSnapshot],
        inlays: &[InlaySnapshot],
        client_dnd_icon: Option<&ClientDndIconSnapshot>,
        frame_particles: &[seeddesk_core::renderer_protocol::FrameParticle],
        scope: DaemonFrameScope,
    ) -> Result<
        std::result::Result<(rendering::daemon_host::FrameOutcome, Vec<WlSurface>), BrokerDraw>,
    > {
        let Some(payload) = self
            .wayland
            .desktop_appearance
            .gpu_scene
            .retained_scene
            .clone()
        else {
            return Ok(Err(BrokerFrameReason::NoScene.into()));
        };
        if !self.ensure_device_render_daemon(node) {
            return Ok(Err(BrokerFrameReason::DaemonUnavailable.into()));
        }
        let Some(failures_at_start) = self
            .devices
            .get(&node)
            .and_then(DeviceRuntime::render_daemon)
            .filter(|daemon| daemon.is_running())
            .map(rendering::daemon_host::RenderDaemonHost::total_failures)
        else {
            return Ok(Err(BrokerFrameReason::DaemonStarting.into()));
        };
        // This submission is answered before the next one is sent, so it has
        // the whole SceneRing for every slice it writes.
        if let Some(daemon) = self.render_daemon_mut(node) {
            daemon.reset_ring_cursor();
        }
        if let Err(error) = self.sync_render_daemon_output_swapchain(node, crtc) {
            self.request_scene_resets_if_daemon_failed(node, failures_at_start);
            return Err(error);
        }
        let output_id = u32::from(crtc);
        // A mirror shows its source's picture, at its source's scale.
        let Some((output_rect, scale_percent)) = self
            .surface(OutputKey::Kms(node, crtc))
            .map(SurfaceRuntime::grid)
            .map(|grid| (grid.rectangle, grid.scale_percent))
        else {
            return Ok(Err(BrokerFrameReason::DisplayGone.into()));
        };
        let whole = scope != DaemonFrameScope::Background;
        let composited = if whole {
            self.daemon_composited_surfaces(windows, inlays, client_dnd_icon)
        } else {
            Vec::new()
        };
        if whole && !self.sync_render_daemon_source_colors(node, &composited) {
            self.request_scene_resets_if_daemon_failed(node, failures_at_start);
            return Ok(Err(BrokerFrameReason::SourceColor.into()));
        }
        // The desktop's images stand in front of its background, which is
        // drawn without them.
        if whole && !self.sync_render_daemon_rasters(node) {
            self.request_scene_resets_if_daemon_failed(node, failures_at_start);
            return Ok(Err(BrokerFrameReason::Raster.into()));
        }
        if !self.sync_render_daemon_theme_bundle(node) {
            self.request_scene_resets_if_daemon_failed(node, failures_at_start);
            return Ok(Err(BrokerFrameReason::Theme.into()));
        }
        let registered_colors: std::collections::BTreeSet<u64> = self
            .devices
            .get(&node)
            .and_then(DeviceRuntime::render_daemon)
            .map(|daemon| daemon.source_color_ids().into_iter().collect())
            .unwrap_or_default();
        let scene_plane_kind = daemon_plane(self.wayland.desktop_appearance.scene_plane);
        // Anything a placement cannot express is drawn by the broker alone,
        // and decided before copying client SHM buffers or asking the daemon to draw.
        let Some(daemon) = self
            .devices
            .get_mut(&node)
            .and_then(DeviceRuntime::render_daemon_mut)
        else {
            return Ok(Err(BrokerFrameReason::DaemonUnavailable.into()));
        };
        let supports_surface_effects = daemon.supports_surface_effects();
        let supports_combined_surface_effects = daemon.supports_combined_surface_effects();
        let moves_window_chrome = daemon.moves_window_chrome();
        let clips_window_chrome = daemon.clips_window_chrome();
        let effects_whole_windows = daemon.effects_whole_windows();
        let max_frame_surfaces_payload_bytes = daemon.max_frame_surfaces_payload_bytes();
        let planned = whole
            .then(|| {
                plan_daemon_frame(
                    &self.wayland,
                    daemon,
                    &PlacementLookup {
                        output: output_rect,
                        surface_ids: &composited,
                        registered_colors: &registered_colors,
                        supports_surface_effects,
                        supports_combined_surface_effects,
                        moves_window_chrome,
                        clips_window_chrome,
                        effects_whole_windows,
                        chrome_windows: &payload.chrome_windows,
                        max_frame_surfaces_payload_bytes,
                    },
                    self.wayland.desktop_appearance.scene_plane,
                    windows,
                    inlays,
                    client_dnd_icon,
                )
            })
            .transpose();
        // A window without a placement or without a `window_chrome_group` in the
        // retained scene carries no chrome on the daemon, so fall back cleanly to
        // `ShellArtPresented` instead of leaving its title bar behind.
        if let (Ok(Some(frame)), DaemonFrameScope::Whole { presented_at, .. }) = (&planned, scope) {
            if daemon_frame_has_uncarried_shell_art(
                &self.wayland.presentation_tracks,
                &self.wayland.desktop_appearance.gpu_scene,
                presented_at,
                Some((&self.wayland.desktop_scene, output_rect)),
                &frame.placements,
                moves_window_chrome,
                clips_window_chrome,
            ) {
                return Ok(Err(BrokerFrameReason::ShellArtPresented.into()));
            }
        }
        // A background places no surface: the host takes back those of the
        // last whole frame before it asks for one.
        let (frame_surfaces, drawn_surfaces) = match planned {
            Ok(Some(frame)) => (
                Some((frame.placements, frame.deform_lattices)),
                frame.surfaces,
            ),
            Ok(None) => (None, Vec::new()),
            Err(draw) => {
                self.request_scene_resets_if_daemon_failed(node, failures_at_start);
                return Ok(Err(draw));
            }
        };
        let shell_above_clients = self.wayland.desktop_appearance.scene_plane.above_clients();
        let setup_result: Result<()> = (|| {
            if let Some(daemon) = self.render_daemon_mut(node) {
                daemon.set_output_viewport(
                    output_id,
                    output_rect.x as f32,
                    output_rect.y as f32,
                    scale_percent.clamp(
                        u32::from(seeddesk_core::renderer_protocol::MIN_OUTPUT_SCALE_PERCENT),
                        u32::from(seeddesk_core::renderer_protocol::MAX_OUTPUT_SCALE_PERCENT),
                    ) as u16,
                )?;
                if let Some((placements, deform_lattices)) = frame_surfaces {
                    daemon.set_frame_surfaces(
                        output_id,
                        scene_plane_kind,
                        shell_above_clients,
                        placements,
                        deform_lattices,
                    )?;
                }
            }
            Ok(())
        })();
        if let Err(error) = setup_result {
            self.request_scene_resets_if_daemon_failed(node, failures_at_start);
            return Err(error);
        }

        let now_instant = crate::clock::behaviour();
        let now_monotonic = crate::clock::behaviour_monotonic();
        let Some(target_present_ns) = self
            .devices
            .get(&node)
            .and_then(|device| device.surfaces.get(&crtc))
            .map(|surface| {
                compute_target_present_ns(
                    surface.jit_vblank(),
                    refresh_period(surface.mode),
                    now_instant,
                    now_monotonic,
                )
            })
        else {
            return Ok(Err(BrokerFrameReason::DisplayGone.into()));
        };
        let request = render_daemon_frame_request(
            &self.wayland,
            windows,
            self.model.pointer(),
            self.effects_disabled,
            output_id,
            target_present_ns,
        );

        // Keep every adopted retained-scene delta in strict causal order across
        // VBlanks (and keep the canonical capture tree caught up too) using
        // pipelined `ApplySceneDelta` messages ahead of `SubmitFrame`.
        let mut visible_pending = {
            let daemon_rev = self
                .devices
                .get(&node)
                .and_then(DeviceRuntime::render_daemon)
                .and_then(|daemon| {
                    daemon.applied_scene_revision(scene_plane_kind, false, payload.scene_id)
                });
            self.wayland.retained_scene_history.pending_for_daemon(
                scene_plane_kind,
                false,
                payload.scene_id,
                daemon_rev,
            )
        };
        if matches!(
            visible_pending,
            rendering::daemon_host::PendingSceneDeltas::NeedsFullReset
        ) && payload.is_full_reset
        {
            self.wayland
                .retained_scene_history
                .record(scene_plane_kind, false, &payload);
            let daemon_rev = self
                .devices
                .get(&node)
                .and_then(DeviceRuntime::render_daemon)
                .and_then(|daemon| {
                    daemon.applied_scene_revision(scene_plane_kind, false, payload.scene_id)
                });
            visible_pending = self.wayland.retained_scene_history.pending_for_daemon(
                scene_plane_kind,
                false,
                payload.scene_id,
                daemon_rev,
            );
        }
        let visible_deltas = match visible_pending {
            rendering::daemon_host::PendingSceneDeltas::UpToDate => Vec::new(),
            rendering::daemon_host::PendingSceneDeltas::Deltas(deltas) => deltas,
            rendering::daemon_host::PendingSceneDeltas::NeedsFullReset => {
                debug!(
                    event = "render_daemon_requesting_full_scene_reset",
                    ?node,
                    output_id,
                    scene_id = payload.scene_id,
                    revision = payload.revision,
                    "render daemon needs a fresh full-reset retained scene; falling back for one frame"
                );
                self.request_visible_scene_reset();
                self.wayland.desktop_appearance.gpu_scene.retained_scene = None;
                return Ok(Err(BrokerFrameReason::SceneReset.into()));
            }
        };

        let capture_payload = self
            .wayland
            .desktop_appearance
            .gpu_scene
            .capture_retained_scene
            .clone();
        let capture_deltas = if let Some(cap) = &capture_payload {
            let cap_rev = self
                .devices
                .get(&node)
                .and_then(DeviceRuntime::render_daemon)
                .and_then(|daemon| {
                    daemon.applied_scene_revision(
                        seeddesk_core::renderer_protocol::ScenePlaneKind::Normal,
                        true,
                        cap.scene_id,
                    )
                });
            match self.wayland.retained_scene_history.pending_for_daemon(
                seeddesk_core::renderer_protocol::ScenePlaneKind::Normal,
                true,
                cap.scene_id,
                cap_rev,
            ) {
                rendering::daemon_host::PendingSceneDeltas::UpToDate => {
                    Some((cap.clone(), Vec::new()))
                }
                rendering::daemon_host::PendingSceneDeltas::Deltas(deltas) => {
                    Some((cap.clone(), deltas))
                }
                rendering::daemon_host::PendingSceneDeltas::NeedsFullReset => {
                    self.request_capture_scene_reset();
                    None
                }
            }
        } else {
            None
        };
        let history = &self.wayland.retained_scene_history;
        let visible_stamp =
            history.stamp(scene_plane_kind, false, payload.scene_id, payload.revision);
        let capture_stamp = capture_payload.as_ref().map(|cap| {
            history.stamp(
                seeddesk_core::renderer_protocol::ScenePlaneKind::Normal,
                true,
                cap.scene_id,
                cap.revision,
            )
        });

        if let Err(error) = self.feed_world(node, crtc) {
            self.request_scene_resets_if_daemon_failed(node, failures_at_start);
            return Err(error);
        }
        let frame_particle_sprites =
            custom_sprites_for_frame(frame_particles, &self.wayland.desktop_appearance.gpu_scene);
        let (
            outcome,
            visible_reset_needed,
            capture_reset_needed,
            capture_synced,
            memfd_stride,
            total_failures,
        ) = {
            let Some(daemon) = self.render_daemon_mut(node) else {
                return Ok(Err(BrokerFrameReason::DaemonUnavailable.into()));
            };
            let failures_before = daemon.total_failures();
            if !visible_deltas.is_empty()
                && !daemon.apply_scene_deltas(scene_plane_kind, false, &visible_deltas)?
            {
                let daemon_failed = daemon.total_failures() != failures_before;
                (
                    None,
                    true,
                    daemon_failed,
                    None,
                    None,
                    daemon.total_failures(),
                )
            } else {
                let mut capture_reset_needed = false;
                let mut capture_synced: Option<(u32, u64)> = None;
                let mut daemon_failed = false;
                if let Some((cap, deltas)) = capture_deltas {
                    if !deltas.is_empty() {
                        if daemon.apply_scene_deltas(
                            seeddesk_core::renderer_protocol::ScenePlaneKind::Normal,
                            true,
                            &deltas,
                        )? {
                            if let Some(capture_stamp) = capture_stamp {
                                daemon.record_applied_scene_revision(
                                    seeddesk_core::renderer_protocol::ScenePlaneKind::Normal,
                                    true,
                                    cap.scene_id,
                                    capture_stamp,
                                );
                            }
                            capture_synced = Some((cap.scene_id, cap.revision));
                        } else {
                            capture_reset_needed = true;
                            if daemon.total_failures() != failures_before {
                                daemon_failed = true;
                            }
                        }
                    }
                }
                if daemon_failed {
                    // Abort frame if the daemon died/respawned during capture delta sync so the
                    // fresh daemon never scans out an empty placeholder without its visible
                    // tree/SetFrameSurfaces or burns a second respawn slot.
                    (None, true, true, None, None, daemon.total_failures())
                } else {
                    let outcome =
                        daemon.submit_frame(rendering::daemon_host::FrameSubmitRequest {
                            reshows_displayed: matches!(
                                scope,
                                DaemonFrameScope::Whole {
                                    reshows_displayed: true,
                                    ..
                                }
                            ),
                            frame_particles,
                            frame_particle_sprites: &frame_particle_sprites,
                            background_only: !whole,
                            ..request
                        })?;
                    let mut visible_reset_needed = false;
                    let mut memfd_stride = None;
                    if let rendering::daemon_host::FrameOutcome::Presented {
                        output_id: presented_output,
                        swapchain_slot,
                        status,
                        ..
                    } = &outcome
                    {
                        if *status == seeddesk_core::renderer_protocol::FrameStatus::Rejected {
                            daemon.clear_applied_scene_revision(
                                scene_plane_kind,
                                false,
                                payload.scene_id,
                            );
                            visible_reset_needed = true;
                        } else {
                            daemon.record_applied_scene_revision(
                                scene_plane_kind,
                                false,
                                payload.scene_id,
                                visible_stamp,
                            );
                            memfd_stride = daemon
                                .output_swapchain(*presented_output)
                                .and_then(|backing| backing.memfd_slot(*swapchain_slot))
                                .map(|slot| slot.stride);
                        }
                    }
                    let total_failures = daemon.total_failures();
                    (
                        if visible_reset_needed {
                            None
                        } else {
                            Some(outcome)
                        },
                        visible_reset_needed,
                        capture_reset_needed,
                        capture_synced,
                        memfd_stride,
                        total_failures,
                    )
                }
            }
        };
        if total_failures != failures_at_start {
            self.settle_world_wakes(node);
            self.request_visible_scene_reset();
            self.request_capture_scene_reset();
        }
        if capture_reset_needed {
            self.request_capture_scene_reset();
        }
        if visible_reset_needed {
            self.request_visible_scene_reset();
            self.wayland.desktop_appearance.gpu_scene.retained_scene = None;
            return Ok(Err(if total_failures == failures_at_start {
                BrokerFrameReason::FrameRejected
            } else {
                BrokerFrameReason::DaemonFailed
            }
            .into()));
        }
        let Some(outcome) = outcome else {
            return Ok(Err(BrokerFrameReason::DaemonFailed.into()));
        };

        self.prune_applied_scene_history(scene_plane_kind, false, payload.scene_id);
        if let Some((cap_scene_id, _)) = capture_synced {
            self.prune_applied_scene_history(
                seeddesk_core::renderer_protocol::ScenePlaneKind::Normal,
                true,
                cap_scene_id,
            );
        }

        match &outcome {
            rendering::daemon_host::FrameOutcome::Presented {
                output_id,
                swapchain_slot,
                status,
                damage,
                render_done_fence,
                has_active_animations,
                reused_idle_frame,
                timings,
                world,
            } => {
                debug!(
                    event = "render_daemon_frame_presented",
                    ?node,
                    output_id,
                    swapchain_slot,
                    ?status,
                    damage_rects = damage.len(),
                    has_render_done_fence = render_done_fence.is_some(),
                    has_active_animations,
                    reused_idle_frame,
                    total_us = timings.total_us,
                    shell_us = timings.shell_us,
                    memfd_stride,
                    "forwarded retained scene frame to render daemon"
                );
                if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                    surface.follow_daemon_animation(
                        *has_active_animations,
                        payload.has_active_animations,
                    );
                }
                self.follow_world(node, crtc, world);
                if *status != seeddesk_core::renderer_protocol::FrameStatus::Rejected {
                    if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                        surface.daemon_had_particles = !frame_particles.is_empty();
                    }
                }
                if let Some(surface) = self.surface(OutputKey::Kms(node, crtc)) {
                    performance::recorder().record_daemon_frame(
                        &performance::normalized_key(&surface.output.name()),
                        *status == seeddesk_core::renderer_protocol::FrameStatus::Rendered,
                        timings,
                    );
                }
            }
            rendering::daemon_host::FrameOutcome::DaemonFailed {
                output_id,
                swapchain_slot,
                plane,
                reason,
                recovering,
            } => {
                warn!(
                    event = "render_daemon_frame_drawn_by_broker",
                    ?node,
                    output_id,
                    swapchain_slot,
                    ?plane,
                    ?reason,
                    recovering,
                    total_failures,
                    "the render daemon could not draw this frame; the broker's renderer draws it, the lock screen included, and keeps every Wayland client"
                );
                self.settle_world_wakes(node);
            }
        }
        Ok(Ok((outcome, drawn_surfaces)))
    }

    /// Forwards `desktop_appearance.gpu_scene.capture_retained_scene` (together with live window
    /// surfaces, output viewport/scale, rasters, and theme bundle on minor >= 12 daemons) to
    /// `node`'s attached [`rendering::daemon_host::RenderDaemonHost`] for canonical SDR capture.
    /// Strictly refuses when the active desktop plane is `Exclusive`, and returns `Ok(None)` when
    /// the capture needs broker-only rendering (e.g. rotated/mirrored displays, fitted/bent/effect
    /// windows, refused client buffers, or an older daemon).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::compositor) fn submit_retained_scene_capture(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        width: u32,
        height: u32,
        windows: &[WindowSnapshot],
        inlays: &[InlaySnapshot],
        client_dnd_icon: Option<&ClientDndIconSnapshot>,
    ) -> Result<Option<rendering::daemon_host::CaptureOutcome>> {
        if self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
            || self.wayland.desktop_capture_scene_plane == ScenePlane::Exclusive
        {
            bail!("retained scene capture is forbidden while the exclusive plane is active");
        }
        let Some(payload) = self
            .wayland
            .desktop_appearance
            .gpu_scene
            .capture_retained_scene
            .clone()
        else {
            return Ok(None);
        };
        let Some((output_rect, scale_percent, orientation, mirrored)) =
            self.surface(OutputKey::Kms(node, crtc)).map(|surface| {
                (
                    surface.rectangle,
                    surface.scale_percent,
                    surface.orientation,
                    surface.mirror_of.is_some(),
                )
            })
        else {
            return Ok(None);
        };
        if mirrored || orientation != DisplayOrientation::Landscape {
            return Ok(None);
        }
        let Some((failures_at_start, peer_minor)) = self
            .devices
            .get(&node)
            .and_then(DeviceRuntime::render_daemon)
            .filter(|daemon| daemon.is_running())
            .map(|daemon| {
                (
                    daemon.total_failures(),
                    daemon.active_protocol_minor().unwrap_or(0),
                )
            })
        else {
            return Ok(None);
        };
        let composited =
            peer_minor >= seeddesk_core::renderer_protocol::RENDERER_CAPTURE_COMPOSITED_MINOR;
        if !composited
            && (!windows.is_empty()
                || !inlays.is_empty()
                || client_dnd_icon.is_some()
                || output_rect.x != 0
                || output_rect.y != 0
                || scale_percent != 100)
        {
            return Ok(None);
        }

        let output_id = u32::from(crtc);
        if composited {
            if windows.iter().any(|window| {
                window.fitted.is_some()
                    && (window
                        .visual
                        .as_ref()
                        .is_some_and(|visual| !visual.is_identity())
                        || rectangles_intersect(window.outer_rectangle, output_rect)
                        || window
                            .popups
                            .iter()
                            .any(|popup| rectangles_intersect(popup.rectangle, output_rect)))
            }) {
                return Ok(None);
            }
            if let Some(daemon) = self.render_daemon_mut(node) {
                daemon.reset_ring_cursor();
            }
            let composited_surfaces =
                self.daemon_composited_surfaces(windows, inlays, client_dnd_icon);
            if !self.sync_render_daemon_source_colors(node, &composited_surfaces) {
                self.request_scene_resets_if_daemon_failed(node, failures_at_start);
                return Ok(None);
            }
            if !self.sync_render_daemon_rasters(node) {
                self.request_scene_resets_if_daemon_failed(node, failures_at_start);
                return Ok(None);
            }
            if !self.sync_render_daemon_theme_bundle(node) {
                self.request_scene_resets_if_daemon_failed(node, failures_at_start);
                return Ok(None);
            }
            let registered_colors: std::collections::BTreeSet<u64> = self
                .devices
                .get(&node)
                .and_then(DeviceRuntime::render_daemon)
                .map(|daemon| daemon.source_color_ids().into_iter().collect())
                .unwrap_or_default();
            let capture_scene_plane = self.wayland.desktop_capture_scene_plane;
            let Some(daemon) = self
                .devices
                .get_mut(&node)
                .and_then(DeviceRuntime::render_daemon_mut)
            else {
                return Ok(None);
            };
            let supports_surface_effects = daemon.supports_surface_effects();
            let supports_combined_surface_effects = daemon.supports_combined_surface_effects();
            let max_frame_surfaces_payload_bytes = daemon.max_frame_surfaces_payload_bytes();
            let frame_surfaces = match plan_daemon_frame(
                &self.wayland,
                daemon,
                &PlacementLookup {
                    output: output_rect,
                    surface_ids: &composited_surfaces,
                    registered_colors: &registered_colors,
                    supports_surface_effects,
                    supports_combined_surface_effects,
                    // The capture scene stands as composed.
                    moves_window_chrome: false,
                    clips_window_chrome: false,
                    effects_whole_windows: false,
                    chrome_windows: &[],
                    max_frame_surfaces_payload_bytes,
                },
                capture_scene_plane,
                windows,
                inlays,
                client_dnd_icon,
            ) {
                Ok(frame_surfaces) => frame_surfaces,
                Err(_) => {
                    self.request_scene_resets_if_daemon_failed(node, failures_at_start);
                    return Ok(None);
                }
            };
            let shell_above_clients = capture_scene_plane.above_clients();
            let setup_result: Result<()> = (|| {
                if let Some(daemon) = self.render_daemon_mut(node) {
                    daemon.set_output_viewport(
                        output_id,
                        output_rect.x as f32,
                        output_rect.y as f32,
                        scale_percent.clamp(
                            u32::from(seeddesk_core::renderer_protocol::MIN_OUTPUT_SCALE_PERCENT),
                            u32::from(seeddesk_core::renderer_protocol::MAX_OUTPUT_SCALE_PERCENT),
                        ) as u16,
                    )?;
                    daemon.set_frame_surfaces(
                        output_id,
                        seeddesk_core::renderer_protocol::ScenePlaneKind::Normal,
                        shell_above_clients,
                        frame_surfaces.placements,
                        frame_surfaces.deform_lattices,
                    )?;
                }
                Ok(())
            })();
            if setup_result.is_err() {
                self.request_scene_resets_if_daemon_failed(node, failures_at_start);
                return Ok(None);
            }
        }

        let background_rgba = rgba_f32(self.wayland.desktop_appearance.background_rgba);
        let (high_contrast, reduce_motion) = self
            .wayland
            .desktop_appearance
            .gpu_scene
            .theme_hint
            .as_ref()
            .map_or((false, false), |hint| {
                (hint.high_contrast, hint.reduce_motion)
            });
        let pointer = self.model.pointer();
        let target_present_ns =
            u64::try_from(crate::clock::behaviour_monotonic().as_nanos()).unwrap_or(u64::MAX);
        let host_card_shown = windows.iter().any(|window| window.private_input);
        let screen_effects_off = self.effects_disabled;
        let capture_plane = seeddesk_core::renderer_protocol::ScenePlaneKind::Normal;
        let mut capture_pending = {
            let daemon_rev = self
                .devices
                .get(&node)
                .and_then(DeviceRuntime::render_daemon)
                .and_then(|daemon| {
                    daemon.applied_scene_revision(capture_plane, true, payload.scene_id)
                });
            self.wayland.retained_scene_history.pending_for_daemon(
                capture_plane,
                true,
                payload.scene_id,
                daemon_rev,
            )
        };
        if matches!(
            capture_pending,
            rendering::daemon_host::PendingSceneDeltas::NeedsFullReset
        ) && payload.is_full_reset
        {
            self.wayland
                .retained_scene_history
                .record(capture_plane, true, &payload);
            let daemon_rev = self
                .devices
                .get(&node)
                .and_then(DeviceRuntime::render_daemon)
                .and_then(|daemon| {
                    daemon.applied_scene_revision(capture_plane, true, payload.scene_id)
                });
            capture_pending = self.wayland.retained_scene_history.pending_for_daemon(
                capture_plane,
                true,
                payload.scene_id,
                daemon_rev,
            );
        }
        let capture_deltas = match capture_pending {
            rendering::daemon_host::PendingSceneDeltas::UpToDate => Vec::new(),
            rendering::daemon_host::PendingSceneDeltas::Deltas(deltas) => deltas,
            rendering::daemon_host::PendingSceneDeltas::NeedsFullReset => {
                self.request_capture_scene_reset();
                self.wayland
                    .desktop_appearance
                    .gpu_scene
                    .capture_retained_scene = None;
                return Ok(None);
            }
        };
        let capture_stamp = self.wayland.retained_scene_history.stamp(
            capture_plane,
            true,
            payload.scene_id,
            payload.revision,
        );
        let (outcome, daemon_failed) = {
            let Some(daemon) = self.render_daemon_mut(node) else {
                return Ok(None);
            };
            let failures_before = daemon.total_failures();
            daemon.reset_ring_cursor();
            if !capture_deltas.is_empty()
                && !daemon.apply_scene_deltas(capture_plane, true, &capture_deltas)?
            {
                (None, daemon.total_failures() != failures_before)
            } else {
                let outcome = daemon.submit_capture(rendering::daemon_host::CaptureRequest {
                    output_id,
                    width,
                    height,
                    scene_delta_bytes: &[],
                    background_rgba,
                    target_present_ns,
                    pointer_pos: [pointer.x as f32, pointer.y as f32],
                    reduce_motion,
                    high_contrast,
                    screen_effects_off,
                    host_card_shown,
                    composite_desktop: composited,
                })?;
                match &outcome {
                    rendering::daemon_host::CaptureOutcome::Captured { .. } => {
                        daemon.record_applied_scene_revision(
                            capture_plane,
                            true,
                            payload.scene_id,
                            capture_stamp,
                        );
                    }
                    rendering::daemon_host::CaptureOutcome::Rejected { .. } => {
                        daemon.clear_applied_scene_revision(capture_plane, true, payload.scene_id);
                    }
                    _ => {}
                }
                (Some(outcome), daemon.total_failures() != failures_before)
            }
        };
        if daemon_failed {
            self.request_visible_scene_reset();
            self.request_capture_scene_reset();
        }
        let Some(outcome) = outcome else {
            self.request_capture_scene_reset();
            self.wayland
                .desktop_appearance
                .gpu_scene
                .capture_retained_scene = None;
            return Ok(None);
        };
        match &outcome {
            rendering::daemon_host::CaptureOutcome::Captured { .. } => {
                self.prune_applied_scene_history(capture_plane, true, payload.scene_id);
            }
            rendering::daemon_host::CaptureOutcome::Rejected { .. } => {
                self.request_capture_scene_reset();
                self.wayland
                    .desktop_appearance
                    .gpu_scene
                    .capture_retained_scene = None;
            }
            _ => {}
        }
        match &outcome {
            rendering::daemon_host::CaptureOutcome::Captured {
                output_id,
                width,
                height,
                bytes_written,
                ..
            } => {
                debug!(
                    event = "render_daemon_capture_completed",
                    ?node,
                    output_id,
                    width,
                    height,
                    bytes_written,
                    "completed canonical SDR retained-scene capture via render daemon"
                );
            }
            rendering::daemon_host::CaptureOutcome::Rejected { output_id, error } => {
                warn!(
                    event = "render_daemon_capture_rejected",
                    ?node,
                    output_id,
                    %error,
                    "render daemon rejected retained-scene capture"
                );
            }
            rendering::daemon_host::CaptureOutcome::DaemonFailed {
                output_id,
                reason,
                recovering,
            } => {
                warn!(
                    event = "render_daemon_capture_failed",
                    ?node,
                    output_id,
                    ?reason,
                    recovering,
                    "render daemon failed during retained-scene capture"
                );
            }
        }
        Ok(Some(outcome))
    }

    /// Consults the per-CRTC JIT vblank pacer to submit or arm a latch timer; returns false if a
    /// display trial reverted or a fatal error stopped the session so output iteration stops.
    fn schedule_or_render(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        failure_event: &'static str,
    ) -> bool {
        if self.wayland.desktop_power.display_power == crate::desktop_protocol::DisplayPower::Off
            || self.rendering_blocked_by_lock()
            || !self.render_submission.may_submit(&self.model)
        {
            return self.run_render_with_recovery(node, crtc, failure_event);
        }

        let vrr_or_tearing = self.output_wants_vrr_or_tearing(node, crtc);
        let lock_frame_urgent = self.wayland.desktop_appearance.lock_screen
            && self
                .surface(OutputKey::Kms(node, crtc))
                .is_some_and(|surface| surface.pending_lock_frame);

        let now = crate::clock::behaviour();
        let decision = {
            let Some(surface) = self.surface(OutputKey::Kms(node, crtc)) else {
                return true;
            };
            if !surface.flip.may_render() {
                return true;
            }
            if lock_frame_urgent || !crate::clock::behaviour_is_real() {
                LatchDecision::SubmitImmediately
            } else {
                surface
                    .jit_vblank()
                    .map_or(LatchDecision::SubmitImmediately, |jit| {
                        jit.plan_latch(now, vrr_or_tearing)
                    })
            }
        };

        match decision {
            LatchDecision::SubmitImmediately => {
                if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                    if let Some(jit) = surface.jit_vblank_mut() {
                        jit.disarm();
                    }
                }
                self.run_render_with_recovery(node, crtc, failure_event)
            }
            LatchDecision::ArmTimer {
                deadline,
                wait,
                target_vblank,
                budget,
            } => {
                let generation = self
                    .surface_mut(OutputKey::Kms(node, crtc))
                    .and_then(SurfaceRuntime::jit_vblank_mut)
                    .and_then(JitVblankPacer::claim_timer);
                let Some(generation) = generation else {
                    return true;
                };
                tracing::trace!(
                    event = "jit_vblank_timer_armed",
                    ?node,
                    ?crtc,
                    generation,
                    wait_us = u64::try_from(wait.as_micros()).unwrap_or(u64::MAX),
                    budget_us = u64::try_from(budget.as_micros()).unwrap_or(u64::MAX),
                    lead_us = u64::try_from(
                        target_vblank
                            .saturating_duration_since(deadline)
                            .as_micros()
                    )
                    .unwrap_or(u64::MAX),
                );
                let armed = self.loop_handle.insert_source(
                    Timer::from_duration(wait),
                    move |_, _, runtime| {
                        runtime.render_from_jit_latch(node, crtc, generation);
                        TimeoutAction::Drop
                    },
                );
                if let Err(error) = armed {
                    if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                        if let Some(jit) = surface.jit_vblank_mut() {
                            jit.disarm();
                        }
                    }
                    warn!(
                        event = "jit_vblank_timer_failed",
                        ?node,
                        ?crtc,
                        %error,
                        "falling back to immediate frame submission"
                    );
                    return self.run_render_with_recovery(node, crtc, failure_event);
                }
                true
            }
        }
    }

    fn render_from_jit_latch(&mut self, node: DrmNode, crtc: crtc::Handle, generation: u64) {
        let valid = self
            .surface_mut(OutputKey::Kms(node, crtc))
            .and_then(SurfaceRuntime::jit_vblank_mut)
            .is_some_and(|jit| jit.fire_timer(generation));
        if !valid {
            return;
        }
        let may_render = self
            .surface(OutputKey::Kms(node, crtc))
            .is_some_and(|surface| surface.flip.may_render());
        if !may_render {
            return;
        }
        let _ = self.run_render_with_recovery(node, crtc, "render_from_jit_latch_failed");
    }

    fn run_render_with_recovery(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        failure_event: &'static str,
    ) -> bool {
        if !self.rested_for_frame(node, crtc, failure_event) {
            return true;
        }
        let drawn = self.render(node, crtc);
        if self.holds_desktop() {
            // The broker draws a held desktop itself, through GLES.
            self.realtime_rest
                .worked(seeddesk_core::realtime::voluntary_switches());
        }
        if let Err(error) = drawn {
            if self.display_trial.is_some() {
                self.revert_display_trial(DisplayChangeOutcome::ApplyFailed);
                return false;
            }
            if self.recover_managed_frame_error(node, crtc, &error)
                || self.recover_vt_release_render_error(node, crtc, &error)
            {
                return true;
            }
            error!(
                event = failure_event,
                ?node,
                ?crtc,
                error = %format_args!("{error:#}")
            );
            self.running.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    fn holds_desktop(&self) -> bool {
        self.wayland
            .desktop_appearance
            .held_desktop_frame
            .filter(|request| request.presented)
            .is_some_and(|request| {
                self.held_desktop
                    .as_ref()
                    .is_some_and(|held| held.frame == request.frame)
            })
    }

    /// Whether this thread slept since its last long piece of work, so the
    /// output may be drawn now. Otherwise a timer draws it from the loop.
    fn rested_for_frame(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        failure_event: &'static str,
    ) -> bool {
        let output = (node, crtc);
        match self
            .realtime_rest
            .before_frame(output, seeddesk_core::realtime::voluntary_switches())
        {
            BeforeFrame::Draw => return true,
            BeforeFrame::Waiting => return false,
            BeforeFrame::SleepThenDraw => {}
            BeforeFrame::ArmTimer => {
                match self.loop_handle.insert_source(
                    Timer::from_duration(LOOP_REST),
                    move |_, _, runtime| {
                        runtime.realtime_rest.timer_over(output);
                        if runtime
                            .surface(OutputKey::Kms(node, crtc))
                            .is_some_and(|surface| surface.flip.may_render())
                        {
                            runtime.run_render_with_recovery(node, crtc, failure_event);
                        }
                        TimeoutAction::Drop
                    },
                ) {
                    Ok(_) => return false,
                    Err(error) => warn!(event = "realtime_rest_timer_failed", ?node, ?crtc, %error),
                }
            }
        }
        seeddesk_core::realtime::rest_current_thread();
        self.realtime_rest.slept(output);
        true
    }

    fn recover_managed_frame_error(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        error: &anyhow::Error,
    ) -> bool {
        if error
            .downcast_ref::<rendering::managed::FrameUnavailable>()
            .is_none()
        {
            return false;
        }
        if let Some(surface) = self
            .devices
            .get_mut(&node)
            .and_then(|d| d.surfaces.get_mut(&crtc))
        {
            surface.output_color.application_failed();
            surface.output_color.frame_failure = Some((
                rendering::managed::retained_payload(),
                surface.flip.damage_revision,
            ));
        }
        warn!(event="managed_frame_unavailable",?node,?crtc,%error);
        true
    }

    pub(super) fn recover_vt_release_render_error(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        error: &anyhow::Error,
    ) -> bool {
        let release_proven = self
            .render_submission
            .release_proven(VT_SWITCH_VERIFICATION.now());
        let active_vt = kernel_active_vt();
        let permission_denied = contains_permission_denied(error);
        if !is_expected_vt_release_access_loss(permission_denied, release_proven, active_vt) {
            return self.defer_unproven_access_loss(
                node,
                Some(crtc),
                "render",
                permission_denied,
                active_vt,
                format!("{error:#}"),
            );
        }

        // Failed page-flip commits consume Smithay's prepared frame and swapchain slot without
        // producing a vblank to release them; reset that abandoned state now until libseat
        // pause/activation revalidates DRM.
        if let Some(surface) = self
            .devices
            .get_mut(&node)
            .and_then(|device| device.surfaces.get_mut(&crtc))
        {
            surface.reset_jit_vblank();
            abandon_surface_frame(surface);
        }
        match active_vt {
            Some(active_vt) if active_vt != compositor_vt() => {
                self.render_submission.mark_kernel_inactive(active_vt);
            }
            None => self.render_submission.mark_kernel_state_unknown(),
            Some(_) => {}
        }
        warn!(
            event = "render_interrupted_by_vt_release",
            ?node,
            ?crtc,
            ?active_vt,
            release_proven,
            error = %format_args!("{error:#}"),
            "DRM access was revoked before libseat delivered the pause event"
        );
        true
    }

    /// Defers fatal DRM loss while active VT is still compositor VT: a foreign chvt revokes DRM
    /// master inside libseat before the pause event reaches this loop (while kernel still reports
    /// VT9), so failing frames must pause submission instead of killing the compositor.
    fn defer_unproven_access_loss(
        &mut self,
        node: DrmNode,
        crtc: Option<crtc::Handle>,
        stage: &'static str,
        permission_denied: bool,
        active_vt: Option<i32>,
        failure: String,
    ) -> bool {
        // Only a revoked master looks like this, and only while every reading
        // still names VT9: a kernel that already names another VT, or one that
        // cannot be read at all, is answered by the release proofs themselves.
        if !permission_denied || active_vt != Some(compositor_vt()) {
            return false;
        }
        let Some(epoch) = self.render_submission.begin_unproven_access_loss() else {
            return false;
        };
        let verified = failure.clone();
        let scheduled = self.loop_handle.insert_source(
            Timer::from_duration(VT_SWITCH_VERIFICATION_TIMEOUT),
            move |_, _, runtime| {
                runtime.verify_unproven_access_loss(epoch, node, crtc, &verified);
                TimeoutAction::Drop
            },
        );
        if let Err(error) = scheduled {
            error!(
                event = "access_loss_verification_timer_failed",
                epoch,
                %error,
                "the access loss can never be adjudicated, so it is answered as the fatal one"
            );
            return false;
        }
        // The commit that failed has already consumed Smithay's prepared frame
        // and swapchain slot without the vblank that normally releases them, so
        // an output left holding it would refuse every later flip.
        if let Some(device) = self.devices.get_mut(&node) {
            match crtc {
                Some(crtc) => {
                    if let Some(surface) = device.surfaces.get_mut(&crtc) {
                        surface.reset_jit_vblank();
                        abandon_surface_frame(surface);
                    }
                }
                None => {
                    for surface in device.surfaces.values_mut() {
                        surface.reset_jit_vblank();
                        abandon_surface_frame(surface);
                    }
                }
            }
        }
        warn!(
            event = "drm_access_revoked_before_pause",
            stage,
            epoch,
            ?node,
            ?crtc,
            ?active_vt,
            error = %failure,
            "rendering is closed until a libseat pause and its activation explain the revocation"
        );
        true
    }

    fn verify_unproven_access_loss(
        &mut self,
        epoch: u64,
        node: DrmNode,
        crtc: Option<crtc::Handle>,
        failure: &str,
    ) {
        let active_vt = kernel_active_vt();
        match self
            .render_submission
            .verify_unproven_access_loss(epoch, active_vt)
        {
            AccessLossVerification::Superseded => {
                info!(
                    event = "drm_access_loss_explained_by_session",
                    epoch,
                    ?node,
                    ?crtc,
                    "the session lifecycle took over the revocation and owns its recovery"
                );
            }
            AccessLossVerification::Released { observed_vt } => {
                info!(
                    event = "drm_access_loss_release_verified",
                    epoch,
                    observed_vt,
                    ?node,
                    ?crtc,
                    "the kernel named another VT, so rendering stays closed until VT9 is activated"
                );
            }
            AccessLossVerification::Unverified => {
                warn!(
                    event = "drm_access_loss_unverified",
                    epoch,
                    ?node,
                    ?crtc,
                    "the active VT could not be read; retaining a fail-closed render block until a verified session activation"
                );
            }
            AccessLossVerification::Unexplained => {
                error!(
                    event = "drm_access_lost",
                    epoch,
                    ?node,
                    ?crtc,
                    ?active_vt,
                    error = %failure,
                    "DRM access was revoked while VT9 stayed active and libseat never paused the session"
                );
                self.running.store(false, Ordering::SeqCst);
            }
        }
    }

    pub(super) fn drm_event_error(&mut self, node: DrmNode, error: DrmError) {
        let release_proven = self
            .render_submission
            .release_proven(VT_SWITCH_VERIFICATION.now());
        let active_vt = kernel_active_vt();
        let permission_denied = drm_error_is_permission_denied(&error);
        if !is_expected_vt_release_access_loss(permission_denied, release_proven, active_vt) {
            if self.defer_unproven_access_loss(
                node,
                None,
                "drm_event",
                permission_denied,
                active_vt,
                error.to_string(),
            ) {
                return;
            }
            error!(event = "drm_event_error", ?node, ?active_vt, %error);
            self.running.store(false, Ordering::SeqCst);
            return;
        }

        if let Some(device) = self.devices.get_mut(&node) {
            for surface in device.surfaces.values_mut() {
                surface.reset_jit_vblank();
                abandon_surface_frame(surface);
            }
        }
        match active_vt {
            Some(active_vt) if active_vt != compositor_vt() => {
                self.render_submission.mark_kernel_inactive(active_vt);
            }
            None => self.render_submission.mark_kernel_state_unknown(),
            Some(_) => {}
        }
        warn!(
            event = "drm_event_interrupted_by_vt_release",
            ?node,
            ?active_vt,
            release_proven,
            %error,
            "ignoring the expected DRM event error while VT access is proven released"
        );
    }

    fn render(&mut self, node: DrmNode, crtc: crtc::Handle) -> Result<()> {
        if self.wayland.desktop_power.display_power == crate::desktop_protocol::DisplayPower::Off
            || self.rendering_blocked_by_lock()
        {
            return Ok(());
        }
        let started = crate::clock::measurement();
        let _span = performance::span(Phase::FrameRender);
        let recorder = performance::recorder();
        if !self.render_submission.may_submit(&self.model) {
            recorder.increment(Counter::FramesSkipped);
            return Ok(());
        }
        let pointer = self.model.pointer();
        let display = self
            .surface(OutputKey::Kms(node, crtc))
            .map(|surface| surface.rectangle);
        let mut windows = self.wayland.window_snapshots_on(display);
        let private =
            PrivateShown::of(&windows, display, self.wayland.active_theme_is_repository());
        let suppress_effects = private.on_display
            || self.effects_disabled
            || self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive;
        let inlays = self.wayland.inlay_snapshots();
        let client_cursor_surface = self.wayland.client_cursor_surface_to_draw_at(pointer);
        let client_dnd_icon = self.wayland.client_dnd_icon_snapshot_at(pointer);
        // Displays another display mirrors keep a fixed refresh rate.
        let mirror_sources = self
            .devices
            .values()
            .flat_map(|device| device.surfaces.values())
            .filter_map(|surface| surface.mirror_of.clone())
            .collect::<Vec<_>>();

        // Evaluated before render-daemon IPC so eligible fullscreen VRR, ALLOW_TEARING, and
        // zero-composition media buffers scan out directly via KMS without touching the daemon.
        let can_render_surface = self
            .surface(OutputKey::Kms(node, crtc))
            .is_some_and(|surface| surface.flip.may_render());
        if !can_render_surface {
            recorder.increment(Counter::FramesSkipped);
            return Ok(());
        }
        if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
            surface.begin_frame();
        }
        // Only a display that scans out the daemon's swapchain hands it the
        // retained scene; one the broker draws itself would otherwise block on
        // the daemon's reply and then draw the whole frame a second time.
        let mut attempt_daemon = false;
        let mut broker_draw = self.undriven_reason(node, crtc).map(BrokerDraw::from);
        if broker_draw.is_none() {
            if let Some((output_rect, scanout_ready, overlay_planes)) =
                self.surface(OutputKey::Kms(node, crtc)).map(|surface| {
                    (
                        surface.rectangle,
                        surface.scanout.is_some(),
                        surface.overlay_planes,
                    )
                })
            {
                let covering_windows: Vec<&WindowSnapshot> = windows
                    .iter()
                    .filter(|window| rectangles_intersect(window.rectangle, output_rect))
                    .collect();
                let single_fullscreen = match covering_windows.as_slice() {
                    [window]
                        if window.rectangle == output_rect
                            && window.fitted.is_none()
                            && window
                                .visual
                                .as_ref()
                                .is_none_or(|visual| visual.is_identity()) =>
                    {
                        Some(*window)
                    }
                    _ => None,
                };
                let single_fullscreen_surface = single_fullscreen.is_some();
                let surface_opaque = single_fullscreen.is_some_and(|window| {
                    smithay::wayland::compositor::with_states(&window.surface, |states| {
                        let mut attrs = states
                            .cached_state
                            .get::<smithay::wayland::compositor::SurfaceAttributes>();
                        attrs
                            .current()
                            .opaque_region
                            .as_ref()
                            .is_some_and(|region| {
                                region.rects.iter().any(|(kind, rect)| {
                                    matches!(kind, smithay::wayland::compositor::RectangleKind::Add)
                                        && rect.loc.x <= 0
                                        && rect.loc.y <= 0
                                        && rect.size.w >= window.rectangle.width
                                        && rect.size.h >= window.rectangle.height
                                })
                            })
                    })
                });
                let scanout_plane_compatible = scanout_ready || overlay_planes > 0;
                let has_overlay_elements = !inlays.is_empty()
                    || !self.wayland.desktop_appearance.foreground.is_empty()
                    || !self
                        .wayland
                        .desktop_appearance
                        .decorative_overlay
                        .is_empty()
                    || client_dnd_icon.is_some()
                    || !self.wayland.desktop_scene.is_empty()
                    || !self.wayland.desktop_scene_rasters.is_empty()
                    || !self
                        .wayland
                        .desktop_appearance
                        .gpu_scene
                        .scene_boxes
                        .is_empty()
                    || !self
                        .wayland
                        .desktop_appearance
                        .gpu_scene
                        .scene_backdrops
                        .is_empty()
                    || !self
                        .wayland
                        .desktop_appearance
                        .gpu_scene
                        .scene_presentations
                        .is_empty()
                    || single_fullscreen.is_some_and(|window| !window.popups.is_empty());

                let bypass_daemon = self.direct_scanout_bypass_for_output(
                    node,
                    crtc,
                    single_fullscreen_surface,
                    surface_opaque,
                    scanout_plane_compatible,
                    has_overlay_elements,
                );
                if bypass_daemon {
                    broker_draw = Some(BrokerFrameReason::DirectScanout.into());
                    debug!(
                        event = "render_daemon_direct_scanout_bypass",
                        ?node,
                        ?crtc,
                        "fullscreen client buffer qualifies for direct KMS scanout; skipping render daemon IPC"
                    );
                } else {
                    attempt_daemon = self.ensure_device_render_daemon(node);
                    if !attempt_daemon {
                        broker_draw = Some(BrokerFrameReason::DaemonUnavailable.into());
                    }
                }
            }
        }

        let holds_desktop = self.holds_desktop();
        // Every transition is drawn where it stands when this frame reaches
        // the display, one refresh from now, rather than where it stood when
        // the generation last answered.
        let Some((presented_at, display)) =
            self.surface(OutputKey::Kms(node, crtc)).map(|surface| {
                (
                    crate::clock::behaviour() + refresh_period(surface.mode),
                    surface.rectangle,
                )
            })
        else {
            return Ok(());
        };
        self.wayland
            .presentation_tracks
            .windows_at(&mut windows, presented_at);
        // Only the display holding the pointer advances cursor_swing at its own refresh; advancing
        // from another output with a different refresh period would jump or stall the swing.
        if self
            .surface(OutputKey::Kms(node, crtc))
            .is_some_and(|surface| holds_pointer(surface, self.model.pointer()))
        {
            self.advance_cursor_swing(presented_at);
        }
        self.advance_cursor_companion(presented_at);
        // Particles are simulated once on the broker clock for `presented_at`. Theme particles
        // pause on displays reached by private input while an Asset Repository theme is active;
        // built-in user-enabled particles (such as typing sparks) stay active there, pausing only
        // on disabled effects, exclusive planes, lock screens, or credential prompts. Modern
        // render daemons draw per-output particles directly via
        // `SubmitFrame::particles_ring_slice`; older daemons or protected outputs where built-in
        // or pointer particles must remain visible while the daemon suppresses theme effects fall
        // back to the broker only on the display(s) those particles actually reach.
        let hard_suppress_particles = self.effects_disabled
            || self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
            || self.wayland.desktop_appearance.lock_screen
            || self.wayland.desktop_appearance.credential_prompt;
        let scene_particles = if hard_suppress_particles {
            Vec::new()
        } else if suppress_effects {
            self.wayland
                .presentation_tracks
                .built_in_particles_at(&self.wayland.desktop_appearance.gpu_scene, presented_at)
        } else {
            self.wayland
                .presentation_tracks
                .particles_at(&self.wayland.desktop_appearance.gpu_scene, presented_at)
        };
        let pointer_particles = self.pointer_particles_on(node, crtc, presented_at);
        let output_scene_particles = particles_for_output(&scene_particles, display);
        let output_pointer_particles = particles_for_output(&pointer_particles, display);
        let needs_custom_sprites = output_scene_particles
            .iter()
            .any(|p| p.custom_sprite_id != 0);
        let daemon_supports_particles = attempt_daemon
            && self
                .devices
                .get(&node)
                .and_then(DeviceRuntime::render_daemon)
                .is_some_and(|daemon| {
                    daemon.supports_frame_particles()
                        && (!needs_custom_sprites || daemon.supports_custom_particle_sprites())
                });
        let daemon_draws_particles = daemon_supports_particles
            && !(private.on_display
                && (!output_pointer_particles.is_empty() || !output_scene_particles.is_empty()));
        let (moves_window_chrome, clips_window_chrome) = self
            .devices
            .get(&node)
            .and_then(DeviceRuntime::render_daemon)
            .map_or((false, false), |daemon| {
                (daemon.moves_window_chrome(), daemon.clips_window_chrome())
            });
        let retained_scene = self
            .wayland
            .desktop_appearance
            .gpu_scene
            .retained_scene
            .as_ref();
        let held_by_broker = drawn_only_by_broker(
            &output_pointer_particles,
            &output_scene_particles,
            daemon_draws_particles,
            &self.wayland.desktop_appearance.gpu_scene,
            &self.wayland.presentation_tracks,
            presented_at,
            Some((&self.wayland.desktop_scene, display)),
            &|window, morph| {
                daemon_precheck_carries_window_chrome(
                    retained_scene,
                    moves_window_chrome,
                    clips_window_chrome,
                    window,
                    morph,
                )
            },
        );
        let mut daemon_particles = Vec::new();
        if daemon_draws_particles {
            daemon_particles.extend_from_slice(&output_scene_particles);
            let remaining = seeddesk_core::renderer_protocol::MAX_FRAME_PARTICLES
                .saturating_sub(daemon_particles.len());
            daemon_particles.extend(output_pointer_particles.iter().take(remaining).copied());
        }
        let mut daemon_presentation = None;
        if let Some(reason) = held_by_broker.filter(|_| attempt_daemon) {
            broker_draw = Some(reason.into());
        } else if attempt_daemon {
            let daemon_ready = self
                .devices
                .get_mut(&node)
                .and_then(|device| device.surfaces.get_mut(&crtc))
                .is_some_and(|surface| {
                    if let Some(jit) = surface.jit_vblank_mut() {
                        jit.disarm();
                    }
                    let inventory = surface.inventory_entry();
                    if surface.sdr_baseline_owned {
                        surface.output_color.ensure_current(&inventory);
                    } else {
                        surface.output_color.unavailable(
                            crate::desktop_protocol::OutputColorUnavailableReason::HardwareStateUnknown,
                        );
                    }
                    !rendering::managed::active()
                        || (surface.sdr_baseline_owned
                            && surface.output_color.managed_frame_ready())
                });
            let broker_notice = self
                .surface(OutputKey::Kms(node, crtc))
                .map(SurfaceRuntime::grid)
                .and_then(|grid| {
                    self.desktop_recovery_state.notice_for_grid(
                        grid,
                        self.wayland.desktop_error.is_some(),
                        self.wayland.desktop_appearance.lock_screen
                            || self.wayland.desktop_power.lock_required,
                    )
                })
                .is_some();
            match daemon_ready
                .then_some(())
                .ok_or_else(|| BrokerFrameReason::OutputColor.into())
                .and_then(|()| {
                    self.daemon_presentation(node, crtc, &windows, holds_desktop, broker_notice)
                }) {
                Ok(presentation) => daemon_presentation = Some(presentation),
                Err(draw) => broker_draw = Some(draw),
            }
            if daemon_presentation != Some(DaemonPresentation::Upload) {
                // A display scanning out, or drawn by the broker, holds no copy.
                if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                    surface.daemon_upload = None;
                }
            }
            let queued = daemon_presentation == Some(DaemonPresentation::Scanout)
                && match self.try_daemon_scanout(
                    node,
                    crtc,
                    started,
                    &windows,
                    &inlays,
                    client_cursor_surface.as_ref(),
                    client_dnd_icon.as_ref(),
                    &daemon_particles,
                    presented_at,
                ) {
                    Ok(Ok(())) => true,
                    Ok(Err(draw)) => {
                        broker_draw = Some(draw);
                        false
                    }
                    Err(error) => {
                        broker_draw = Some(BrokerFrameReason::FrameError.into());
                        warn!(
                            event = "render_daemon_submit_frame_error",
                            ?node,
                            ?crtc,
                            error = %format_args!("{error:#}"),
                            "render daemon frame failed; the broker draws this frame and keeps every Wayland client"
                        );
                        false
                    }
                };
            if queued {
                if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                    surface.daemon_background.forget();
                }
                return Ok(());
            }
        }
        // A daemon frame no display can scan out is copied into a texture
        // the broker draws as this frame, with the pointer in front.
        let daemon_frame = if daemon_presentation == Some(DaemonPresentation::Upload) {
            match self.try_daemon_upload(
                node,
                crtc,
                &windows,
                &inlays,
                client_dnd_icon.as_ref(),
                &daemon_particles,
                presented_at,
            ) {
                Ok(Ok(frame)) => Some(frame),
                Ok(Err(draw)) => {
                    broker_draw = Some(draw);
                    None
                }
                Err(error) => {
                    broker_draw = Some(BrokerFrameReason::FrameError.into());
                    warn!(
                        event = "render_daemon_upload_failed",
                        ?node,
                        ?crtc,
                        error = %format_args!("{error:#}"),
                        "the render daemon's frame could not be copied; the broker draws this frame and keeps every Wayland client"
                    );
                    None
                }
            }
        } else {
            None
        };
        if daemon_presentation != Some(DaemonPresentation::Upload) {
            if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                surface.daemon_upload = None;
            }
        }
        let broker_reason = if daemon_frame.is_some() {
            self.leave_daemon_scanout(node, crtc);
            self.note_drawer(node, crtc, Drawer::Daemon);
            None
        } else {
            self.leave_daemon_scanout(node, crtc);
            let draw = broker_draw.unwrap_or_else(|| BrokerFrameReason::DaemonUnavailable.into());
            let reason = draw.reason;
            if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                surface.broker_draws_instead(reason);
            }
            self.note_drawer(node, crtc, Drawer::Broker(draw));
            Some(reason)
        };
        let background_frame = match broker_reason {
            Some(reason) if !suppress_effects => {
                self.daemon_background_frame(node, crtc, &windows, reason)
            }
            _ => {
                if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                    surface.daemon_background.forget();
                }
                None
            }
        };
        if let Some(reason) = broker_reason.filter(|_| background_frame.is_none()) {
            let unprotected = self.world_display_unprotected(reason, private);
            self.output_left_world(node, crtc, unprotected);
            self.settle_world_wakes(node);
        }
        let held_desktop = self
            .wayland
            .desktop_appearance
            .held_desktop_frame
            .filter(|request| request.presented)
            .and_then(|request| {
                self.held_desktop
                    .as_ref()
                    .filter(|held| held.frame == request.frame)
            });
        let Some(device) = self.devices.get_mut(&node) else {
            return Ok(());
        };
        let Some(surface) = device.surfaces.get_mut(&crtc) else {
            return Ok(());
        };
        if !surface.flip.may_render() {
            recorder.increment(Counter::FramesSkipped);
            return Ok(());
        }
        if let Some(jit) = surface.jit_vblank_mut() {
            jit.disarm();
        }
        let output_key = performance::normalized_key(&surface.output.name());
        let _output_span = performance::keyed_span(KeyedGroup::Output, output_key.clone());
        if let Some(reason) = broker_reason {
            record_output_count(&output_key, &format!("broker_frames.{}", reason.key()), 1);
        }
        // What the GPU spends on this frame, from its composition to its last
        // draw, read on a later frame once the driver has it.
        let gpu_timing = rendering::GpuTimingScope::frame(&device.gpu_timer, &output_key);
        let grid = surface.grid();
        // Where this display hangs its pointer drawing from: the pointer, or,
        // on a display the companion strayed onto, the companion.
        let displayed = self.wayland.display_cursor(pointer, grid);
        let cursor_at = displayed.at;
        let shown_cursor = super::cursor_swing::shown(
            &self.wayland.desktop_appearance.cursor,
            displayed.live.as_ref(),
        );
        let gpu_scene = self
            .wayland
            .presentation_tracks
            .scene_at(&self.wayland.desktop_appearance.gpu_scene, presented_at);
        let mut particles = scene_particles;
        particles.extend(pointer_particles);
        let _color_scope = device
            .raster_textures
            .managed
            .enter(&device.renderer)
            .map_err(rendering::managed::unavailable)?;
        if surface.output_color.frame_failure
            == Some((
                rendering::managed::retained_payload(),
                surface.flip.damage_revision,
            ))
        {
            return Ok(());
        }
        surface.output_color.frame_failure = None;
        let inventory = surface.inventory_entry();
        if surface.sdr_baseline_owned {
            surface.output_color.ensure_current(&inventory);
        } else {
            surface.output_color.unavailable(
                crate::desktop_protocol::OutputColorUnavailableReason::HardwareStateUnknown,
            );
        }
        if rendering::managed::active() {
            ensure!(
                surface.sdr_baseline_owned,
                rendering::managed::unavailable("native SDR baseline is unavailable")
            );
            ensure!(
                surface.output_color.managed_frame_ready(),
                rendering::managed::unavailable(
                    "selected physical color resources are unavailable"
                )
            );
        }
        let magnifier = Magnifier::new(self.wayland.desktop_appearance.zoom_percent, pointer)
            .with_anchor(self.wayland.desktop_appearance.zoom_anchor);
        let unmagnified = rendering::unmagnified_element(
            &mut device.renderer,
            &mut device.raster_textures,
            &mut surface.unmagnified_art,
            &self.wayland.desktop_appearance.unmagnified,
            self.wayland.desktop_unmagnified_revision,
            grid,
            magnifier,
        );
        let effect = self.wayland.desktop_appearance.gpu_scene.effect.as_ref();
        // A daemon frame already holds the screen effect.
        let effect_active = daemon_frame.is_none()
            && unmagnified.is_none()
            && !suppress_effects
            && surface.effect_watchdog.enabled(effect);
        let magnification_active =
            self.wayland.desktop_appearance.zoom_percent.unwrap_or(100) > 100;
        let cursor_lut_bypass_eligible = !effect_active
            && !magnification_active
            && surface.mirror_of.is_none()
            && surface.cursor_planes > 0
            && client_cursor_surface
                .as_ref()
                .is_none_or(|cursor| cursor.withheld)
            && !rendering::managed::active();
        let cursor_color = if cursor_lut_bypass_eligible {
            surface
                .output_color
                .declaration
                .as_ref()
                .and_then(|decl| {
                    rendering::cursor_lut::OutputCursorColor::from_output_color_declaration(
                        decl,
                        seeddesk_core::color::AlphaMode::Premultiplied,
                    )
                    .ok()
                })
                .unwrap_or_else(|| rendering::cursor_lut::OutputCursorColor {
                    alpha_mode: seeddesk_core::color::AlphaMode::Premultiplied,
                    ..rendering::cursor_lut::OutputCursorColor::identity()
                })
        } else {
            rendering::cursor_lut::OutputCursorColor {
                alpha_mode: seeddesk_core::color::AlphaMode::Premultiplied,
                ..rendering::cursor_lut::OutputCursorColor::identity()
            }
        };
        let broker_notice = self.desktop_recovery_state.notice_for_grid(
            grid,
            self.wayland.desktop_error.is_some(),
            self.wayland.desktop_appearance.lock_screen || self.wayland.desktop_power.lock_required,
        );
        let compose = performance::span(Phase::FrameCompose);
        let asked_background = background_frame.is_some();
        let daemon_background = background_frame.and_then(|frame| {
            let daemon = device.render_daemon.as_ref()?;
            surface
                .daemon_background
                .show(&mut device.renderer, daemon, frame)
        });
        if asked_background && daemon_background.is_none() {
            surface.daemon_background_refused();
        }
        let elements = if let Some(daemon_frame) = daemon_frame.as_ref() {
            // The daemon drew everything but the pointer.
            let mut occlusion_budget = rendering::MAX_OCCLUDING_RUNS;
            let mut elements = rendering::pointer_elements(
                &mut device.renderer,
                grid,
                rendering::PointerComposition {
                    pointer: cursor_at,
                    cursor: shown_cursor,
                    client_cursor_surface: client_cursor_surface.as_ref(),
                    companion: &displayed.companion,
                    cursor_art: &mut surface.cursor_art,
                    cursor_plane: &mut surface.cursor_plane,
                    cursor_lut: match &mut surface.backing {
                        OutputBacking::Kms { cursor_lut, .. } => Some((cursor_lut, cursor_color)),
                        #[cfg(test)]
                        OutputBacking::Virtual => None,
                    },
                },
                &mut occlusion_budget,
            );
            elements.push(SeedDeskRenderElement::from(daemon_frame.clone()));
            elements
        } else {
            frame_elements(
                &mut device.renderer,
                &mut device.raster_textures,
                grid,
                FrameComposition {
                    gpu_scene: &gpu_scene,
                    public_capture: false,
                    background_rgba: self.wayland.desktop_appearance.background_rgba,
                    pointer: cursor_at,
                    cursor: shown_cursor,
                    client_cursor_surface: client_cursor_surface.as_ref(),
                    companion: &displayed.companion,
                    client_dnd_icon: client_dnd_icon.as_ref(),
                    cursor_art: &mut surface.cursor_art,
                    cursor_plane: &mut surface.cursor_plane,
                    cursor_lut: match &mut surface.backing {
                        OutputBacking::Kms { cursor_lut, .. } => Some((cursor_lut, cursor_color)),
                        #[cfg(test)]
                        OutputBacking::Virtual => None,
                    },
                    foreground_art: &mut surface.foreground_art,
                    foreground: &self.wayland.desktop_appearance.foreground,
                    foreground_revision: self.wayland.desktop_foreground_revision,
                    overlay_art: &mut surface.overlay_art,
                    decorative_overlay: &self.wayland.desktop_appearance.decorative_overlay,
                    overlay_revision: self.wayland.desktop_overlay_revision,
                    broker_notice,
                    scene: &self.wayland.desktop_scene,
                    scene_rasters: &self.wayland.desktop_scene_rasters,
                    scene_revision: self.wayland.desktop_scene_revision,
                    scene_plane: self.wayland.desktop_appearance.scene_plane,
                    scene_art: &mut surface.scene_art,
                    inlays: &inlays,
                    background: &self.wayland.desktop_background,
                    background_rasters: &self.wayland.desktop_background_rasters,
                    background_revision: self.wayland.desktop_background_revision,
                    background_art: &mut surface.background_art,
                    background_layer: (!suppress_effects).then(|| {
                        (
                            &mut surface.background_layer,
                            crate::clock::drawing_monotonic(),
                        )
                    }),
                    daemon_background,
                    windows: &windows,
                    held_desktop: held_desktop.map(|held| HeldFrameComposition {
                        rasters: &held.rasters,
                        revision: held.revision,
                    }),
                    particles: &particles,
                },
            )
        };
        if let Some(cache) = surface.cursor_lut() {
            debug!(
                event = "kms_cursor_lut_stats",
                output = %surface.output.name(),
                hits = cache.cache_hits(),
                misses = cache.cache_misses(),
                identity_bypasses = cache.identity_bypasses(),
                color_active = cache.cached_color_key().is_some_and(|key| key.active),
            );
        }
        let elements = fit_output_elements(
            surface,
            unmagnified,
            elements,
            grid,
            self.wayland.desktop_appearance.background_rgba,
            magnifier,
        );
        surface.effect_watchdog.sampling = effect_active;
        let (effect_grid, effect_pointer) = effect_grid(surface, grid, pointer);
        let effect_pointer = withheld_pointer(effect_pointer, private);
        let (mut elements, effect_states) = apply_output_effect(
            &mut device.renderer,
            &device.raster_textures.gpu,
            effect_grid,
            elements,
            effect.filter(|_| effect_active),
            effect_pointer,
            if surface.mirror_of.is_some() {
                [0.0, 0.0, 0.0, 1.0]
            } else {
                rendering::managed::shell_rgba(self.wayland.desktop_appearance.background_rgba)
            },
        )
        .map_err(|error| {
            if rendering::managed::active() {
                rendering::managed::unavailable(error)
            } else {
                error
            }
        })?;
        // Keep a CPU-LUT-transformed hardware cursor plane element above
        // `apply_output_color` so it is never double-transformed and stays
        // eligible for KMS cursor-plane scanout without full-frame repaints.
        let mut bypassed_cursor_elements = Vec::new();
        // A daemon frame already holds the output's colour transform.
        let prepared_color = surface
            .output_color
            .prepared
            .as_ref()
            .filter(|_| daemon_frame.is_none());
        if cursor_lut_bypass_eligible && prepared_color.is_some() {
            let mut scene_elements = Vec::with_capacity(elements.len());
            for element in elements {
                if matches!(element, rendering::OutputEffectElement::Unchanged(_))
                    && smithay::backend::renderer::element::Element::kind(&element)
                        == smithay::backend::renderer::element::Kind::Cursor
                {
                    bypassed_cursor_elements
                        .push(rendering::OutputColorElement::Unchanged(element));
                } else {
                    scene_elements.push(element);
                }
            }
            elements = scene_elements;
        }
        let colored = apply_output_color(
            &mut device.renderer,
            prepared_color,
            effect_grid,
            elements,
            if surface.mirror_of.is_some() {
                [0.0, 0.0, 0.0, 1.0]
            } else {
                rendering::managed::shell_rgba(self.wayland.desktop_appearance.background_rgba)
            },
        );
        let (mut elements, color_states) = match colored {
            Ok(result) => result,
            Err(error) => {
                surface.output_color.application_failed();
                return Err(if rendering::managed::active() {
                    rendering::managed::unavailable(error)
                } else {
                    error
                });
            }
        };
        if !bypassed_cursor_elements.is_empty() {
            bypassed_cursor_elements.extend(elements);
            elements = bypassed_cursor_elements;
        }

        drop(compose);
        recorder.count(Counter::RenderElements, elements.len() as u64);
        let submit = performance::span(Phase::FrameSubmit);
        // FramePaint (damage, plane assignment, drawing, driver waits) is timed separately from
        // FrameSubmit (atomic commit) to distinguish renderer/driver bottlenecks;
        // frame_paint_begins() clears accumulators from any earlier partial failure.
        performance::frame_paint_begins();
        let paint = performance::span(Phase::FramePaint);
        let clear = if surface.mirror_of.is_some() {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            rendering::managed::shell_rgba(self.wayland.desktop_appearance.background_rgba)
        };
        let mut flags = scanout_flags(
            rendering::managed::active() || surface.output_color.prepared.is_some(),
            magnifier.magnifies(grid),
        );
        // A lock or credential plane stands over every window, so nothing
        // beneath it decides how the display presents.
        let presentation = if self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive {
            OutputPresentation::default()
        } else {
            self.wayland.output_presentation(surface.rectangle)
        };
        let independent = surface.mirror_of.is_none()
            && !mirror_sources
                .iter()
                .any(|source| *source == surface.output.name());
        update_adaptive_sync(surface, presentation.immersive, independent);
        let tearing = presentation.tearing
            && surface
                .managed()
                .with_compositor(|compositor| compositor.tearing_available());
        if tearing {
            flags |= smithay::backend::drm::compositor::FrameFlags::ALLOW_TEARING;
        }
        let result = surface
            .managed()
            .render_frame(&mut device.renderer, &elements, clear, flags);
        drop(paint);
        // Recorded unconditionally for every frame_paint (including no-damage and partial failures)
        // so frame-paint averages share a consistent denominator.
        performance::frame_paint_ends(&output_key);
        drop(gpu_timing);
        rendering::collect_gpu_timings(&mut device.renderer, &device.gpu_timer);
        let result =
            match result.with_context(|| format!("render frame for {}", surface.output.name())) {
                Ok(result) => result,
                Err(error) => {
                    surface.output_color.application_failed();
                    return Err(error);
                }
            };
        surface.output_color.application_ready();
        if matches!(result.primary_element, PrimaryPlaneElement::Element(_)) {
            recorder.increment(Counter::FramesScannedOut);
        }
        if !result.overlay_elements.is_empty() {
            recorder.increment(Counter::FramesOverlayPlaned);
        }
        // Whether this frame carried the cursor decides both what the counter
        // says about the display doing that work itself and whether a pointer
        // motion still waiting for the cursor has anything to wait for.
        let planed = result.cursor_element.is_some();
        if planed {
            recorder.increment(Counter::FramesCursorPlaned);
        }
        performance::frame_carried_cursor(&output_key, planed);
        // Records swapchain format and sync status so fixed-cost frame_paint spikes can be
        // attributed to renderer work vs driver waits.
        if let PrimaryPlaneElement::Swapchain(swapchain) = &result.primary_element {
            let format = swapchain.buffer().format();
            surface.scanout = Some(ScanoutBufferFormat {
                code: format.code as u32,
                modifier: u64::from(format.modifier),
            });
        }
        if result.needs_sync() {
            recorder.increment(Counter::FramesUnfenced);
            // Without an exportable render fence KMS cannot wait for compositor GPU work, so wait
            // synchronously before scanout commit to avoid displaying partly drawn swapchain
            // pixels.
            if let PrimaryPlaneElement::Swapchain(primary) = &result.primary_element {
                while primary.sync.wait().is_err() {}
            }
        }
        let mut states = result.states.clone();
        for source in effect_states.into_iter().chain(color_states) {
            states.states.extend(source.states);
        }
        let mut submission = collect_output_presentation(
            &surface.output,
            &windows,
            &inlays,
            client_cursor_surface.as_ref(),
            client_dnd_icon.as_ref(),
            &states,
        );
        submission.output_color = surface.output_color.submission();
        submission.variable_refresh = surface.adaptive_sync.active();
        submission.tearing = tearing;
        submission.color_state_revision = self.wayland.state_revision;
        submission.source_domain = device.raster_textures.managed.domain();
        if result.is_empty {
            recorder.increment(Counter::FramesEmpty);
            surface.frame_rendered(false);
            // No-damage frames queue no flip and get no vblank, which would stall clients waiting
            // on frame callbacks; arm an idle wake for the next refresh (cancelled by any earlier
            // flip so it cannot drain subsequent callbacks).
            let mode_period = refresh_period(surface.mode);
            let now = crate::clock::behaviour();
            let due = surface.jit_vblank().map_or(mode_period, |jit| {
                jit.idle_wake_after(now, mode_period, surface.adaptive_sync.active() || tearing)
            });
            if let Some(generation) = surface.flip.claim_idle_frame_callbacks() {
                self.arm_idle_frame_callbacks(node, crtc, generation, due);
            }
            return Ok(());
        }
        // Capture the exact state sampled by this render in submission.observation; shared
        // pointer/generation state may advance before flip completion and is not a consumed-input
        // receipt.
        submission.observation = Some(surface.frame_observation.begin(ObservedComposition {
            state_revision: self.wayland.state_revision,
            scene_revision: self.wayland.desktop_scene_revision,
            pointer,
            dispatched_pointer: self.wayland.pointer_positions.input,
            generation_motion_pending: self.desktop_motion_owed,
            consumed_input: self.input_consumption.watermark(),
        }));
        let queue = performance::span(Phase::FrameQueue);
        surface
            .managed()
            .queue_frame(submission)
            .with_context(|| format!("queue frame for {}", surface.output.name()))?;
        if self.wayland.desktop_appearance.lock_screen {
            surface.pending_lock_frame = false;
        }
        drop(queue);
        drop(submit);
        recorder.increment(Counter::FramesQueued);
        let elapsed = crate::clock::measured_since(started);
        if let Some(jit) = surface.jit_vblank_mut() {
            jit.record_frame_duration(elapsed);
        }
        if effect_active
            && surface
                .effect_watchdog
                .frame(elapsed, refresh_period(surface.mode))
        {
            record_output_count(&output_key, "effect_dropped_over_budget", 1);
            surface.flip.damaged();
            warn!(event="desktop_effect_dropped", output=%surface.output.name());
        }
        if effect_active {
            record_output_count(&output_key, "effect_frames", 1);
        }
        if elapsed > refresh_period(surface.mode) {
            recorder.increment(Counter::FramesOverBudget);
            // The session counter says how often; this says which display,
            // and how long its missed frames ran, so displays with different
            // budgets stop sharing one undifferentiated number.
            let nanoseconds = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
            recorder.record_keyed(
                KeyedGroup::Output,
                &format!("{output_key}.frames_over_budget"),
                1,
                nanoseconds,
                nanoseconds,
            );
        }
        surface.frame_rendered(true);
        self.model.frame_submitted(surface.model_index);
        debug!(event = "frame_submitted", device = ?node, output = %surface.output.name());
        if self.wayland.desktop_appearance.lock_screen {
            self.clear_lock_frame_grace_if_satisfied();
        }
        Ok(())
    }

    pub(super) fn page_flip(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        metadata: &mut Option<smithay::backend::drm::DrmEventMetadata>,
    ) {
        let _span = performance::span(Phase::PageFlip);
        // Before anything this handler does, so the wait a display's picture
        // made somebody sit through includes however long the broker took to
        // get here rather than starting after it.
        let handled = performance::monotonic_now();
        performance::recorder().increment(Counter::PageFlips);
        let source_domain = self
            .devices
            .get(&node)
            .and_then(|device| device.raster_textures.managed.domain());
        let mut daemon_slot = None;
        // A swinging pointer, a companion on the run, or a pointer falling
        // asleep is drawn again at every refresh of the display holding it.
        self.damage_for_pointer_motion(OutputKey::Kms(node, crtc));
        let (may_render, output, rectangle) = {
            let Some(surface) = self
                .devices
                .get_mut(&node)
                .and_then(|device| device.surfaces.get_mut(&crtc))
            else {
                return;
            };
            // A flip of the render daemon's frame carries its own feedback;
            // Smithay's compositor queued nothing for it.
            let output_key = performance::normalized_key(&surface.output.name());
            let daemon_flip = surface.daemon_scanout_mut().and_then(|state| {
                take_completed_daemon_flip(state, &output_key, performance::recorder())
            });
            let submission = match daemon_flip {
                Some(flip) => {
                    daemon_slot = Some(flip.slot);
                    Ok(Some(flip.submission))
                }
                None => surface.managed().frame_submitted(),
            };
            let submission = match submission {
                Ok(submission) => submission,
                Err(error) => {
                    error!(event = "page_flip_finalize_failed", output = %surface.output.name(), %error);
                    if self.display_trial.is_some() {
                        self.revert_display_trial(DisplayChangeOutcome::ApplyFailed);
                    } else {
                        self.running.store(false, Ordering::SeqCst);
                    }
                    return;
                }
            };
            let cancelled_idle_timer = surface.flip.flip_completed();
            if cancelled_idle_timer {
                performance::recorder().increment(Counter::IdleFrameCallbackTimersCancelled);
                record_output_count(&output_key, "idle_frame_callback_timers_cancelled", 1);
            }
            self.model.page_flip_completed(surface.model_index);
            // Keep at debug! (below journal level): logging every flip at 144 Hz would flood the
            // journal inside the frame-budget loop.
            debug!(
                event = "page_flip_completed",
                output = %surface.output.name(),
                sequence = metadata.as_ref().map(|value| value.sequence)
            );
            if let Some(mut submission) = submission {
                let sequence = surface
                    .presentation_sequence
                    .extend(metadata.as_ref().map(|metadata| metadata.sequence));
                let observation = submission.observation.take();
                let inventory = surface.inventory_entry();
                let domain_current = submission.source_domain == source_domain;
                if domain_current {
                    surface.output_color.complete(
                        submission.output_color.take(),
                        &inventory,
                        submission.color_state_revision,
                    );
                }
                surface.displayed_client_buffers =
                    submission.presented(*metadata, sequence, refresh_period(surface.mode));
                if let Some(observation) = observation.filter(|_| domain_current) {
                    let connector = match &surface.backing {
                        OutputBacking::Kms { connector, .. } => u32::from(*connector),
                        #[cfg(test)]
                        OutputBacking::Virtual => {
                            unreachable!("virtual output received a KMS flip")
                        }
                    };
                    surface.frame_observation.complete(
                        observation,
                        ObservedFrameCompletionKind::Scanout {
                            sequence,
                            device: node.dev_id(),
                            connector,
                            crtc: u32::from(crtc),
                            raw_sequence: metadata.as_ref().map(|value| value.sequence),
                        },
                    );
                }
            }
            // One effect frame per actual flip keeps a moving effect's time
            // uniform moving on an idle desktop; a still effect is drawn
            // only when what is under it changes, and the watchdog ends that
            // schedule when dropped.
            if surface.effect_watchdog.owes_frame_after_flip() {
                surface.flip.damaged();
            }
            // A transition still on its way, or a picture the daemon says
            // moves by itself, is drawn again at every refresh until it
            // stands, whether or not anything else changes.
            if surface.daemon_owes_frame_after_flip()
                || self.wayland.presentation_tracks.moving(
                    &self.wayland.desktop_appearance.gpu_scene,
                    crate::clock::behaviour(),
                )
            {
                surface.flip.damaged();
            }
            let may_render = surface.flip.may_render();
            let now = crate::clock::behaviour();
            let now_monotonic = crate::clock::behaviour_monotonic();
            let vblank_time = metadata
                .as_ref()
                .and_then(|metadata| match metadata.time {
                    smithay::backend::drm::DrmEventTime::Monotonic(completed) => {
                        let lag = now_monotonic.saturating_sub(completed);
                        now.checked_sub(lag)
                    }
                    smithay::backend::drm::DrmEventTime::Realtime(_) => None,
                })
                .unwrap_or(now);
            // How often this display received a frame, beside how long each
            // frame took. A frame that renders inside its budget and reaches
            // the screen several refreshes after the one before it is invisible
            // to every duration here, and is what somebody means when they say
            // the desktop does not keep up with their monitor.
            //
            // In refresh periods where the display's own counter has proved it
            // can answer that, and in milliseconds always. The second needs
            // nothing from the display and is measured on the clock the person
            // was on, so a broker that was too busy to notice the vblank is
            // counted in the wait rather than hidden by it.
            let mut missed_vblanks = 0;
            if let Some(interval) = surface.flip_cadence.presented(
                VblankReading {
                    sequence: metadata.as_ref().map(|metadata| metadata.sequence),
                    completed: metadata.as_ref().and_then(|metadata| match metadata.time {
                        smithay::backend::drm::DrmEventTime::Monotonic(time) => Some(time),
                        // A realtime stamp is on a clock that can be stepped
                        // between two flips, and a counter must not be doubted
                        // because somebody set the date.
                        smithay::backend::drm::DrmEventTime::Realtime(_) => None,
                    }),
                    handled,
                    refresh: refresh_period(surface.mode),
                },
                may_render,
            ) {
                missed_vblanks = interval.missed;
                if let Some(periods) = interval.periods {
                    performance::recorder().record_flip_cadence(&output_key, periods);
                    performance::recorder().count(Counter::VblanksMissed, interval.missed);
                    record_output_count(
                        &output_key,
                        Counter::VblanksMissed.name(),
                        interval.missed,
                    );
                }
                performance::recorder().record_keyed_duration(
                    performance::KeyedGroup::PresentationInterval,
                    &output_key,
                    interval.elapsed,
                );
                // CPU submission alone cannot see a costly GPU shader. A frame
                // already owed at the preceding flip also observes missed scanout
                // periods; ordinary idle output intervals are never charged.
                if surface.effect_watchdog.sampling
                    && interval.awaited
                    && surface.effect_watchdog.scanout_frame(
                        if interval.missed > 0
                            || interval.elapsed > refresh_period(surface.mode) * 2
                        {
                            refresh_period(surface.mode) * 2
                        } else {
                            refresh_period(surface.mode)
                        },
                        refresh_period(surface.mode),
                    )
                {
                    record_output_count(&output_key, "effect_dropped_over_budget", 1);
                    surface.flip.damaged();
                    warn!(event="desktop_effect_dropped", output=%surface.output.name());
                }
                if interval.awaited {
                    performance::recorder()
                        .record_stall(performance::Stall::FrameWait, interval.elapsed);
                }
            }
            let mode_refresh = refresh_period(surface.mode);
            if let Some(jit) = surface.jit_vblank_mut() {
                jit.record_vblank(vblank_time, mode_refresh, missed_vblanks);
            }
            (
                surface.flip.may_render(),
                surface.output.clone(),
                surface.rectangle,
            )
        };
        let daemon_scanning = self
            .surface(OutputKey::Kms(node, crtc))
            .and_then(SurfaceRuntime::daemon_scanout)
            .is_some_and(|state| state.active);
        if let Some(daemon) = self.render_daemon_mut(node) {
            match daemon_slot {
                // The slot now on screen stays pinned; the one it replaced is free.
                Some(slot) => daemon.mark_slot_displayed(u32::from(crtc), slot),
                // The broker's own frame replaced whatever the daemon showed.
                None if !daemon_scanning => daemon.clear_scanout_slots(u32::from(crtc)),
                None => {}
            }
        }
        self.send_frame_callbacks(&output, rectangle, FrameCallbackCause::PageFlip);
        self.complete_screen_copies(&output, true);
        self.commit_staged_render_daemon_on_vblank(node);
        self.maybe_ready();
        if may_render {
            let _ = self.schedule_or_render(node, crtc, "render_after_flip_failed");
        }
        // Flush desktop motion only after queueing the frame, never before: cursor moves from
        // broker state immediately, and a generation round-trip beforehand would stall every frame.
        self.flush_pending_desktop_motion();
    }

    /// Drains frame callbacks for clients assigned to this output; a surface spanning an output
    /// seam is clocked solely by its wl_output.enter output, never by other outputs drawing part of
    /// it.
    pub(in crate::compositor) fn send_frame_callbacks(
        &self,
        output: &Output,
        rectangle: Rect,
        cause: FrameCallbackCause,
    ) -> FrameCallbackReport {
        let _span = performance::span(Phase::FrameCallbacks);
        let mut report = FrameCallbackReport::default();
        let now: Duration = crate::clock::behaviour_monotonic();
        let mut route =
            |surface: &WlSurface, tree_rectangle: Rect, callback_output: Option<&Output>| {
                if callback_output != Some(output) {
                    if rectangles_intersect(tree_rectangle, rectangle) {
                        report.cross_output_suppressed = report
                            .cross_output_suppressed
                            .saturating_add(pending_frame_callbacks(surface));
                    }
                    return;
                }
                report.trees = report.trees.saturating_add(1);
                let before = pending_frame_callbacks(surface);
                // Returns None for synthetic primary scanout so Smithay's overdue path drains
                // callbacks under single-output routing instead of marking every subsurface as
                // scanned out on this output.
                send_frames_surface_tree(surface, output, now, Some(Duration::ZERO), |_, _| None);
                let after = pending_frame_callbacks(surface);
                report.callbacks = report
                    .callbacks
                    .saturating_add(before.saturating_sub(after));
            };
        let hidden_sources = self
            .wayland
            .windows
            .iter()
            .filter(|window| !window.presented())
            .filter_map(|window| {
                if self.wayland.window_is_controlled(window.id) {
                    self.wayland.controlled_window_snapshot(window.id)
                } else if self.window_is_captured(window.id) {
                    self.wayland.capture_window_snapshot(window.id)
                } else {
                    None
                }
            });
        for window in self
            .wayland
            .window_snapshots()
            .into_iter()
            .chain(hidden_sources)
        {
            route(
                &window.surface,
                window.rectangle,
                window.callback_output.as_ref(),
            );
            // A menu animates its own hover highlights and submenus, so its
            // surfaces need the same frame callbacks the window gets.
            for popup in &window.popups {
                route(
                    &popup.surface,
                    popup.rectangle,
                    window.callback_output.as_ref(),
                );
            }
        }
        for inlay in self.wayland.inlay_snapshots() {
            route(
                &inlay.surface,
                inlay.rectangle,
                inlay.callback_output.as_ref(),
            );
        }
        if let Some(cursor) = self.wayland.visible_client_cursor_surface_snapshot() {
            route(
                &cursor.surface,
                cursor.rectangle,
                cursor.callback_output.as_ref(),
            );
        }
        if let Some(icon) = self.wayland.client_dnd_icon_snapshot() {
            route(&icon.surface, icon.rectangle, icon.callback_output.as_ref());
        }
        let recorder = performance::recorder();
        recorder.count(Counter::FrameCallbackTreesVisited, report.trees);
        recorder.count(Counter::FrameCallbacks, report.callbacks);
        recorder.count(
            Counter::CrossOutputFrameCallbacksSuppressed,
            report.cross_output_suppressed,
        );
        match cause {
            FrameCallbackCause::PageFlip => {
                recorder.count(Counter::FrameCallbacksWithFlip, report.callbacks)
            }
            FrameCallbackCause::IdleTimer => {
                recorder.count(Counter::FrameCallbacksWithoutFlip, report.callbacks)
            }
        }
        let output_key = performance::normalized_key(&output.name());
        record_output_count(&output_key, "frame_callback_trees_visited", report.trees);
        record_output_count(&output_key, "frame_callbacks", report.callbacks);
        record_output_count(
            &output_key,
            match cause {
                FrameCallbackCause::PageFlip => "frame_callbacks_with_flip",
                FrameCallbackCause::IdleTimer => "frame_callbacks_without_flip",
            },
            report.callbacks,
        );
        record_output_count(
            &output_key,
            "cross_output_frame_callbacks_suppressed",
            report.cross_output_suppressed,
        );
        report
    }

    /// What a completed page flip does for every client of a headless
    /// session's displays, which no device scans out: each is told it may
    /// draw its next frame, on the display it hears through `wl_output.enter`.
    #[cfg(test)]
    pub(in crate::compositor) fn present_virtual_frame_callbacks(&mut self) {
        let outputs = self
            .virtual_outputs
            .values()
            .map(|surface| (surface.output.clone(), surface.rectangle))
            .collect::<Vec<_>>();
        for (output, rectangle) in outputs {
            self.send_frame_callbacks(&output, rectangle, FrameCallbackCause::PageFlip);
            self.complete_screen_copies(&output, true);
        }
    }

    /// Arms a wakeup at the next refresh to deliver pending frame callbacks when an empty frame
    /// queued no flip.
    fn arm_idle_frame_callbacks(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        generation: u64,
        due: Duration,
    ) {
        let armed =
            self.loop_handle
                .insert_source(Timer::from_duration(due), move |_, _, runtime| {
                    runtime.deliver_idle_frame_callbacks(node, crtc, generation);
                    TimeoutAction::Drop
                });
        if let Err(error) = armed {
            // The claim is given back, so the next frame that composes to
            // nothing asks again rather than waiting on a wake-up that will
            // never come.
            if let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) {
                surface.flip.release_idle_frame_callbacks(generation);
            }
            error!(
                event = "idle_frame_callback_timer_failed",
                ?node,
                %error,
                "a display that composed no new frame cannot be woken to release its clients' \
                 frame callbacks, so an application waiting for one stands still until something \
                 else repaints that display"
            );
        }
    }

    /// Delivers owed idle frame callbacks regardless of current visibility: a spurious wakeup costs
    /// one unseen frame, whereas skipping it leaves the client stalled until unrelated repaint.
    fn deliver_idle_frame_callbacks(&mut self, node: DrmNode, crtc: crtc::Handle, generation: u64) {
        if self.idle_refresh_passed(OutputKey::Kms(node, crtc), generation) {
            self.schedule_or_render(node, crtc, "render_failed");
        }
    }

    /// Delivers owed callbacks after an idle refresh and re-checks pointer-motion damage so a
    /// swinging pointer pausing at an arc endpoint (producing an empty frame without a vblank) does
    /// not freeze mid-air.
    pub(super) fn idle_refresh_passed(&mut self, key: OutputKey, generation: u64) -> bool {
        let Some(surface) = self.surface_mut(key) else {
            return false;
        };
        // A flip after this timer was armed has already supplied the callback.
        // The logical claim was retired there; the old kernel timer merely
        // reaches this no-op and cannot touch a newer timer's claim.
        if !surface.flip.release_idle_frame_callbacks(generation) {
            return false;
        }
        let output = surface.output.clone();
        let rectangle = surface.rectangle;
        self.send_frame_callbacks(&output, rectangle, FrameCallbackCause::IdleTimer);
        // Nothing new was drawn, so only copies that do not wait for new
        // content are made.
        self.complete_screen_copies(&output, false);
        self.damage_for_pointer_motion(key);
        self.surface(key)
            .is_some_and(|surface| surface.flip.may_render())
    }

    /// Damages key (and its mirrors) when broker pointer effects (swing, sleep, or companion) owe a
    /// next frame, called after flip and after idle refresh.
    pub(super) fn damage_for_pointer_motion(&mut self, key: OutputKey) {
        let pointer = self.model.pointer();
        let wayland = &self.wayland;
        let owed = self.surface(key).is_some_and(|surface| {
            let holds = surface.rectangle.contains(pointer);
            (holds
                && (wayland.cursor_swing.moving()
                    || super::cursor_fun::moving(wayland, self.effects_disabled)))
                // The companion is drawn on every display it stands on, so
                // each of them, and one it is leaving, keeps pace with it.
                || (wayland.cursor_companion.moving()
                    && !self.effects_disabled
                    && (holds
                        || wayland
                            .cursor_companion
                            .near(&wayland.desktop_appearance, surface.rectangle)))
        });
        if owed {
            if let Some(surface) = self.surface_mut(key) {
                surface.flip.damaged();
            }
        }
    }

    /// Flushes coalesced pointer position to the generation; flushing on page flip guarantees
    /// delivery while collapsing high-rate mouse events to one round-trip per frame.
    pub(in crate::compositor) fn flush_pending_desktop_motion(&mut self) {
        if std::mem::take(&mut self.desktop_motion_owed) {
            let request = self.input_consumption.begin_generation();
            if self.wayland.desktop_error.is_some() {
                self.input_consumption.finish_generation(request, false);
                return;
            }
            // The position travels with the request when it is sent, so motion
            // that waits behind earlier work tells the desktop where the
            // pointer is by then.
            self.queue_desktop_work(DesktopWork::Motion {
                receipts: vec![request],
            });
        }
    }

    fn maybe_ready(&mut self) {
        if self.ready_sent || !self.model.ready() {
            return;
        }
        let output_count = self.surface_count();
        let message = format!(
            "READY=1\nSTATUS=ready: {} outputs completed first page flip\nMAINPID={}",
            output_count,
            std::process::id()
        );
        if let Err(error) = diagnostics::notify_systemd(&message) {
            error!(event = "readiness_notify_failed", %error);
            self.running.store(false, Ordering::SeqCst);
            return;
        }
        self.ready_sent = true;
        info!(
            event = "ready",
            devices = self.devices.len(),
            outputs = output_count,
            elapsed_ms = crate::clock::measured_since(self.started).as_millis()
        );

        #[cfg(feature = "fault-injection")]
        match self.application_session.injected_fault().as_deref() {
            Some("panic-after-ready") => panic!("injected panic after readiness"),
            Some("abort-after-ready") => std::process::abort(),
            Some("hang-after-ready") => loop {
                // Deliberate fault-injection hang tested by the watchdog suite.
                #[allow(clippy::disallowed_methods)]
                std::hint::spin_loop();
            },
            _ => {}
        }
    }
}

impl Runtime {
    pub(super) fn current_display_configuration(&self) -> Vec<DisplayConfiguration> {
        self.sorted_surface_keys()
            .into_iter()
            .filter_map(|key| self.surface(key))
            .map(|surface| DisplayConfiguration {
                adaptive_sync: surface.adaptive_sync.preference(),
                enabled: true,
                name: surface.output.name(),
                x: surface.rectangle.x,
                y: surface.rectangle.y,
                mode: display_mode_of(&surface.mode),
                scale_percent: surface.scale_percent,
                primary: surface.primary,
                orientation: surface.orientation,
                mirror_of: surface.mirror_of.clone(),
            })
            .chain(
                self.disabled_outputs
                    .values()
                    .map(|output| output.configuration.clone()),
            )
            .collect()
    }

    pub(super) fn update_display_trial_status(&mut self) {
        // Caps worker exchange deadline to the remaining trial lease (converted from behaviour
        // clock to watchdog clock) and clears it outside a trial, so a 10s protocol timeout cannot
        // delay rollback.
        let now = crate::clock::behaviour();
        let remaining = self
            .display_trial
            .as_ref()
            .map(|trial| trial.deadline.saturating_duration_since(now));
        self.wayland.desktop.response_deadline =
            remaining.map(|remaining| GENERATION_RESPONSE.deadline(remaining));
        if let (Some(trial), Some(remaining)) = (&self.display_trial, remaining) {
            self.wayland.desktop_display_change = DisplayChange::Pending {
                id: trial.id,
                remaining_millis: u32::try_from(remaining.as_millis()).unwrap_or(u32::MAX),
            };
        }
    }

    fn publish_display_change(&mut self) {
        if let Some(save) = &self.display_save {
            if matches!(save.phase, DisplaySavePhase::Restoring { .. }) {
                self.wayland.desktop_display_change = DisplayChange::Pending {
                    id: save.id,
                    remaining_millis: 0,
                };
            }
        }
        self.update_desktop_environment();
        self.try_publish_source_color_management();
        if self.desktop_restored && self.wayland.desktop_error.is_none() {
            if let Err(error) = self.reconcile_active_desktop_state() {
                error!(event = "display_confirmation_failed", error = %format_args!("{error:#}"));
                let shape = describe_desktop_shape(&self.wayland.desktop_snapshot());
                self.finalize_desktop_failure(format!("{error:#}"), shape);
            }
        }
        self.redraw_all();
    }

    #[cfg(test)]
    pub(super) fn begin_display_trial(
        &mut self,
        requested: &[DisplayConfiguration],
        timeout_seconds: u32,
        proposed_state: serde_json::Value,
    ) {
        self.begin_display_trial_with_colors(requested, None, timeout_seconds, proposed_state);
    }

    pub(super) fn begin_display_trial_with_colors(
        &mut self,
        requested: &[DisplayConfiguration],
        output_colors: Option<&[OutputColorDeclaration]>,
        timeout_seconds: u32,
        proposed_state: serde_json::Value,
    ) {
        if self.display_trial.is_some()
            || self.display_save.is_some()
            || self.input_suspended
            || self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
        {
            return;
        }
        let id = self.next_display_trial;
        self.next_display_trial = self
            .next_display_trial
            .checked_add(1)
            .expect("display transaction identity exhausted");
        let inventory = self.connected_display_inventory();
        let previous = self.current_display_configuration();
        let previous_colors = self.wayland.desktop_appearance.output_colors.clone();
        let proposed_colors = output_colors
            .unwrap_or(&previous_colors)
            .iter()
            .filter(|color| {
                requested
                    .iter()
                    .any(|slot| slot.enabled && slot.name == color.target.name)
            })
            .cloned()
            .collect::<Vec<_>>();
        let valid = (1..=MAX_DISPLAY_TRIAL_SECONDS).contains(&timeout_seconds)
            && serde_json::to_vec(&proposed_state)
                .is_ok_and(|encoded| encoded.len() <= MAX_PERSISTENT_STATE_BYTES)
            && validate_display_configuration(&inventory, requested).is_ok();
        let preparation = if valid {
            self.prepare_output_colors(&proposed_colors, Some(requested))
        } else {
            Err(anyhow!("invalid display transaction"))
        };
        if let Err(error) = preparation {
            warn!(event="display_color_preparation_rejected", error=%format_args!("{error:#}"));
            self.wayland.desktop_display_change = DisplayChange::Finished {
                id,
                outcome: DisplayChangeOutcome::ApplyFailed,
            };
            self.publish_display_change();
            return;
        }
        self.display_trial = Some(DisplayTrial {
            id,
            deadline: crate::clock::behaviour() + Duration::from_secs(u64::from(timeout_seconds)),
            previous: previous.clone(),
            inventory: inventory.clone(),
            proposed_state,
            original_state: self.wayland.desktop_persistent_state.clone(),
            previous_colors,
            previous_color_inventory: inventory.clone(),
            previous_store: self.desktop_store.contents.clone(),
            previous_color_resources: self.snapshot_output_color_resources(),
            proposed_colors: proposed_colors.clone(),
            color_requested: output_colors.is_some(),
            rollback_reason: None,
            invalidated: false,
        });
        self.update_display_trial_status();
        // A color-only trial changes content, never physical output custody.
        let applied = if output_colors.is_some() && requested == previous {
            Ok(())
        } else {
            self.apply_display_configuration(requested)
        };
        if let Err(error) = applied {
            error!(event = "display_configuration_failed", error = %format_args!("{error:#}"));
            self.revert_display_trial(DisplayChangeOutcome::ApplyFailed);
        } else {
            let fresh = self.refresh_display_recovery_inventory();
            let current = self.connected_display_inventory();
            let (colors, stale) = if output_colors.is_some() {
                Self::rebase_output_color_targets(
                    &inventory,
                    &self.display_inventory(),
                    &proposed_colors,
                )
            } else {
                // Rebuilding already prepared broker-rebased resources,
                // including the verified target of a re-enabled connector.
                (
                    self.wayland.desktop_appearance.output_colors.clone(),
                    Vec::new(),
                )
            };
            let same_monitors = inventory.len() == current.len()
                && inventory.iter().all(|before| {
                    current.iter().any(|after| {
                        before.name == after.name
                            && before.physical.as_ref().map(|info| &info.monitor)
                                == after.physical.as_ref().map(|info| &info.monitor)
                    })
                });
            if !fresh || !same_monitors || !stale.is_empty() {
                self.revert_display_trial(DisplayChangeOutcome::Recovered);
                return;
            }
            // Only resources prepared before the modeset can be selected here.
            self.wayland.state_revision = self.wayland.state_revision.saturating_add(1);
            self.adopt_output_colors(&colors, self.wayland.state_revision);
            self.wayland.desktop_appearance.output_colors = colors.clone();
            if let Some(trial) = &mut self.display_trial {
                trial.inventory = current;
                trial.proposed_colors = colors;
            }
            info!(event = "display_configuration_pending", timeout_seconds);
            self.publish_display_change();
        }
        self.maintain_display_trial();
    }

    pub(super) fn invalidate_display_trial(&mut self) {
        if let Some(trial) = &mut self.display_trial {
            trial.invalidated = true;
        }
    }

    /// Returns the active display trial's rollback deadline; while the seat is away, keep the
    /// snapshot without modesetting unowned devices.
    pub(super) fn display_trial_deadline(&self) -> Option<Instant> {
        self.display_trial.as_ref().map(|trial| trial.deadline)
    }

    pub(super) fn maintain_display_trial(&mut self) {
        if self.display_save.as_ref().is_some_and(|save| {
            save.color_rollback.is_some() && matches!(save.phase, DisplaySavePhase::Keep)
        }) && (self.input_suspended
            || self.wayland.desktop_error.is_some()
            || self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive)
        {
            self.revert_display_trial(DisplayChangeOutcome::Reverted);
        }
        let Some(trial) = &self.display_trial else {
            return;
        };
        let cancel = !trial.live_at(crate::clock::behaviour())
            || self.input_suspended
            || self.wayland.desktop_error.is_some()
            || self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive;
        if cancel {
            let reason = trial
                .rollback_reason
                .unwrap_or(DisplayChangeOutcome::Reverted);
            self.invalidate_display_trial();
            if !self.input_suspended {
                self.revert_display_trial(reason);
            }
            return;
        }
        // Re-evaluates remaining trial lease every turn so the broker's deadline and the
        // generation's countdown stay in sync even without other events.
        self.update_display_trial_status();
    }

    pub(super) fn resolve_display_trial(&mut self, id: u64, keep: bool) {
        self.maintain_display_trial();
        let Some(trial) = &self.display_trial else {
            return;
        };
        if !trial.accepts_resolution(id, crate::clock::behaviour()) || self.input_suspended {
            return;
        }
        if !keep {
            self.revert_display_trial(DisplayChangeOutcome::Reverted);
            return;
        }
        // Re-query the kernel before saving; an unplug may precede its udev
        // notification. Neither stale replies nor changed preferences can
        // commit a different transaction from the one the person saw.
        let inventory = trial.inventory.clone();
        let original_state = trial.original_state.clone();
        let fresh = self.refresh_display_recovery_inventory();
        let current = self.connected_display_inventory();
        let same_hardware = inventory.len() == current.len()
            && inventory
                .iter()
                .zip(&current)
                .all(|(a, b)| a.name == b.name && a.modes == b.modes && a.physical == b.physical);
        if !fresh
            || !same_hardware
            || original_state != self.wayland.desktop_persistent_state
            || self.display_trial.as_ref().is_some_and(|trial| {
                trial.proposed_colors != self.wayland.desktop_appearance.output_colors
            })
        {
            self.revert_display_trial(DisplayChangeOutcome::Recovered);
            return;
        }
        // The hardware check may itself have crossed the deadline.
        self.maintain_display_trial();
        let Some(trial) = self.display_trial.take() else {
            return;
        };
        let requested = self.current_display_configuration();
        self.desktop_store.record_displays(&requested);
        self.desktop_store
            .contents
            .generation
            .clone_from(&trial.proposed_state);
        self.wayland.desktop_persistent_state = trial.proposed_state.clone();
        // The write and its flush wait for the disk on the store's own
        // thread. The loop goes on turning, and learns the outcome when the
        // writer wakes it.
        let wake = match make_ping() {
            Ok((ping, source)) => {
                let inserted = self
                    .wayland
                    .loop_handle
                    .insert_source(source, |(), _, runtime| runtime.finish_display_save());
                if let Err(error) = inserted {
                    // The loop still reads the receipt on its next turn.
                    warn!(event = "display_save_wake_unavailable", error = %error.error);
                }
                Some(ping)
            }
            Err(error) => {
                warn!(event = "display_save_wake_unavailable", %error);
                None
            }
        };
        match self.desktop_store.save_with_receipt(move || {
            if let Some(ping) = wake {
                ping.ping();
            }
        }) {
            Ok(pending) => {
                self.display_save = Some(DisplaySave {
                    id,
                    pending,
                    color_rollback: trial.color_requested.then_some(trial),
                    phase: DisplaySavePhase::Keep,
                });
                // Keep answered the live-layout question. The exact save is
                // still serialized by display_save, but its disk receipt no
                // longer owns ordinary application input or the trial lease.
                self.wayland.desktop_display_change = DisplayChange::Saving { id };
                self.publish_display_change();
                self.finish_display_save();
            }
            Err(error) => {
                self.report_display_save(id, Err(error), trial.color_requested.then_some(trial))
            }
        }
    }

    pub(super) fn finish_display_save(&mut self) {
        let Some(save) = &self.display_save else {
            return;
        };
        let Some(outcome) = save.pending.outcome() else {
            return;
        };
        let save = self.display_save.take().expect("save just inspected");
        if let DisplaySavePhase::Restoring {
            reason,
            live_restored,
        } = save.phase
        {
            let reason = if let Err(error) = outcome {
                error!(event="display_color_durable_rollback_failed", error=%format_args!("{error:#}"));
                DisplayChangeOutcome::SaveFailed
            } else {
                reason
            };
            if live_restored {
                self.wayland.desktop_display_change = DisplayChange::Finished {
                    id: save.id,
                    outcome: reason,
                };
                self.publish_display_change();
            } else if let Some(trial) = save.color_rollback {
                self.display_trial = Some(trial);
                self.revert_display_trial(reason);
            }
        } else {
            self.report_display_save(save.id, outcome, save.color_rollback);
        }
    }

    fn restore_color_store(
        &mut self,
        mut trial: DisplayTrial,
        reason: DisplayChangeOutcome,
        restore_live: bool,
    ) {
        self.desktop_store.contents = trial.previous_store.clone();
        self.wayland.desktop_persistent_state = trial.original_state.clone();
        trial.rollback_reason = Some(reason);
        // A failed directory flush can follow a successful rename. Queue the
        // frozen prior contents after that exact write on the same writer.
        // This is one bounded restoration attempt, never a frame-loop retry.
        let wake = make_ping().ok().and_then(|(ping, source)| {
            self.wayland
                .loop_handle
                .insert_source(source, |(), _, runtime| runtime.finish_display_save())
                .ok()
                .map(|_| ping)
        });
        match self.desktop_store.save_with_receipt(move || {
            if let Some(ping) = wake {
                ping.ping();
            }
        }) {
            Ok(pending) => {
                let id = trial.id;
                self.display_save = Some(DisplaySave {
                    id,
                    pending,
                    color_rollback: Some(trial.clone()),
                    phase: DisplaySavePhase::Restoring {
                        reason,
                        live_restored: false,
                    },
                });
                if restore_live {
                    self.display_trial = Some(trial);
                    self.revert_display_trial(reason);
                    let live_restored = self.display_trial.is_none();
                    if let Some(save) = &mut self.display_save {
                        save.phase = DisplaySavePhase::Restoring {
                            reason,
                            live_restored,
                        };
                    }
                }
                self.finish_display_save();
            }
            Err(error) => {
                error!(event="display_color_durable_rollback_failed", error=%format_args!("{error:#}"));
                self.display_trial = Some(trial);
                self.revert_display_trial(reason);
            }
        }
    }

    fn report_display_save(
        &mut self,
        id: u64,
        saved: Result<()>,
        color_rollback: Option<DisplayTrial>,
    ) {
        if saved.is_err() {
            if let Some(trial) = color_rollback {
                if let Err(error) = &saved {
                    error!(event="display_configuration_save_failed", error=%format_args!("{error:#}"));
                }
                self.restore_color_store(trial, DisplayChangeOutcome::SaveFailed, true);
                return;
            }
        }
        let outcome = match saved {
            Ok(()) => DisplayChangeOutcome::Kept,
            Err(error) => {
                error!(event = "display_configuration_save_failed", error = %format_args!("{error:#}"));
                DisplayChangeOutcome::SaveFailed
            }
        };
        self.wayland.desktop_display_change = DisplayChange::Finished { id, outcome };
        info!(
            event = "display_configuration_kept",
            saved = outcome == DisplayChangeOutcome::Kept
        );
        self.publish_display_change();
    }

    fn refresh_display_hardware(&mut self, key: OutputKey) {
        let Some((node, crtc)) = key.kms() else {
            return;
        };
        let device = self.devices.get(&node).expect("known device");
        let surface = device.surfaces.get(&crtc).expect("known output");
        let (connector, managed) = match &surface.backing {
            OutputBacking::Kms {
                connector, managed, ..
            } => (*connector, managed),
            #[cfg(test)]
            OutputBacking::Virtual => unreachable!("KMS key names a KMS output"),
        };
        let (monitor, capabilities) =
            query_display_hardware(device.manager.device(), connector, crtc, managed);
        self.surface_mut(key)
            .expect("known output")
            .update_physical_info(monitor, capabilities);
    }

    /// Read connector state at the recovery boundary, rather than reusing the
    /// list that validated Apply. A query failure cannot authorize an old mode.
    fn refresh_display_recovery_inventory(&mut self) -> bool {
        let mut verified = self.refresh_disabled_output_inventory();
        for key in self.sorted_surface_keys() {
            // A virtual display has no connector to ask: it is connected, with
            // the modes it was made with, until its harness says otherwise.
            let Some((node, crtc)) = key.kms() else {
                continue;
            };
            let device = self.devices.get(&node).expect("known device");
            let surface = device.surfaces.get(&crtc).expect("known output");
            let connector = match &surface.backing {
                OutputBacking::Kms { connector, .. } => *connector,
                #[cfg(test)]
                OutputBacking::Virtual => unreachable!("a display on a DRM device is a KMS one"),
            };
            match device.manager.device().get_connector(connector, true) {
                Ok(connector) if connector.state() == connector::State::Connected => {
                    self.refresh_display_hardware(key);
                    let surface = self.surface_mut(key).expect("known output");
                    surface.modes = reportable_modes(connector.modes(), surface.mode);
                }
                Ok(connector) if connector.state() == connector::State::Disconnected => {
                    self.disconnect_output(key);
                }
                Ok(_) => {
                    // Unknown is not evidence that a working output vanished.
                    // Retain it without authorizing a mode from the old list.
                    warn!(event = "display_recovery_inventory_uncertain");
                    verified = false;
                    let surface = self.surface_mut(key).expect("known output");
                    surface.modes = vec![surface.mode];
                }
                Err(error) => {
                    warn!(event = "display_recovery_inventory_failed", %error);
                    verified = false;
                    let surface = self.surface_mut(key).expect("known output");
                    surface.modes = vec![surface.mode];
                }
            }
        }
        verified
    }

    pub(super) fn revert_display_trial(&mut self, reason: DisplayChangeOutcome) {
        if self.display_trial.is_none()
            && self.display_save.as_ref().is_some_and(|save| {
                save.color_rollback.is_some() && matches!(save.phase, DisplaySavePhase::Keep)
            })
        {
            let save = self
                .display_save
                .take()
                .expect("pending color save just inspected");
            self.restore_color_store(save.color_rollback.unwrap(), reason, true);
            return;
        }
        if self.input_suspended {
            if let Some(trial) = &mut self.display_trial {
                trial.rollback_reason = Some(reason);
            }
            self.invalidate_display_trial();
            return;
        }
        let Some(trial) = self.display_trial.take() else {
            return;
        };
        let verified = self.refresh_display_recovery_inventory();
        let inventory = self.connected_display_inventory();
        if trial.color_requested && self.current_display_configuration() == trial.previous {
            let restored = self.restore_output_color_resources(
                &trial.previous_colors,
                &trial.previous_color_inventory,
                &trial.previous_color_resources,
            );
            self.wayland.state_revision = self.wayland.state_revision.saturating_add(1);
            self.wayland.desktop_display_change = DisplayChange::Finished {
                id: trial.id,
                outcome: if verified && restored {
                    reason
                } else {
                    DisplayChangeOutcome::Recovered
                },
            };
            self.publish_display_change();
            if self.wayland.desktop_error.is_some() {
                if let Err(error) = self.restart_failed_desktop_worker() {
                    error!(event="desktop_worker_recovery_failed", error=%format_args!("{error:#}"));
                }
            }
            return;
        }
        // Prefer outputs that were just scanning out (starting with the active
        // primary) if rolling back enablement leaves zero active surfaces.
        let mut just_active_keys = self.sorted_surface_keys();
        just_active_keys
            .sort_by_key(|key| !self.surface(*key).is_some_and(|surface| surface.primary));
        let just_active = just_active_keys
            .into_iter()
            .filter_map(|key| self.surface(key).map(|surface| surface.output.name()))
            .collect::<Vec<_>>();
        let mut recovered = recovery_display_configuration(&inventory, &trial.previous);
        let enablement = self.apply_output_enablement(&recovered);
        if self.surface_count() == 0 {
            if let Some(rescued) = self.rescue_zero_surface_connector(&just_active) {
                warn!(
                    event = "display_recovery_connector_rescued",
                    output = %rescued,
                    "display trial rollback left no active outputs; rescued a connected display"
                );
                for slot in &mut recovered {
                    let is_rescued = slot.name == rescued;
                    slot.enabled = is_rescued;
                    slot.primary = is_rescued;
                    slot.mirror_of = None;
                    if is_rescued {
                        slot.x = 0;
                        slot.y = 0;
                    }
                }
            }
        }
        let mut exact = recovered.len() == trial.previous.len()
            && recovered
                .iter()
                .all(|slot| trial.previous.iter().any(|old| old == slot));
        let mut working = verified && enablement.is_ok() && !recovered.is_empty();
        // At most three attempts per output: the prior mode, the discovered
        // default, and the mode last driven. Execute every
        // output's recovery even if another output cannot be driven at all.
        let plans = self
            .sorted_surface_keys()
            .into_iter()
            .map(|key| {
                let surface = self.surface(key).expect("known output");
                let slot = recovered
                    .iter()
                    .find(|slot| slot.name == surface.output.name())
                    .expect("recovery covers live outputs");
                let desired = surface
                    .modes
                    .iter()
                    .copied()
                    .find(|mode| display_mode_of(mode) == slot.mode)
                    .unwrap_or(surface.mode);
                let mut candidates = vec![desired];
                for mode in [select_drm_mode(&surface.modes), Some(surface.mode)]
                    .into_iter()
                    .flatten()
                {
                    if !candidates.contains(&mode) {
                        candidates.push(mode);
                    }
                }
                (key, candidates)
            })
            .collect();
        let results = recover_output_modes(plans, |key, mode| {
            match self.apply_display_modes(&[(key, mode)]) {
                Ok(()) => true,
                Err(error) => {
                    warn!(event = "display_recovery_mode_failed", error = %format_args!("{error:#}"));
                    false
                }
            }
        });
        let primary = recovery_primary(
            &results
                .iter()
                .map(|(key, restored)| {
                    let name = self.surface(*key).expect("known output").output.name();
                    let slot = recovered
                        .iter()
                        .find(|slot| slot.name == name)
                        .expect("recovery covers active outputs");
                    (restored.is_some(), slot.primary)
                })
                .collect::<Vec<_>>(),
        );
        for (index, (key, restored)) in results.into_iter().enumerate() {
            let surface = self.surface_mut(key).expect("known output");
            let slot = recovered
                .iter()
                .find(|slot| slot.name == surface.output.name())
                .expect("recovery covers live outputs");
            let restored_exactly = restored.is_some_and(|mode| display_mode_of(&mode) == slot.mode);
            exact &= restored_exactly;
            working &= restored.is_some();
            surface.scale_percent = if restored_exactly {
                slot.scale_percent
            } else {
                100
            };
            surface.position = Some((slot.x, slot.y));
            surface.primary = primary.map_or(slot.primary, |primary| index == primary);
            // A turned display and a shared view are part of what the person
            // had, so a rollback owes them back too. Recovery already dropped
            // any mirror whose source is no longer connected.
            surface.orientation = slot.orientation;
            surface.mirror_of = slot.mirror_of.clone();
        }
        let outcome = if !working {
            DisplayChangeOutcome::RecoveryFailed
        } else if !exact {
            DisplayChangeOutcome::Recovered
        } else {
            reason
        };
        self.wayland.desktop_display_change = DisplayChange::Finished {
            id: trial.id,
            outcome,
        };
        if let Err(error) = self.rebuild_output_layout() {
            error!(event = "display_recovery_layout_failed", error = %format_args!("{error:#}"));
            self.wayland.desktop_display_change = DisplayChange::Finished {
                id: trial.id,
                outcome: DisplayChangeOutcome::RecoveryFailed,
            };
        }
        if !self.restore_output_color_resources(
            &trial.previous_colors,
            &trial.previous_color_inventory,
            &trial.previous_color_resources,
        ) && !matches!(
            self.wayland.desktop_display_change,
            DisplayChange::Finished {
                outcome: DisplayChangeOutcome::RecoveryFailed,
                ..
            }
        ) {
            self.wayland.desktop_display_change = DisplayChange::Finished {
                id: trial.id,
                outcome: DisplayChangeOutcome::Recovered,
            };
        }
        info!(event = "display_configuration_reverted", ?outcome);
        self.publish_display_change();
        // If the desktop worker died mid-trial, restart that retained worker in place rather than
        // replacing the generation so the registry, apps, and Wayland resources survive.
        if self.wayland.desktop_error.is_some() {
            if let Err(error) = self.restart_failed_desktop_worker() {
                error!(event = "desktop_worker_recovery_failed", error = %format_args!("{error:#}"));
            }
        }
    }
}

/// Keep the former primary only when its scanout recovered. Otherwise give
/// a working output the primary role, whose bar the generation keeps visible.
fn recovery_primary(outputs: &[(bool, bool)]) -> Option<usize> {
    outputs
        .iter()
        .position(|(working, primary)| *working && *primary)
        .or_else(|| outputs.iter().position(|(working, _)| *working))
}

/// Recovery deliberately collects individual outcomes instead of a Result:
/// short-circuiting on one bad connector could leave another one unusable.
fn recover_output_modes<K: Copy, M: Copy>(
    plans: Vec<(K, Vec<M>)>,
    mut apply: impl FnMut(K, M) -> bool,
) -> Vec<(K, Option<M>)> {
    plans
        .into_iter()
        .map(|(key, candidates)| {
            let restored = candidates.into_iter().find(|mode| apply(key, *mode));
            (key, restored)
        })
        .collect()
}

impl Runtime {
    /// The output owner remains the only modesetting path. The complete
    /// pre-change configuration is retained because applying can fail after
    /// mutating some surfaces; no trial, Keep or persistent store is touched.
    pub(super) fn apply_automatic_orientation(
        &mut self,
        target: &crate::desktop_protocol::PhysicalOutputTarget,
        orientation: crate::desktop_protocol::DisplayOrientation,
    ) -> crate::desktop_protocol::PowerOutcome {
        use crate::desktop_protocol::{validate_sensor_target, PowerOutcome};
        if validate_sensor_target(target).is_err()
            || !self
                .display_inventory()
                .iter()
                .any(|display| target.matches_display(display))
        {
            return PowerOutcome::DeviceChanged;
        }
        if !self.desktop_restored
            || self.wayland.desktop_error.is_some()
            || !self.session.is_active()
            || self.input_suspended
            || self.wayland.desktop_power.preparing
            || self.wayland.desktop_power.display_power != crate::desktop_protocol::DisplayPower::On
            || self.wayland.desktop_appearance.scene_plane
                == crate::desktop_protocol::ScenePlane::Exclusive
            || self.display_trial.is_some()
            || self.display_save.is_some()
        {
            return PowerOutcome::Unavailable;
        }
        let previous = self.current_display_configuration();
        let mut requested = previous.clone();
        let Some(display) = requested
            .iter_mut()
            .find(|display| display.name == target.name && display.enabled)
        else {
            return PowerOutcome::DeviceChanged;
        };
        if display.orientation == orientation {
            return PowerOutcome::Accepted;
        }
        display.orientation = orientation;
        if crate::desktop_protocol::validate_display_configuration(
            &self.connected_display_inventory(),
            &requested,
        )
        .is_err()
        {
            return PowerOutcome::Failed;
        }
        if let Err(error) = self.apply_display_configuration(&requested) {
            tracing::warn!(event = "automatic_orientation_failed", error = %error);
            if let Err(restore) = self.apply_display_configuration(&previous) {
                let recovery = crate::desktop_protocol::recovery_display_configuration(
                    &self.connected_display_inventory(),
                    &previous,
                );
                let recovered = self.apply_display_configuration(&recovery);
                tracing::warn!(event = "automatic_orientation_restore_failed", error = %restore, recovered = recovered.is_ok());
            }
            self.redraw_all();
            return PowerOutcome::Failed;
        }
        self.redraw_all();
        PowerOutcome::Accepted
    }
}

/// Updates adaptive sync using only modeset-free test commits so fullscreen transitions never blank
/// the screen; a refused enable is logged once and remembered.
fn update_adaptive_sync(surface: &mut SurfaceRuntime, immersive: bool, independent: bool) {
    let wanted =
        surface
            .adaptive_sync
            .wanted(surface.adaptive_sync_advertised(), independent, immersive);
    let Some(value) = surface.adaptive_sync.change(wanted) else {
        return;
    };
    let name = surface.output.name();
    let result = surface
        .managed()
        .with_compositor(|compositor| compositor.use_vrr_without_modeset(value))
        .map_err(|error| anyhow!("{error}"));
    match result {
        Ok(()) => {
            surface.adaptive_sync.adopted(value);
            info!(event = "adaptive_sync_changed", output = %name, active = value);
        }
        Err(error) if value => {
            surface.adaptive_sync.refused();
            warn!(
                event = "adaptive_sync_refused",
                output = %name,
                error = %format_args!("{error:#}")
            );
        }
        Err(error) => {
            // A desktop left at a varying refresh rate flickers on some
            // panels, so turning it off may cost a modeset when nothing
            // cheaper is accepted.
            warn!(
                event = "adaptive_sync_disable_refused",
                output = %name,
                error = %format_args!("{error:#}")
            );
            let fallback = surface
                .managed()
                .with_compositor(|compositor| compositor.use_vrr(false))
                .map_err(|error| anyhow!("{error}"));
            if let Err(error) = fallback {
                warn!(
                    event = "adaptive_sync_disable_failed",
                    output = %name,
                    error = %format_args!("{error:#}")
                );
            }
            surface.adaptive_sync.refused();
        }
    }
}

pub(in crate::compositor) fn output_color_state_from_declaration(
    declaration: Option<&OutputColorDeclaration>,
    linear_mode: bool,
) -> rendering::daemon_host::OutputColorState {
    if let Some(decl) = declaration.filter(|d| !d.is_identity()) {
        if let Ok(legacy) = decl.legacy_transform() {
            let luts = legacy.encode_luts();
            return rendering::daemon_host::OutputColorState {
                linear_mode,
                matrix_3x3: legacy.shader_matrix(),
                encode_luts: Some([
                    luts[0].samples().to_vec(),
                    luts[1].samples().to_vec(),
                    luts[2].samples().to_vec(),
                ]),
                opacity: 1.0,
            };
        }
    }
    rendering::daemon_host::OutputColorState {
        linear_mode,
        matrix_3x3: rendering::cursor_lut::IDENTITY_MATRIX_3X3_F32,
        encode_luts: None,
        opacity: 1.0,
    }
}

/// Derives the next frame's target presentation timestamp in monotonic
/// nanoseconds from the per-CRTC [`JitVblankPacer`] phase when locked, or from
/// `now_monotonic + refresh_period` otherwise (never assuming 60 Hz).
pub(in crate::compositor) fn compute_target_present_ns(
    jit_vblank: Option<&JitVblankPacer>,
    refresh_period: Duration,
    now_instant: Instant,
    now_monotonic: Duration,
) -> u64 {
    let delta = jit_vblank
        .and_then(|jit| jit.next_target_vblank(now_instant))
        .map(|target| target.saturating_duration_since(now_instant))
        .filter(|delta| !delta.is_zero())
        .unwrap_or(refresh_period);
    u64::try_from(now_monotonic.saturating_add(delta).as_nanos()).unwrap_or(u64::MAX)
}

/// Enables direct KMS scanout of daemon swapchains; a frame uses the daemon only when every scanout
/// invariant holds, otherwise only the broker renderer draws it.
const RENDER_DAEMON_KMS_SCANOUT_WIRED: bool = true;

#[cfg(test)]
thread_local! {
    static RENDER_DAEMON_KMS_SCANOUT_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(in crate::compositor) fn override_render_daemon_kms_scanout(wired: bool) -> impl Drop {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            RENDER_DAEMON_KMS_SCANOUT_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    Restore(RENDER_DAEMON_KMS_SCANOUT_OVERRIDE.with(|cell| cell.replace(Some(wired))))
}

fn render_daemon_kms_scanout_wired() -> bool {
    #[cfg(test)]
    if let Some(wired) = RENDER_DAEMON_KMS_SCANOUT_OVERRIDE.with(std::cell::Cell::get) {
        return wired;
    }
    RENDER_DAEMON_KMS_SCANOUT_WIRED
}

const fn render_daemon_drives_output(scanout_wired: bool, kms_output: bool) -> bool {
    scanout_wired && kms_output
}

/// True when the rendering GPU differs from the scanout GPU (forcing linear shared BOs); compares
/// via primary's own renderD* node, treating a primary without one as self-rendering.
fn is_foreign_render_node(primary: DrmNode, render: Option<DrmNode>) -> bool {
    render_node_is_foreign(
        primary
            .node_with_type(smithay::backend::drm::NodeType::Render)
            .and_then(Result::ok)
            .map(|node| node.dev_id()),
        render.map(|node| node.dev_id()),
    )
}

fn render_node_is_foreign(
    primary_render: Option<libc::dev_t>,
    render: Option<libc::dev_t>,
) -> bool {
    match render {
        None => false,
        Some(render) => primary_render != Some(render),
    }
}

/// The FNV-1a 64-bit hash the desktop generation names a raster image's
/// retained-scene resource with (`retained_scene.rs`), so the broker uploads
/// each image under the very ID the scene's `NodeKind::Image` asks for.
fn raster_resource_id(image_id: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in image_id.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash.max(1)
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::compositor) struct BufferRefusal {
    reason: BrokerFrameReason,
    refusal: Option<String>,
}

impl BufferRefusal {
    fn by_daemon(daemon: &rendering::daemon_host::RenderDaemonHost, refusal_key: u64) -> Self {
        Self {
            reason: BrokerFrameReason::BufferRefused,
            refusal: daemon.client_buffer_refusal(refusal_key).map(str::to_owned),
        }
    }
}

pub(in crate::compositor) type RefusedSurfaces = std::collections::BTreeMap<u64, BufferRefusal>;

/// Syncs live client buffers with daemon (DMA-BUFs zero-copy by fd; SHM copied once per changed
/// commit into an idle per-surface memfd). Returns surfaces the daemon cannot draw, or None if the
/// daemon failed/respawned.
fn sync_client_buffers(
    daemon: &mut rendering::daemon_host::RenderDaemonHost,
    surfaces: &[(u64, WlSurface)],
) -> Option<RefusedSurfaces> {
    use smithay::backend::allocator::Buffer as _;
    use smithay::reexports::wayland_server::Resource as _;

    let mut refused_surfaces = RefusedSurfaces::new();
    let existing_ids: std::collections::BTreeSet<u64> =
        daemon.client_buffer_ids().into_iter().collect();
    let mut live_ids = std::collections::BTreeSet::new();
    let mut live_refusal_keys = std::collections::BTreeSet::new();
    let mut live_surfaces = std::collections::BTreeSet::new();
    let mut daemon_healthy = true;

    for &(surface_id, ref surface) in surfaces {
        let buffer_info = smithay::wayland::compositor::with_states(surface, |states| {
            let data = states
                .data_map
                .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()?;
            let guard = data.lock().ok()?;
            let buffer = guard.buffer()?.clone();
            let commit_raw = guard
                .current_commit()
                .distance(Some(
                    smithay::backend::renderer::utils::CommitCounter::default(),
                ))
                .unwrap_or(0) as u64;
            let buffer_raw = u64::from(buffer.id().protocol_id());
            Some((buffer, commit_raw, buffer_raw))
        });
        let Some((buffer, commit_raw, buffer_raw)) = buffer_info else {
            continue;
        };
        if matches!(
            smithay::backend::renderer::buffer_type(&buffer),
            Some(smithay::backend::renderer::BufferType::Shm)
        ) {
            live_surfaces.insert(surface_id);
        }
        let buffer_id = client_buffer_cache_id(surface_id, commit_raw, buffer_raw);
        live_ids.insert(buffer_id);
        if existing_ids.contains(&buffer_id) {
            continue;
        }
        if let Ok(dmabuf) = smithay::wayland::dmabuf::get_dmabuf(&buffer) {
            let size = dmabuf.size();
            if size.w > 0 && size.h > 0 {
                let fmt = dmabuf.format();
                // A DMA-BUF's import never changes while its `wl_buffer`
                // lives, however often the client commits it again.
                let refusal_key = client_dmabuf_refusal_key(
                    surface_id,
                    (size.w as u32, size.h as u32),
                    fmt.code as u32,
                    u64::from(fmt.modifier),
                );
                live_refusal_keys.insert(refusal_key);
                if daemon.client_buffer_refused(refusal_key) {
                    refused_surfaces
                        .insert(surface_id, BufferRefusal::by_daemon(daemon, refusal_key));
                    continue;
                }
                if let Some(reason) = daemon.active_capabilities().and_then(|caps| {
                    daemon_refuses_client_dmabuf(
                        caps,
                        fmt.code as u32,
                        u64::from(fmt.modifier),
                        dmabuf.num_planes(),
                    )
                }) {
                    refused_surfaces.insert(
                        surface_id,
                        BufferRefusal {
                            reason: BrokerFrameReason::BufferLayout,
                            refusal: Some(reason.to_owned()),
                        },
                    );
                    continue;
                }
                let mut fds = Vec::with_capacity(dmabuf.num_planes());
                let mut planes = Vec::with_capacity(dmabuf.num_planes());
                let mut ok = true;
                for (plane_idx, ((handle, offset), stride)) in dmabuf
                    .handles()
                    .zip(dmabuf.offsets())
                    .zip(dmabuf.strides())
                    .enumerate()
                {
                    match rustix::io::fcntl_dupfd_cloexec(handle, 0) {
                        Ok(dup_fd) => {
                            fds.push(dup_fd);
                            planes.push(seeddesk_core::renderer_protocol::DmaBufPlaneDesc {
                                fd_index: plane_idx as u32,
                                offset,
                                stride,
                            });
                        }
                        Err(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && !planes.is_empty() {
                    let backing = seeddesk_core::renderer_protocol::ClientBufferBacking::DmaBuf {
                        width: size.w as u32,
                        height: size.h as u32,
                        fourcc: fmt.code as u32,
                        modifier: u64::from(fmt.modifier),
                        y_inverted: dmabuf.y_inverted(),
                        planes,
                    };
                    let failures_before = daemon.total_failures();
                    let registered = daemon.register_client_buffer(
                        buffer_id,
                        refusal_key,
                        surface_id,
                        backing,
                        fds,
                    );
                    if matches!(registered, Ok(false)) {
                        refused_surfaces
                            .insert(surface_id, BufferRefusal::by_daemon(daemon, refusal_key));
                    }
                    if let Err(error) = registered {
                        let daemon_failed = daemon.total_failures() != failures_before;
                        debug!(
                            event = "render_daemon_client_dmabuf_register_failed",
                            buffer_id,
                            surface_id,
                            daemon_failed,
                            error = %format_args!("{error:#}"),
                            "render daemon declined client DMA-BUF buffer registration"
                        );
                        if daemon_failed {
                            daemon_healthy = false;
                            break;
                        }
                    }
                }
            }
        } else if daemon.client_buffer_refused(buffer_id) {
            // A refused SHM commit keeps its ID until the client commits
            // again: copying and offering it on every frame would only be
            // refused again.
            live_refusal_keys.insert(buffer_id);
            refused_surfaces.insert(surface_id, BufferRefusal::by_daemon(daemon, buffer_id));
        } else {
            let damage =
                smithay::backend::renderer::utils::with_renderer_surface_state(surface, |state| {
                    rendering::client_shm_damage::ClientShmDamage::of(surface, state)
                });
            let shm_copy =
                smithay::wayland::shm::with_buffer_contents(&buffer, |ptr, len, spec| {
                    let w = u32::try_from(spec.width).ok()?;
                    let h = u32::try_from(spec.height).ok()?;
                    let stride = u32::try_from(spec.stride).ok()?;
                    let offset = usize::try_from(spec.offset).ok()?;
                    let needed = (stride as usize).checked_mul(h as usize)?;
                    if w == 0 || h == 0 || offset.checked_add(needed)? > len {
                        return None;
                    }
                    // The daemon reads the copy in the layout the client
                    // wrote it in. One it cannot name is never copied:
                    // the broker draws the displays showing it.
                    let Some(fourcc) = shm_format_fourcc(spec.format) else {
                        return Some(None);
                    };
                    // SAFETY: Smithay guarantees `ptr` is valid for `len` bytes inside
                    // `with_buffer_contents`, and `offset + needed <= len` was verified.
                    let bytes = unsafe { std::slice::from_raw_parts(ptr.add(offset), needed) };
                    let fd = daemon
                        .stage_client_shm_upload(
                            surface_id,
                            buffer_id,
                            &rendering::daemon_host::ClientShmCommit {
                                surface: Some(surface.id()),
                                width: w,
                                height: h,
                                stride,
                                fourcc,
                                pixels: bytes,
                                commit: commit_raw,
                                changed_since: &|since| damage.as_ref()?.since(since),
                            },
                        )
                        .ok()?;
                    Some(Some((w, h, stride, needed as u64, fourcc, fd)))
                });
            if let Ok(Some(None)) = shm_copy {
                refused_surfaces.insert(
                    surface_id,
                    BufferRefusal {
                        reason: BrokerFrameReason::BufferFormat,
                        refusal: None,
                    },
                );
            } else if let Ok(Some(Some((width, height, stride, size_bytes, fourcc, fd)))) = shm_copy
            {
                let backing = seeddesk_core::renderer_protocol::ClientBufferBacking::MemfdShm {
                    width,
                    height,
                    stride,
                    size_bytes,
                    fourcc,
                };
                let failures_before = daemon.total_failures();
                live_refusal_keys.insert(buffer_id);
                let registered = daemon.register_client_buffer(
                    buffer_id,
                    buffer_id,
                    surface_id,
                    backing,
                    vec![fd],
                );
                if matches!(registered, Ok(false)) {
                    refused_surfaces
                        .insert(surface_id, BufferRefusal::by_daemon(daemon, buffer_id));
                }
                if let Err(error) = registered {
                    let daemon_failed = daemon.total_failures() != failures_before;
                    debug!(
                        event = "render_daemon_client_shm_register_failed",
                        buffer_id,
                        surface_id,
                        daemon_failed,
                        error = %format_args!("{error:#}"),
                        "render daemon declined client SHM buffer registration"
                    );
                    if daemon_failed {
                        daemon_healthy = false;
                        break;
                    }
                }
            }
        }
    }

    if !daemon_healthy {
        return None;
    }
    for stale_id in existing_ids.difference(&live_ids) {
        let _ = daemon.release_client_buffer(*stale_id);
    }
    daemon.retain_client_shm_uploads(&live_surfaces);
    daemon.retain_refused_client_buffers(&live_refusal_keys);
    Some(refused_surfaces)
}

/// Computes a unique cache ID per (surface, commit, wl_buffer) using SplitMix64 rather than XOR: a
/// double-buffered client alternating two buffer IDs (e.g. 20/21) makes commit ^ buffer repeat
/// every second commit and drops updates.
fn client_buffer_cache_id(surface_id: u64, commit_raw: u64, buffer_raw: u64) -> u64 {
    fn mix(mut value: u64) -> u64 {
        value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }
    mix(mix(mix(surface_id) ^ commit_raw) ^ buffer_raw).max(1)
}

/// Keys DMA-BUF refusals by (surface_id, size, fourcc, modifier) instead of wl_buffer ID so cycling
/// swapchain buffers does not repeat refused IPC round-trips on every buffer rotation.
fn client_dmabuf_refusal_key(
    surface_id: u64,
    (width, height): (u32, u32),
    fourcc: u32,
    modifier: u64,
) -> u64 {
    let size = (u64::from(width) << 32) | u64::from(height);
    client_buffer_cache_id(
        client_buffer_cache_id(surface_id, u64::from(fourcc), modifier),
        size,
        u64::MAX,
    )
}

/// Pre-filters client DMA-BUFs against daemon capabilities (matching check_advertised_modifier) to
/// avoid IPC round-trips: rejects when DMA-BUF transport is absent, modifier is implicit, or a
/// listed fourcc lacks the modifier/plane count/sampling; unlisted fourccs are left to the daemon.
fn daemon_refuses_client_dmabuf(
    caps: &rendering::daemon_host::DaemonCapabilities,
    fourcc: u32,
    modifier: u64,
    plane_count: usize,
) -> Option<&'static str> {
    use seeddesk_core::renderer_protocol::TransportKind;
    if caps.transport != TransportKind::DmaBufSyncFile {
        return Some("the daemon imports no DMA-BUF");
    }
    if modifier == u64::from(smithay::backend::allocator::Modifier::Invalid) {
        return Some("the layout is implicit");
    }
    let mut listed = caps
        .importable_formats
        .iter()
        .filter(|entry| entry.fourcc == fourcc)
        .peekable();
    listed.peek()?;
    let same_layout: Vec<_> = listed.filter(|entry| entry.modifier == modifier).collect();
    if same_layout.is_empty() {
        return Some("the daemon did not list this layout");
    }
    let same_planes: Vec<_> = same_layout
        .into_iter()
        .filter(|entry| usize::try_from(entry.plane_count).is_ok_and(|count| count == plane_count))
        .collect();
    if same_planes.is_empty() {
        return Some("the daemon listed this layout with another plane count");
    }
    same_planes
        .iter()
        .all(|entry| entry.sampleable == Some(false))
        .then_some("the daemon cannot sample this layout")
}

fn daemon_importable_client_formats(
    caps: &rendering::daemon_host::DaemonCapabilities,
    formats: &[(u32, u64)],
) -> Vec<(u32, u64)> {
    use seeddesk_core::renderer_protocol::TransportKind;
    if caps.transport != TransportKind::DmaBufSyncFile {
        return Vec::new();
    }
    formats
        .iter()
        .copied()
        .filter(|&(fourcc, modifier)| {
            modifier != u64::from(smithay::backend::allocator::Modifier::Invalid)
                && caps.importable_formats.iter().any(|entry| {
                    entry.fourcc == fourcc
                        && entry.modifier == modifier
                        && entry.sampleable != Some(false)
                })
        })
        .collect()
}

fn dmabuf_feedback(
    offer: &DmabufOffer,
    formats: impl IntoIterator<Item = smithay::backend::allocator::Format>,
) -> std::io::Result<smithay::wayland::dmabuf::DmabufFeedback> {
    let formats: Vec<_> = formats.into_iter().collect();
    let preferred: Vec<_> = formats
        .iter()
        .copied()
        .filter(|format| {
            offer
                .preferred
                .binary_search(&(format.code as u32, u64::from(format.modifier)))
                .is_ok()
        })
        .collect();
    let mut builder = DmabufFeedbackBuilder::new(offer.render_node, formats);
    if !preferred.is_empty() {
        builder = builder.add_preference_tranche(offer.render_node, None, preferred);
    }
    builder.build()
}

fn is_x_server(client: &Client) -> bool {
    client.get_data::<XWaylandClientData>().is_some()
}

/// DRI3/XWayland flattens dmabuf tranches and loses preference order (causing NVIDIA drivers to
/// pick compressed modifiers the daemon cannot import), so formats the daemon supports are
/// restricted to daemon-importable modifiers while keeping fallback/implicit ones so X servers can
/// still allocate.
fn x_server_dmabuf_feedback(
    offer: &DmabufOffer,
    formats: &[smithay::backend::allocator::Format],
) -> std::io::Result<smithay::wayland::dmabuf::DmabufFeedback> {
    use smithay::backend::allocator::Modifier;
    let preferred = |format: &smithay::backend::allocator::Format| {
        offer
            .preferred
            .binary_search(&(format.code as u32, u64::from(format.modifier)))
            .is_ok()
    };
    let offered = formats.iter().copied().filter(|format| {
        format.modifier == Modifier::Invalid
            || preferred(format)
            || !offer
                .preferred
                .iter()
                .any(|(code, _)| *code == format.code as u32)
    });
    DmabufFeedbackBuilder::new(offer.render_node, offered).build()
}

pub(super) fn surface_tree_back_to_front(root: &WlSurface) -> Vec<WlSurface> {
    let mut surfaces = Vec::new();
    smithay::wayland::compositor::with_surface_tree_upward(
        root,
        (),
        |_, _, ()| smithay::wayland::compositor::TraversalAction::DoChildren(()),
        |surface, _, ()| surfaces.push(surface.clone()),
        |_, _, ()| true,
    );
    surfaces
}

/// One mapped surface of a tree, where it stands in logical desktop
/// coordinates before any window presentation transform.
struct PlacedTreeSurface {
    surface: WlSurface,
    location: (f64, f64),
    size: (f64, f64),
    /// Buffer-space source crop.
    source: [f32; 4],
    /// `(commit, wl_buffer protocol ID)` the buffer's cache ID is made of.
    commit_raw: Option<(u64, u64)>,
    y_inverted: bool,
    /// A buffer transform the daemon's placements cannot express, so a
    /// display showing this surface is drawn by the broker.
    transformed: bool,
    /// True when `source` crops a strict sub-rectangle of the buffer (for
    /// example via `wp_viewporter`), which deform/effect shader sampling does
    /// not yet slice.
    cropped: bool,
}

fn placed_surface_tree(root: &WlSurface, origin: (f64, f64)) -> Vec<PlacedTreeSurface> {
    use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
    use smithay::wayland::compositor::TraversalAction;
    let mut placed = Vec::new();
    smithay::wayland::compositor::with_surface_tree_upward(
        root,
        origin,
        |_, states, location| {
            let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return TraversalAction::SkipChildren;
            };
            let Some(view) = data.lock().ok().and_then(|guard| guard.view()) else {
                return TraversalAction::SkipChildren;
            };
            TraversalAction::DoChildren((
                location.0 + f64::from(view.offset.x),
                location.1 + f64::from(view.offset.y),
            ))
        },
        |surface, states, location| {
            let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return;
            };
            let Ok(guard) = data.lock() else {
                return;
            };
            let Some(view) = guard.view() else {
                return;
            };
            let Some(buffer) = guard.buffer() else {
                return;
            };
            let buffer_scale = f64::from(guard.buffer_scale().max(1));
            let y_inverted = smithay::wayland::dmabuf::get_dmabuf(buffer)
                .is_ok_and(|dmabuf| dmabuf.y_inverted());
            let commit_raw = {
                use smithay::reexports::wayland_server::Resource as _;
                guard
                    .current_commit()
                    .distance(Some(
                        smithay::backend::renderer::utils::CommitCounter::default(),
                    ))
                    .map(|commit| (commit as u64, u64::from(buffer.id().protocol_id())))
            };
            let source = [
                (view.src.loc.x * buffer_scale) as f32,
                (view.src.loc.y * buffer_scale) as f32,
                (view.src.size.w * buffer_scale) as f32,
                (view.src.size.h * buffer_scale) as f32,
            ];
            let cropped =
                smithay::backend::renderer::buffer_dimensions(buffer).is_some_and(|dim| {
                    source[0].abs() > 0.5
                        || source[1].abs() > 0.5
                        || (source[2] - dim.w as f32).abs() > 0.5
                        || (source[3] - dim.h as f32).abs() > 0.5
                });
            placed.push(PlacedTreeSurface {
                surface: surface.clone(),
                location: (
                    location.0 + f64::from(view.offset.x),
                    location.1 + f64::from(view.offset.y),
                ),
                size: (f64::from(view.dst.w), f64::from(view.dst.h)),
                source,
                commit_raw,
                y_inverted,
                transformed: guard.buffer_transform() != smithay::utils::Transform::Normal,
                cropped,
            });
        },
        |_, _, _| true,
    );
    placed
}

/// The theme's own WGSL `window_effect` shader carried by `effect`, as the render daemon takes it,
/// with the frame it is measured in. `progress_override` supplies decoded morph `shown` progress
/// (`0.0..=1.0`); surface-local `morph_reach` (`mp.window_size.zw`) is projected per placed
/// surface in [`push_placement_group`] once desktop-space surface `bounds` are known.
fn placement_surface_effect(
    effect: &crate::desktop_protocol::WindowEffect,
    progress_override: Option<f32>,
) -> Option<(
    seeddesk_core::renderer_protocol::SurfaceWindowEffect,
    [f32; 4],
)> {
    let material = effect.material.as_ref()?;
    let frame = effect.frame.map(|v| v as f32 / 1024.0);
    if !(frame[2] > 0.0 && frame[3] > 0.0) {
        return None;
    }
    let margin = material.margin.map_or([0.0; 4], |margins| {
        margins.map(|v| {
            (v as f32 / 1024.0).clamp(
                0.0,
                seeddesk_core::renderer_protocol::MAX_SURFACE_EFFECT_MARGIN,
            )
        })
    });
    let progress = progress_override
        .unwrap_or_else(|| f32::from(effect.progress.min(1000)) / 1000.0)
        .clamp(0.0, 1.0);
    Some((
        seeddesk_core::renderer_protocol::SurfaceWindowEffect {
            shader: seeddesk_core::renderer_protocol::SurfaceWindowEffectShader::Custom(
                material.shader,
            ),
            uniforms: material.uniforms.map(|value| value as f32 / 1024.0),
            progress,
            time_ms: Some(effect.time_ms),
            margin,
            unscaled_size: None,
            morph_reach: None,
            reads_backdrop: material.reads_backdrop,
            quality_cost: material.quality_cost,
            frame: None,
        },
        frame,
    ))
}

fn placement_surface_deform(
    deform: &crate::desktop_protocol::Deformation,
    transform: PlacementTransform,
    unbent_bounds: [f32; 4],
    bent_bounds: [f32; 4],
    flat_bounds: [f32; 4],
) -> Option<(
    seeddesk_core::renderer_protocol::SurfaceDeformLattice,
    seeddesk_core::renderer_protocol::SurfaceDeform,
)> {
    let first = deform.frames.first()?;
    let [cols, rows] = deform.lattice;
    if !(2..=seeddesk_core::renderer_protocol::MAX_SURFACE_DEFORM_SIDE).contains(&cols)
        || !(2..=seeddesk_core::renderer_protocol::MAX_SURFACE_DEFORM_SIDE).contains(&rows)
    {
        return None;
    }
    let expected = usize::from(cols) * usize::from(rows);
    if first.offsets.len() != expected || (!first.shade.is_empty() && first.shade.len() != expected)
    {
        return None;
    }
    let frame = deform.frame.map(|v| v as f32 / 1024.0);
    if !(frame.iter().all(|v| v.is_finite()) && frame[2] > 0.0 && frame[3] > 0.0) {
        return None;
    }
    if !(unbent_bounds.iter().all(|v| v.is_finite())
        && unbent_bounds[2] > 0.0
        && unbent_bounds[3] > 0.0)
    {
        return None;
    }
    let scale = [transform.factor[0] as f32, transform.factor[1] as f32];
    let pivot = [transform.pivot[0] as f32, transform.pivot[1] as f32];
    let translation = [
        transform.translation[0] as f32,
        transform.translation[1] as f32,
    ];
    if !(scale.iter().all(|&s| s.is_finite() && s > 0.0)
        && pivot.iter().all(|v| v.is_finite())
        && translation.iter().all(|v| v.is_finite()))
    {
        return None;
    }
    let max_extent = seeddesk_core::renderer_protocol::MAX_SURFACE_DEFORM_EXTENT;
    let overshoot = if deform.smooth { 1.3 } else { 1.0 };
    if bent_bounds[0] < flat_bounds[0] - max_extent
        || bent_bounds[1] < flat_bounds[1] - max_extent
        || bent_bounds[0] + bent_bounds[2] > flat_bounds[0] + flat_bounds[2] + max_extent
        || bent_bounds[1] + bent_bounds[3] > flat_bounds[1] + flat_bounds[3] + max_extent
    {
        return None;
    }
    let mut offsets = Vec::with_capacity(expected);
    for o in &first.offsets {
        let dx = o[0] as f32 / 1024.0;
        let dy = o[1] as f32 / 1024.0;
        if !(dx.is_finite()
            && dy.is_finite()
            && (dx * scale[0]).abs() * overshoot <= max_extent
            && (dy * scale[1]).abs() * overshoot <= max_extent)
        {
            return None;
        }
        offsets.push([dx, dy]);
    }
    let shade = first
        .shade
        .iter()
        .map(|&s| (f32::from(s) / 1000.0).clamp(-1.0, 1.0))
        .collect();
    let lattice = seeddesk_core::renderer_protocol::SurfaceDeformLattice {
        lattice: deform.lattice,
        frame,
        smooth: deform.smooth,
        offsets,
        shade,
    };
    let deform_ref = seeddesk_core::renderer_protocol::SurfaceDeform {
        lattice_index: 0,
        unbent_bounds,
        scale,
        pivot,
        translation,
    };
    Some((lattice, deform_ref))
}

#[derive(Clone, Debug, PartialEq)]
struct PlacementPresentation<'a> {
    transform: PlacementTransform,
    deform: Option<&'a crate::desktop_protocol::Deformation>,
    effect: Option<(
        seeddesk_core::renderer_protocol::SurfaceWindowEffect,
        [f32; 4],
    )>,
    /// Desktop-space logical morph clip `[x, y, width, height]` and whether the morph is holding.
    morph: Option<([f32; 4], bool)>,
}

impl PlacementPresentation<'_> {
    const IDENTITY: Self = Self {
        transform: PlacementTransform::IDENTITY,
        deform: None,
        effect: None,
        morph: None,
    };
}

/// Resolves a window presentation into a daemon-expressible scale/move/opacity plus optional
/// deformation lattice, native morph crop clip, and theme window-effect shader, or returns the
/// broker fallback reason when the daemon cannot express it.
fn placement_transform<'a>(
    visual: Option<&'a crate::desktop_protocol::WindowVisualTransform>,
    supports_surface_effects: bool,
    supports_combined_surface_effects: bool,
) -> std::result::Result<PlacementPresentation<'a>, BrokerFrameReason> {
    let Some(value) = visual.filter(|value| !value.is_identity()) else {
        return Ok(PlacementPresentation::IDENTITY);
    };
    let transform = PlacementTransform {
        opacity: f32::from(value.opacity.min(1000)) / 1000.0,
        factor: [
            f64::from(value.scale[0]) / 1000.0,
            f64::from(value.scale[1]) / 1000.0,
        ],
        pivot: [
            f64::from(value.pivot[0]) / 1024.0,
            f64::from(value.pivot[1]) / 1024.0,
        ],
        translation: [
            f64::from(value.translation[0]) / 1024.0,
            f64::from(value.translation[1]) / 1024.0,
        ],
    };
    let (effect, morph) = if let Some(effect) = value.effect.as_ref() {
        if !(effect.frame[2] > 0 && effect.frame[3] > 0) {
            return Err(BrokerFrameReason::WindowEffect);
        }
        let morph_decoded = effect.morph.map(|crop| {
            let (holding, shown, cur_reach) = crop.current_reach(effect.progress);
            let [fx, fy, fw, fh] = effect.frame.map(|v| v as f32 / 1024.0);
            let morph_clip = transform.bounds(
                (f64::from(fx), f64::from(fy)),
                (
                    f64::from((fw * cur_reach[0]).max(0.0)),
                    f64::from((fh * cur_reach[1]).max(0.0)),
                ),
            );
            (morph_clip, holding, shown)
        });
        let surface_effect = if effect.material.is_some() {
            let drawn = if value.deform.is_some() {
                supports_combined_surface_effects
            } else {
                supports_surface_effects
            };
            let shown = morph_decoded.map(|(_, _, shown)| shown);
            Some(
                drawn
                    .then(|| placement_surface_effect(effect, shown))
                    .flatten()
                    .ok_or(BrokerFrameReason::WindowEffect)?,
            )
        } else {
            if morph_decoded.is_none() {
                return Err(BrokerFrameReason::WindowEffect);
            }
            None
        };
        (
            surface_effect,
            morph_decoded.map(|(clip, holding, _)| (clip, holding)),
        )
    } else {
        (None, None)
    };
    let deform = value
        .deform
        .as_ref()
        .map(|deform| {
            (supports_surface_effects && !deform.frames.is_empty())
                .then_some(deform)
                .ok_or(BrokerFrameReason::WindowDeform)
        })
        .transpose()?;
    Ok(PlacementPresentation {
        transform,
        deform,
        effect,
        morph,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PlacementTransform {
    opacity: f32,
    factor: [f64; 2],
    pivot: [f64; 2],
    translation: [f64; 2],
}

impl PlacementTransform {
    const IDENTITY: Self = Self {
        opacity: 1.0,
        factor: [1.0, 1.0],
        pivot: [0.0, 0.0],
        translation: [0.0, 0.0],
    };

    /// `[x, y, width, height]` moved where the presentation shows it.
    fn bounds(self, location: (f64, f64), size: (f64, f64)) -> [f32; 4] {
        let place = |axis: usize, value: f64| {
            self.pivot[axis]
                + (value - self.pivot[axis]) * self.factor[axis]
                + self.translation[axis]
        };
        [
            place(0, location.0) as f32,
            place(1, location.1) as f32,
            (size.0 * self.factor[0]) as f32,
            (size.1 * self.factor[1]) as f32,
        ]
    }
}

fn placement_intersects(bounds: [f32; 4], rect: Rect) -> bool {
    let (left, top) = (rect.x as f32, rect.y as f32);
    let (right, bottom) = (left + rect.width as f32, top + rect.height as f32);
    bounds[2] > 0.0
        && bounds[3] > 0.0
        && bounds[0] < right
        && bounds[0] + bounds[2] > left
        && bounds[1] < bottom
        && bounds[1] + bounds[3] > top
}

fn rect_to_placement(rect: Rect) -> [f32; 4] {
    [
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    ]
}

fn intersect_f32_rects(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = (a[0] + a[2]).min(b[0] + b[2]);
    let y1 = (a[1] + a[3]).min(b[1] + b[3]);
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

struct PlacementGroup<'a> {
    root: &'a WlSurface,
    private_input: bool,
    origin: (f64, f64),
    layer: seeddesk_core::renderer_protocol::CompositedSurfaceLayer,
    above_shell: bool,
    transform: PlacementTransform,
    deform: Option<&'a crate::desktop_protocol::Deformation>,
    effect: Option<&'a (
        seeddesk_core::renderer_protocol::SurfaceWindowEffect,
        [f32; 4],
    )>,
    clip: Option<Rect>,
    morph_clip: Option<[f32; 4]>,
    /// What `root` alone carries of its window's chrome.
    chrome: Option<seeddesk_core::renderer_protocol::SurfaceWindowChrome>,
}

/// The chrome of `window` as `transform` shows it, for the placement of the window's own surface.
/// `None` where the desktop can have drawn none under a number of its own.
fn window_chrome(
    window: &WindowSnapshot,
    transform: PlacementTransform,
) -> Option<seeddesk_core::renderer_protocol::SurfaceWindowChrome> {
    let chrome = seeddesk_core::renderer_protocol::SurfaceWindowChrome {
        window: window.id,
        frame: rect_to_placement(window.outer_rectangle),
        scale: transform.factor.map(|value| value as f32),
        pivot: transform.pivot.map(|value| value as f32),
        translation: transform.translation.map(|value| value as f32),
        clip: None,
        opacity: None,
    };
    chrome.validate().is_ok().then_some(chrome)
}

fn inlay_group(
    inlay: &InlaySnapshot,
    layer: seeddesk_core::renderer_protocol::CompositedSurfaceLayer,
    above_shell: bool,
) -> PlacementGroup<'_> {
    PlacementGroup {
        root: &inlay.surface,
        private_input: false,
        origin: (f64::from(inlay.rectangle.x), f64::from(inlay.rectangle.y)),
        layer,
        above_shell,
        transform: PlacementTransform::IDENTITY,
        deform: None,
        effect: None,
        clip: Some(inlay.rectangle),
        morph_clip: None,
        chrome: None,
    }
}

#[derive(Default)]
struct DaemonFrameSurfaces {
    placements: Vec<seeddesk_core::renderer_protocol::CompositedSurfacePlacement>,
    deform_lattices: Vec<seeddesk_core::renderer_protocol::SurfaceDeformLattice>,
    /// Every surface placed, which the frame's presentation feedback names.
    surfaces: Vec<WlSurface>,
}

impl DaemonFrameSurfaces {
    fn intern_deform_lattice(
        &mut self,
        lattice: seeddesk_core::renderer_protocol::SurfaceDeformLattice,
    ) -> Option<u16> {
        if let Some(existing) = self.deform_lattices.iter().position(|c| *c == lattice) {
            return u16::try_from(existing).ok();
        }
        if self.deform_lattices.len() >= seeddesk_core::renderer_protocol::MAX_FRAME_DEFORM_LATTICES
        {
            return None;
        }
        let idx = u16::try_from(self.deform_lattices.len()).ok()?;
        self.deform_lattices.push(lattice);
        Some(idx)
    }
}

fn shown_refused_buffer<'a>(
    placements: &[seeddesk_core::renderer_protocol::CompositedSurfacePlacement],
    refused_surfaces: &'a RefusedSurfaces,
) -> Option<(u64, &'a BufferRefusal)> {
    placements.iter().find_map(|placement| {
        refused_surfaces
            .get(&placement.surface_id)
            .map(|refusal| (placement.surface_id, refusal))
    })
}

fn shown_refusal(
    wayland: &WaylandState,
    frame: &DaemonFrameSurfaces,
    composited: &[(u64, WlSurface)],
    refused_surfaces: &RefusedSurfaces,
) -> Option<BrokerDraw> {
    let (surface_id, refusal) = shown_refused_buffer(&frame.placements, refused_surfaces)?;
    Some(
        match composited
            .iter()
            .find(|(candidate, _)| *candidate == surface_id)
        {
            Some((_, surface)) => {
                BrokerDraw::about(refusal.reason, wayland, surface, refusal.refusal.as_deref())
            }
            None => refusal.reason.into(),
        },
    )
}

/// Collects and registers a display's Wayland surfaces with daemon; rejects inexpressible
/// placements before copying client SHM buffers or invoking the daemon.
#[allow(clippy::too_many_arguments)]
fn plan_daemon_frame(
    wayland: &WaylandState,
    daemon: &mut rendering::daemon_host::RenderDaemonHost,
    lookup: &PlacementLookup<'_>,
    scene_plane: ScenePlane,
    windows: &[WindowSnapshot],
    inlays: &[InlaySnapshot],
    client_dnd_icon: Option<&ClientDndIconSnapshot>,
) -> std::result::Result<DaemonFrameSurfaces, BrokerDraw> {
    let frame = daemon_frame_surfaces(lookup, scene_plane, windows, inlays, client_dnd_icon)
        .map_err(|inexpressible| inexpressible.broker_draw(wayland))?;
    let refused =
        sync_client_buffers(daemon, lookup.surface_ids).ok_or(BrokerFrameReason::DaemonFailed)?;
    // A window whose buffer the daemon cannot import would vanish from its
    // frame: every display showing one is drawn by the broker's renderer
    // instead, while the others stay on the daemon.
    match shown_refusal(wayland, &frame, lookup.surface_ids, &refused) {
        Some(draw) => Err(draw),
        None => Ok(frame),
    }
}

#[cfg(test)]
impl Runtime {
    pub(in crate::compositor) fn plan_headless_daemon_frame(
        &mut self,
        daemon: &mut rendering::daemon_host::RenderDaemonHost,
        output: Rect,
    ) -> std::result::Result<
        Vec<seeddesk_core::renderer_protocol::CompositedSurfacePlacement>,
        BrokerDraw,
    > {
        self.plan_headless_daemon_frame_with_lattices(daemon, output)
            .map(|(placements, _)| placements)
    }

    pub(in crate::compositor) fn plan_headless_daemon_frame_with_lattices(
        &mut self,
        daemon: &mut rendering::daemon_host::RenderDaemonHost,
        output: Rect,
    ) -> std::result::Result<
        (
            Vec<seeddesk_core::renderer_protocol::CompositedSurfacePlacement>,
            Vec<seeddesk_core::renderer_protocol::SurfaceDeformLattice>,
        ),
        BrokerDraw,
    > {
        let windows = self.wayland.window_snapshots_on(Some(output));
        let inlays = self.wayland.inlay_snapshots();
        let client_dnd_icon = self
            .wayland
            .client_dnd_icon_snapshot_at(self.model.pointer());
        let composited =
            self.daemon_composited_surfaces(&windows, &inlays, client_dnd_icon.as_ref());
        let supports_surface_effects = daemon.supports_surface_effects();
        let supports_combined_surface_effects = daemon.supports_combined_surface_effects();
        let moves_window_chrome = daemon.moves_window_chrome();
        let clips_window_chrome = daemon.clips_window_chrome();
        let effects_whole_windows = daemon.effects_whole_windows();
        let chrome_windows = self
            .wayland
            .desktop_appearance
            .gpu_scene
            .retained_scene
            .as_ref()
            .map_or(&[][..], |payload| payload.chrome_windows.as_slice());
        let max_frame_surfaces_payload_bytes = daemon.max_frame_surfaces_payload_bytes();
        plan_daemon_frame(
            &self.wayland,
            daemon,
            &PlacementLookup {
                output,
                surface_ids: &composited,
                registered_colors: &std::collections::BTreeSet::new(),
                supports_surface_effects,
                supports_combined_surface_effects,
                moves_window_chrome,
                clips_window_chrome,
                effects_whole_windows,
                chrome_windows,
                max_frame_surfaces_payload_bytes,
            },
            self.wayland.desktop_appearance.scene_plane,
            &windows,
            &inlays,
            client_dnd_icon.as_ref(),
        )
        .map(|frame| (frame.placements, frame.deform_lattices))
    }
}

#[derive(Clone, Debug)]
struct Inexpressible {
    reason: BrokerFrameReason,
    surface: Option<WlSurface>,
}

impl Inexpressible {
    fn new(reason: BrokerFrameReason, surface: &WlSurface) -> Self {
        Self {
            reason,
            surface: Some(surface.clone()),
        }
    }

    fn broker_draw(self, wayland: &WaylandState) -> BrokerDraw {
        match self.surface {
            Some(surface) => BrokerDraw::about(self.reason, wayland, &surface, None),
            None => self.reason.into(),
        }
    }
}

struct PlacementLookup<'a> {
    output: Rect,
    /// Every composited surface with its renderer surface ID; a frame holds
    /// a few dozen, so a scan costs less than hashing protocol objects.
    surface_ids: &'a [(u64, WlSurface)],
    registered_colors: &'a std::collections::BTreeSet<u64>,
    supports_surface_effects: bool,
    supports_combined_surface_effects: bool,
    /// Whether each window's placement names the chrome drawn for it
    /// ([`RenderDaemonHost::moves_window_chrome`]).
    ///
    /// [`RenderDaemonHost::moves_window_chrome`]: rendering::daemon_host::RenderDaemonHost::moves_window_chrome
    moves_window_chrome: bool,
    /// Whether the daemon clips/hides carried window chrome for native morph-crop
    /// ([`RenderDaemonHost::clips_window_chrome`]).
    clips_window_chrome: bool,
    /// Whether the daemon runs a window effect over a window's surface and carried chrome
    /// together ([`RenderDaemonHost::effects_whole_windows`]).
    ///
    /// [`RenderDaemonHost::effects_whole_windows`]: rendering::daemon_host::RenderDaemonHost::effects_whole_windows
    effects_whole_windows: bool,
    /// Sorted window IDs whose `window_chrome_group` nodes actually exist in the retained scene
    /// held by the daemon (`RetainedScenePayload::chrome_windows`).
    chrome_windows: &'a [u64],
    max_frame_surfaces_payload_bytes: usize,
}

/// Whether `retained_scene` actually contains `window_chrome_group` nodes for `window`.
pub(in crate::compositor) fn retained_scene_groups_chrome(
    retained_scene: Option<&crate::desktop_protocol::RetainedScenePayload>,
    window: u64,
) -> bool {
    retained_scene.is_some_and(|payload| payload.chrome_windows.binary_search(&window).is_ok())
}

/// Pre-plan decision used by `drawn_only_by_broker`: a moving window's chrome can only be
/// carried on the daemon if both the daemon supports it AND the daemon's current retained scene
/// actually holds `window_chrome_group(window)`.
pub(in crate::compositor) fn daemon_precheck_carries_window_chrome(
    retained_scene: Option<&crate::desktop_protocol::RetainedScenePayload>,
    moves_window_chrome: bool,
    clips_window_chrome: bool,
    window: u64,
    morph: bool,
) -> bool {
    retained_scene_groups_chrome(retained_scene, window)
        && if morph {
            clips_window_chrome
        } else {
            moves_window_chrome
        }
}

/// Post-plan decision used by `submit_retained_scene_frame`: whether `placements` carries
/// `window`'s chrome on the daemon (`daemon_frame_surfaces` attaches `placement.chrome` only for
/// windows present in `RetainedScenePayload::chrome_windows`).
pub(in crate::compositor) fn daemon_frame_carries_window_chrome(
    placements: &[seeddesk_core::renderer_protocol::CompositedSurfacePlacement],
    moves_window_chrome: bool,
    clips_window_chrome: bool,
    window: u64,
    morph: bool,
) -> bool {
    placements.iter().any(|placement| {
        placement.chrome.is_some_and(|chrome| {
            chrome.window == window
                && if morph {
                    clips_window_chrome && chrome.clip.is_some()
                } else {
                    moves_window_chrome
                }
        })
    })
}

/// Whether any visible moving shell-art run in `gpu_scene` is uncarried by `placements`,
/// requiring fallback to `BrokerFrameReason::ShellArtPresented`.
pub(in crate::compositor) fn daemon_frame_has_uncarried_shell_art(
    tracks: &crate::compositor::presentation_tracks::PresentationTracks,
    gpu_scene: &crate::desktop_protocol::GpuScene,
    presented_at: std::time::Instant,
    display_scene: Option<(&[crate::desktop_protocol::SolidSceneElement], Rect)>,
    placements: &[seeddesk_core::renderer_protocol::CompositedSurfacePlacement],
    moves_window_chrome: bool,
    clips_window_chrome: bool,
) -> bool {
    tracks.shell_art_presented(gpu_scene, presented_at, display_scene, &|window, morph| {
        daemon_frame_carries_window_chrome(
            placements,
            moves_window_chrome,
            clips_window_chrome,
            window,
            morph,
        )
    })
}

/// Where `group`'s window effect, measured by the desktop over `effect_frame` (its unmoved
/// `[x, y, width, height]`), is shown when the daemon runs it over the whole window: the root
/// surface standing at unmoved `unbent` together with the title bar its carried chrome draws.
/// `None` when the effect is measured over the surface alone: an older daemon, no carried chrome,
/// a morph (whose chrome the daemon clips apart), or a frame the surface already fills.
fn whole_window_frame(
    group: &PlacementGroup<'_>,
    lookup: &PlacementLookup<'_>,
    unbent: [f32; 4],
    effect_frame: [f32; 4],
) -> Option<[f32; 4]> {
    (lookup.effects_whole_windows
        && group.chrome.is_some()
        && group.morph_clip.is_none()
        && effect_frame[2] > 0.0
        && effect_frame[3] > 0.0
        && !rect_contains_within(unbent, effect_frame, 1.5))
    .then(|| {
        group.transform.bounds(
            (f64::from(effect_frame[0]), f64::from(effect_frame[1])),
            (f64::from(effect_frame[2]), f64::from(effect_frame[3])),
        )
    })
}

fn union_bounds(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let x0 = a[0].min(b[0]);
    let y0 = a[1].min(b[1]);
    let x1 = (a[0] + a[2]).max(b[0] + b[2]);
    let y1 = (a[1] + a[3]).max(b[1] + b[3]);
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

fn expand_bounds(bounds: [f32; 4], margin: [f32; 4]) -> [f32; 4] {
    [
        bounds[0] - margin[0],
        bounds[1] - margin[1],
        bounds[2] + margin[0] + margin[2],
        bounds[3] + margin[1] + margin[3],
    ]
}

fn rect_contains_within(outer: [f32; 4], inner: [f32; 4], eps: f32) -> bool {
    outer[0] <= inner[0] + eps
        && outer[1] <= inner[1] + eps
        && outer[0] + outer[2] >= inner[0] + inner[2] - eps
        && outer[1] + outer[3] >= inner[1] + inner[3] - eps
}

/// Projects desktop-space `morph_clip` into a placed surface's own `bounds`-local `[0..1]`
/// coordinates (`mp.window_size.zw`). Returns `None` when no morph clip is active or when
/// `morph_clip` covers all of `bounds` along both axes (`[1.0, 1.0]`), matching non-cropped frames.
fn surface_morph_reach(morph_clip: Option<[f32; 4]>, bounds: [f32; 4]) -> Option<[f32; 2]> {
    let morph_clip = morph_clip?;
    let reach = [
        if bounds[2] > 0.0 {
            ((f64::from(morph_clip[0]) + f64::from(morph_clip[2]) - f64::from(bounds[0]))
                / f64::from(bounds[2]))
            .clamp(0.0, 1.0) as f32
        } else {
            0.0
        },
        if bounds[3] > 0.0 {
            ((f64::from(morph_clip[1]) + f64::from(morph_clip[3]) - f64::from(bounds[1]))
                / f64::from(bounds[3]))
            .clamp(0.0, 1.0) as f32
        } else {
            0.0
        },
    ];
    (reach[0] < 1.0 || reach[1] < 1.0).then_some(reach)
}

/// Resolves the morph clip applied to `placement.clip`:
/// - Omits a redundant clip when `morph_clip` already contains `bounds` within `0.5` logical px
///   (e.g. `cur_reach == [1.0, 1.0]` or pre-redraw morphs), so effect margins are never cut off.
/// - When `effect` carries a non-zero pass `margin` (`[left, top, right, bottom]`), expands the
///   active `morph_clip` outward by `margin` scaled by `scale` so overlay margins remain visible
///   past the morph boundary while `group.clip` still enforces parent/output clipping.
/// - Marginless effects and morph-only placements stay strictly cropped to `morph_clip`.
fn effective_morph_clip(
    morph_clip: Option<[f32; 4]>,
    bounds: [f32; 4],
    effect: Option<&seeddesk_core::renderer_protocol::SurfaceWindowEffect>,
    scale: [f64; 2],
) -> Option<[f32; 4]> {
    let morph_clip = morph_clip?;
    if rect_contains_within(morph_clip, bounds, 0.5) {
        return None;
    }
    if let Some(effect) = effect {
        if effect.margin.iter().any(|&m| m > 0.0) {
            let scaled_margin = [
                effect.margin[0] * scale[0] as f32,
                effect.margin[1] * scale[1] as f32,
                effect.margin[2] * scale[0] as f32,
                effect.margin[3] * scale[1] as f32,
            ];
            return Some(expand_bounds(morph_clip, scaled_margin));
        }
    }
    Some(morph_clip)
}

fn push_placement_group(
    group: &PlacementGroup<'_>,
    lookup: &PlacementLookup<'_>,
    out: &mut DaemonFrameSurfaces,
) -> std::result::Result<(), Inexpressible> {
    let mut effect_applied = false;
    for placed in placed_surface_tree(group.root, group.origin) {
        let bounds = group.transform.bounds(placed.location, placed.size);
        let unbent = [
            placed.location.0 as f32,
            placed.location.1 as f32,
            placed.size.0 as f32,
            placed.size.1 as f32,
        ];
        let mut check_bounds = bounds;
        let mut bent_bounds = bounds;
        if let Some(deform) = group.deform {
            let bent_scene = deform.bent_bounds(
                [
                    placed.location.0 * 1024.0,
                    placed.location.1 * 1024.0,
                    placed.size.0 * 1024.0,
                    placed.size.1 * 1024.0,
                ],
                12.0 * 1024.0,
                4.0 * 1024.0,
            );
            bent_bounds = group.transform.bounds(
                (bent_scene[0] / 1024.0, bent_scene[1] / 1024.0),
                (bent_scene[2] / 1024.0, bent_scene[3] / 1024.0),
            );
            let x0 = check_bounds[0].min(bent_bounds[0]);
            let y0 = check_bounds[1].min(bent_bounds[1]);
            let x1 = (check_bounds[0] + check_bounds[2]).max(bent_bounds[0] + bent_bounds[2]);
            let y1 = (check_bounds[1] + check_bounds[3]).max(bent_bounds[1] + bent_bounds[3]);
            check_bounds = [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)];
        }
        if let Some((effect, effect_frame)) = group.effect {
            if let Some(frame) = whole_window_frame(group, lookup, unbent, *effect_frame) {
                check_bounds = union_bounds(check_bounds, frame);
            }
            let scaled_margin = [
                effect.margin[0] * group.transform.factor[0] as f32,
                effect.margin[1] * group.transform.factor[1] as f32,
                effect.margin[2] * group.transform.factor[0] as f32,
                effect.margin[3] * group.transform.factor[1] as f32,
            ];
            check_bounds = expand_bounds(check_bounds, scaled_margin);
        }
        let visible =
            group
                .clip
                .map_or(placement_intersects(check_bounds, lookup.output), |clip| {
                    placement_intersects(check_bounds, clip)
                        && rectangles_intersect(clip, lookup.output)
                });
        if !visible {
            continue;
        }
        if placed.transformed {
            return Err(Inexpressible::new(
                BrokerFrameReason::SurfaceTransform,
                &placed.surface,
            ));
        }
        let Some(surface_id) = lookup
            .surface_ids
            .iter()
            .find(|(_, surface)| *surface == placed.surface)
            .map(|(surface_id, _)| *surface_id)
        else {
            continue;
        };
        let Some((commit_raw, buffer_raw)) = placed.commit_raw else {
            continue;
        };
        let buffer_id = client_buffer_cache_id(surface_id, commit_raw, buffer_raw);
        let color_description_id =
            wayland_color_management::committed_surface_color(&placed.surface)
                .description
                .map(|record| record.identity())
                .filter(|id| lookup.registered_colors.contains(id));
        let shows_host_card =
            group.private_input || wayland_extensions::committed_host_card(&placed.surface);
        let deform = if shows_host_card {
            None
        } else if let Some(deform) = group.deform {
            if placed.cropped {
                return Err(Inexpressible::new(
                    BrokerFrameReason::WindowDeform,
                    &placed.surface,
                ));
            }
            let (lattice, mut deform_ref) =
                placement_surface_deform(deform, group.transform, unbent, bent_bounds, bounds)
                    .ok_or_else(|| {
                        Inexpressible::new(BrokerFrameReason::WindowDeform, &placed.surface)
                    })?;
            deform_ref.lattice_index = out.intern_deform_lattice(lattice).ok_or_else(|| {
                Inexpressible::new(BrokerFrameReason::WindowDeform, &placed.surface)
            })?;
            Some(deform_ref)
        } else {
            None
        };
        let effect = if shows_host_card {
            None
        } else if let Some((surface_effect, effect_frame)) = group.effect {
            // A single uncropped root surface takes the daemon effect directly (including SSD
            // windows whose frame includes a title bar and pre-redraw morphs whose buffer is still
            // at the old content size). Any subsurface or cropped surface still falls back.
            if effect_applied || placed.cropped || placed.surface != *group.root {
                return Err(Inexpressible::new(
                    BrokerFrameReason::WindowEffect,
                    &placed.surface,
                ));
            }
            effect_applied = true;
            let mut resolved = surface_effect.clone();
            if let Some(frame) = whole_window_frame(group, lookup, unbent, *effect_frame) {
                // The title bar burns, shatters or unrolls with the window: the daemon runs the
                // effect over the surface and the carried chrome together, measured in the whole
                // window's frame.
                resolved.frame = Some(frame);
                if (frame[2] - effect_frame[2]).abs() > 1e-3
                    || (frame[3] - effect_frame[3]).abs() > 1e-3
                {
                    resolved.unscaled_size = Some([effect_frame[2], effect_frame[3]]);
                }
            } else if unbent[2] > 0.0
                && unbent[3] > 0.0
                && ((unbent[2] - bounds[2]).abs() > 1e-3 || (unbent[3] - bounds[3]).abs() > 1e-3)
            {
                resolved.unscaled_size = Some([unbent[2], unbent[3]]);
            }
            resolved.morph_reach = surface_morph_reach(group.morph_clip, bounds);
            Some(resolved)
        } else {
            None
        };
        let morph_clip = effective_morph_clip(
            group.morph_clip,
            bounds,
            effect.as_ref(),
            group.transform.factor,
        );
        let clip = match (group.clip.map(rect_to_placement), morph_clip) {
            (Some(a), Some(b)) => Some(intersect_f32_rects(a, b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        out.placements.push(
            seeddesk_core::renderer_protocol::CompositedSurfacePlacement {
                surface_id,
                buffer_id,
                bounds,
                source_rect: placed.source,
                clip,
                corner_radius: 0.0, // theme-ratchet: content
                opacity: group.transform.opacity,
                layer: group.layer,
                above_shell: group.above_shell,
                color_description_id,
                y_inverted: placed.y_inverted,
                shows_host_card,
                deform,
                effect,
                chrome: group.chrome.filter(|_| placed.surface == *group.root),
            },
        );
        out.surfaces.push(placed.surface);
        if out.placements.len() > seeddesk_core::renderer_protocol::MAX_FRAME_SURFACES {
            return Err(Inexpressible {
                reason: BrokerFrameReason::TooManySurfaces,
                surface: None,
            });
        }
    }
    Ok(())
}

/// The live surfaces of one output's frame in the exact back-to-front order
/// [`frame_elements`] paints them: background and bottom panels, every window
/// bottom to top with each lower window's popups above it, top panels, the
/// frontmost window's popups and the overlay panels, and the drag icon — each
/// of the last three over the shell's chrome on the Chrome plane and beneath
/// the shell when the scene stands above clients. An error when a surface on
/// the output needs what only the broker's renderer draws.
fn daemon_frame_surfaces(
    lookup: &PlacementLookup<'_>,
    scene_plane: ScenePlane,
    windows: &[WindowSnapshot],
    inlays: &[InlaySnapshot],
    client_dnd_icon: Option<&ClientDndIconSnapshot>,
) -> std::result::Result<DaemonFrameSurfaces, Inexpressible> {
    use crate::desktop_protocol::LayerLevel;
    use seeddesk_core::renderer_protocol::CompositedSurfaceLayer as Layer;
    let mut out = DaemonFrameSurfaces::default();
    if scene_plane == ScenePlane::Exclusive {
        return Ok(out);
    }
    let shell_above_clients = scene_plane.above_clients();
    // The element list is front to back, so each level's inlays are pushed in
    // reverse to stand back to front.
    for level in [LayerLevel::Background, LayerLevel::Bottom] {
        for inlay in inlays
            .iter()
            .rev()
            .filter(|inlay| inlay.level == Some(level))
        {
            if !rectangles_intersect(inlay.rectangle, lookup.output) {
                continue;
            }
            push_placement_group(
                &inlay_group(inlay, Layer::BelowWindows, false),
                lookup,
                &mut out,
            )?;
        }
    }
    let window_count = windows.len();
    let mut top_presentation = None;
    for (index, window) in windows.iter().enumerate() {
        // Check the actual surface trees, including protruding subsurfaces
        // and popups. A window's outer rectangle alone is insufficient.
        if let Some(bend) = window
            .visual
            .as_ref()
            .filter(|v| v.takes_input())
            .and_then(|v| v.deform.as_ref())
        {
            let region = crate::compositor::presentation_tracks::bend_region(bend, lookup.output);
            let reaches = |root: &WlSurface, x: i32, y: i32| {
                placed_surface_tree(root, (f64::from(x), f64::from(y)))
                    .into_iter()
                    .any(|placed| {
                        placement_intersects(
                            PlacementTransform::IDENTITY.bounds(placed.location, placed.size),
                            region,
                        )
                    })
            };
            if !reaches(&window.surface, window.origin.x, window.origin.y)
                && !window
                    .popups
                    .iter()
                    .any(|p| reaches(&p.surface, p.origin.x, p.origin.y))
            {
                continue;
            }
        }
        let presentation = placement_transform(
            window.visual.as_ref(),
            lookup.supports_surface_effects,
            lookup.supports_combined_surface_effects,
        )
        .map_err(|reason| Inexpressible::new(reason, &window.surface))?;
        // The broker runs an effect over every surface of its window, popups included, each
        // measured in the window's frame (`present_window_elements`). A placement's effect is
        // measured in its own surface, so a popup would stand plain over an effected window:
        // the broker draws both.
        if presentation.effect.is_some() && !window.popups.is_empty() {
            return Err(Inexpressible::new(
                BrokerFrameReason::WindowEffect,
                &window.surface,
            ));
        }
        let morph_clip = presentation.morph.map(|(clip, _)| clip);
        let chrome_grouped = lookup.chrome_windows.binary_search(&window.id).is_ok();
        let chrome = if chrome_grouped
            && (lookup.moves_window_chrome
                || (lookup.clips_window_chrome && presentation.morph.is_some()))
        {
            window_chrome(window, presentation.transform).and_then(|mut chrome| {
                if let (Some((morph_clip, holding)), true) =
                    (presentation.morph, lookup.clips_window_chrome)
                {
                    chrome.clip = Some(chrome.clip.map_or(morph_clip, |existing| {
                        intersect_f32_rects(existing, morph_clip)
                    }));
                    chrome.opacity = holding.then_some(0.0);
                }
                chrome.validate().ok().map(|()| chrome)
            })
        } else {
            None
        };
        push_placement_group(
            &PlacementGroup {
                root: &window.surface,
                private_input: window.private_input,
                origin: (f64::from(window.origin.x), f64::from(window.origin.y)),
                layer: Layer::Window,
                above_shell: false,
                transform: presentation.transform,
                deform: presentation.deform,
                effect: presentation.effect.as_ref(),
                clip: None,
                morph_clip,
                chrome,
            },
            lookup,
            &mut out,
        )?;
        if index + 1 == window_count {
            top_presentation = Some((presentation.transform, presentation.deform, morph_clip));
            continue;
        }
        for popup in window.popups.iter().rev() {
            push_placement_group(
                &PlacementGroup {
                    root: &popup.surface,
                    private_input: window.private_input,
                    origin: (f64::from(popup.origin.x), f64::from(popup.origin.y)),
                    layer: Layer::Popup,
                    above_shell: false,
                    transform: presentation.transform,
                    deform: presentation.deform,
                    effect: None,
                    clip: None,
                    morph_clip,
                    chrome: None,
                },
                lookup,
                &mut out,
            )?;
        }
    }
    for inlay in inlays
        .iter()
        .rev()
        .filter(|inlay| inlay.level == Some(LayerLevel::Top))
    {
        if !rectangles_intersect(inlay.rectangle, lookup.output) {
            continue;
        }
        push_placement_group(
            &inlay_group(inlay, Layer::TopPanel, false),
            lookup,
            &mut out,
        )?;
    }
    if let Some((top, (transform, deform, morph_clip))) = windows.last().zip(top_presentation) {
        for popup in top.popups.iter().rev() {
            push_placement_group(
                &PlacementGroup {
                    root: &popup.surface,
                    private_input: top.private_input,
                    origin: (f64::from(popup.origin.x), f64::from(popup.origin.y)),
                    layer: Layer::Popup,
                    above_shell: !shell_above_clients,
                    transform,
                    deform,
                    effect: None,
                    clip: None,
                    morph_clip,
                    chrome: None,
                },
                lookup,
                &mut out,
            )?;
        }
    }
    for inlay in inlays
        .iter()
        .rev()
        .filter(|inlay| matches!(inlay.level, None | Some(LayerLevel::Overlay)))
    {
        if !rectangles_intersect(inlay.rectangle, lookup.output) {
            continue;
        }
        push_placement_group(
            &inlay_group(inlay, Layer::Overlay, !shell_above_clients),
            lookup,
            &mut out,
        )?;
    }
    if let Some(icon) = client_dnd_icon.filter(|icon| {
        icon.surface.is_alive() && rectangles_intersect(icon.rectangle, lookup.output)
    }) {
        push_placement_group(
            &PlacementGroup {
                root: &icon.surface,
                private_input: false,
                origin: (f64::from(icon.origin.x), f64::from(icon.origin.y)),
                layer: Layer::DragIcon,
                above_shell: !shell_above_clients,
                transform: PlacementTransform::IDENTITY,
                deform: None,
                effect: None,
                clip: None,
                morph_clip: None,
                chrome: None,
            },
            lookup,
            &mut out,
        )?;
    }
    if !out.placements.is_empty()
        && seeddesk_core::renderer_protocol::frame_surfaces_wire_upper_bound(
            &out.placements,
            &out.deform_lattices,
        ) > lookup.max_frame_surfaces_payload_bytes
    {
        let probe = seeddesk_core::renderer_protocol::RendererMessage::SetFrameSurfaces {
            output_id: u32::MAX,
            plane: seeddesk_core::renderer_protocol::ScenePlaneKind::Normal,
            shell_above_clients,
            surfaces: std::mem::take(&mut out.placements),
            deform_lattices: std::mem::take(&mut out.deform_lattices),
        };
        let fits = seeddesk_core::renderer_protocol::renderer_message_fits_limit(
            &probe,
            lookup.max_frame_surfaces_payload_bytes,
        )
        .unwrap_or(false);
        let seeddesk_core::renderer_protocol::RendererMessage::SetFrameSurfaces {
            surfaces,
            deform_lattices,
            ..
        } = probe
        else {
            unreachable!();
        };
        out.placements = surfaces;
        out.deform_lattices = deform_lattices;
        if !fits {
            let reason = if !out.deform_lattices.is_empty() {
                BrokerFrameReason::WindowDeform
            } else if out.placements.iter().any(|p| p.effect.is_some()) {
                BrokerFrameReason::WindowEffect
            } else {
                BrokerFrameReason::TooManySurfaces
            };
            return Err(Inexpressible {
                reason,
                surface: None,
            });
        }
    }
    Ok(out)
}

struct DaemonCursorDecision {
    plane: smithay::reexports::drm::control::plane::Handle,
    /// `None` hides the plane: no pointer stands on this display.
    shown: Option<DaemonCursorShown>,
    /// The client cursor surface the plane carries, for its feedback.
    client_surface: Option<WlSurface>,
    /// The client cursor key and location when the picture was withheld and
    /// SeedDesk's arrow was drawn instead, so a new commit or motion still
    /// flips the display.
    withheld: Option<(CursorPlaneContent, (i32, i32))>,
}

struct DaemonCursorShown {
    framebuffer: smithay::reexports::drm::control::framebuffer::Handle,
    location: SmithayPoint<i32, Physical>,
    size: (u32, u32),
}

/// Converts broker-simulated particles into logical-pixel `FrameParticle` records for the subset
/// whose sprite or halo intersects `display`.
fn particles_for_output(
    particles: &[crate::desktop_protocol::Particle],
    display: Rect,
) -> Vec<seeddesk_core::renderer_protocol::FrameParticle> {
    let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
    let (min_x, min_y) = (f64::from(display.x), f64::from(display.y));
    let (max_x, max_y) = (f64::from(display.right()), f64::from(display.bottom()));
    let mut out = Vec::new();
    for particle in particles {
        if particle.rgba[3] <= 0.0 {
            continue;
        }
        let centre = [particle.centre[0] / unit, particle.centre[1] / unit];
        // Two logical pixels of margin covers the 1-device-pixel AA apron down to 50% scale.
        let reach = particle.reach().map(|r| r / unit + 2.0);
        if centre[0] + reach[0] <= min_x
            || centre[0] - reach[0] >= max_x
            || centre[1] + reach[1] <= min_y
            || centre[1] - reach[1] >= max_y
        {
            continue;
        }
        let extent = [
            (particle.length / (2.0 * unit)) as f32,
            (particle.size / (2.0 * unit)) as f32,
        ];
        if !(extent[0] > 0.0 && extent[1] > 0.0) {
            continue;
        }
        let fp = seeddesk_core::renderer_protocol::FrameParticle {
            layer: particle.layer.into(),
            sprite: particle.sprite.number() as u8,
            custom_sprite_id: particle.custom_sprite.unwrap_or(0),
            centre: [centre[0] as f32, centre[1] as f32],
            axis: [particle.axis[0] as f32, particle.axis[1] as f32],
            extent,
            flip: particle.flip as f32,
            colour: particle.rgba.map(|v| (v as f32).clamp(0.0, 1.0)),
            glow: (particle.glow as f32).max(0.0),
            variant: (particle.variant as f32).clamp(0.0, 1.0),
        };
        if fp.validate().is_ok() {
            out.push(fp);
            if out.len() == seeddesk_core::renderer_protocol::MAX_FRAME_PARTICLES {
                break;
            }
        }
    }
    out
}

/// Collects deduplicated custom sprite handles from `scene` referenced by `particles` (O(1) `Arc`
/// clones; `RenderDaemonHost` copies raw bytes into `SDP2` only when absent or changed on the
/// active daemon session).
fn custom_sprites_for_frame(
    particles: &[seeddesk_core::renderer_protocol::FrameParticle],
    scene: &crate::desktop_protocol::GpuScene,
) -> Vec<crate::desktop_protocol::CustomParticleSprite> {
    let mut needed = std::collections::BTreeSet::new();
    for p in particles {
        if p.custom_sprite_id != 0 {
            needed.insert(p.custom_sprite_id);
        }
    }
    if needed.is_empty() {
        return Vec::new();
    }
    scene
        .custom_particle_sprites
        .iter()
        .filter(|sprite| needed.contains(&sprite.id))
        .cloned()
        .collect()
}

/// Checks features only the broker renderer can draw on this output: particles when the active
/// daemon cannot render them (older minor or protected pointer particles under an external
/// repository theme), and shell art moving apart from its retained-scene position on this output,
/// other than the chrome of a window that `carries_chrome` of its own.
#[allow(clippy::too_many_arguments)]
pub(in crate::compositor) fn drawn_only_by_broker(
    output_pointer_particles: &[seeddesk_core::renderer_protocol::FrameParticle],
    output_scene_particles: &[seeddesk_core::renderer_protocol::FrameParticle],
    daemon_draws_particles: bool,
    scene: &crate::desktop_protocol::GpuScene,
    tracks: &crate::compositor::presentation_tracks::PresentationTracks,
    at: std::time::Instant,
    view: Option<(&[crate::desktop_protocol::SolidSceneElement], Rect)>,
    carries_chrome: &dyn Fn(u64, bool) -> bool,
) -> Option<BrokerFrameReason> {
    if !daemon_draws_particles && !output_pointer_particles.is_empty() {
        Some(BrokerFrameReason::PointerEffects)
    } else if !daemon_draws_particles && !output_scene_particles.is_empty() {
        Some(BrokerFrameReason::SceneParticles)
    } else if tracks.shell_art_presented(scene, at, view, carries_chrome) {
        Some(BrokerFrameReason::ShellArtPresented)
    } else {
        None
    }
}

/// Why `window`, shown on `output`, is drawn by the broker alone when no
/// daemon surface-effect routing applies.
#[cfg(test)]
pub(in crate::compositor) fn window_drawn_only_by_broker(
    window: &WindowSnapshot,
    output: Rect,
) -> Option<BrokerFrameReason> {
    window_drawn_only_by_broker_for_daemon(window, output, false, false)
}

/// Why `window`, shown on `output`, must fall back to the broker instead of
/// being composed directly by the render daemon.
pub(in crate::compositor) fn window_drawn_only_by_broker_for_daemon(
    window: &WindowSnapshot,
    output: Rect,
    supports_surface_effects: bool,
    supports_combined_surface_effects: bool,
) -> Option<BrokerFrameReason> {
    let shown = window
        .visual
        .as_ref()
        .is_some_and(|visual| !visual.is_identity())
        || rectangles_intersect(window.outer_rectangle, output)
        || window
            .popups
            .iter()
            .any(|popup| rectangles_intersect(popup.rectangle, output));
    if !shown {
        return None;
    }
    if window.fitted.is_some() {
        return Some(BrokerFrameReason::WindowFitted);
    }
    // A bend that keeps input may reach only another display, which the frame's plan decides.
    if window
        .visual
        .as_ref()
        .is_some_and(|visual| visual.takes_input())
    {
        return None;
    }
    placement_transform(
        window.visual.as_ref(),
        supports_surface_effects,
        supports_combined_surface_effects,
    )
    .err()
}

/// What a frame the daemon draws is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) enum DaemonFrameScope {
    Whole {
        /// The display shows the daemon's last frame, so an unchanged one
        /// shows its slot again.
        reshows_displayed: bool,
        /// When the frame reaches the display, which is what its windows stand for.
        presented_at: std::time::Instant,
    },
    /// The desktop's background alone, behind a frame the broker draws.
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DaemonPresentation {
    Scanout,
    /// The broker copies the daemon's `MemfdShm` slot into a texture and
    /// draws that as its frame (`rendering::daemon_upload`).
    Upload,
}

/// Why `surface` cannot show the daemon's upright picture as it stands: the
/// broker turns it, or fits its source's to this display.
pub(in crate::compositor) fn refitted_reason(
    surface: &SurfaceRuntime,
) -> Option<BrokerFrameReason> {
    if surface.mirror_of.is_some() {
        Some(BrokerFrameReason::Mirrored)
    } else if surface.orientation != DisplayOrientation::Landscape {
        Some(BrokerFrameReason::Rotated)
    } else {
        None
    }
}

/// What the render daemon draws into for `surface`: the upright grid the
/// broker composes on, a mirror's being its source's, paced by the display's
/// own refresh.
pub(in crate::compositor) fn daemon_output_shape(
    surface: &SurfaceRuntime,
) -> rendering::daemon_host::OutputShape {
    let grid = surface.grid();
    rendering::daemon_host::OutputShape {
        width: grid.device_width.max(1) as u32,
        height: grid.device_height.max(1) as u32,
        refresh_mhz: refresh_millihertz(surface.mode),
        scale_percent: grid.scale_percent.clamp(1, u32::from(u16::MAX)) as u16,
        scans_out: refitted_reason(surface).is_none(),
    }
}

/// How `daemon` is to compose and colour `surface`'s frames.
///
/// One whose device failed the check of linear FP16 blending composes in
/// encoded sRGB, the encoding a background's slot holds either way. A daemon
/// still starting is taken for one that passes.
pub(in crate::compositor) fn daemon_output_color(
    surface: &SurfaceRuntime,
    daemon: &rendering::daemon_host::RenderDaemonHost,
) -> rendering::daemon_host::OutputColorState {
    let linear_mode = (rendering::managed::active() || surface.output_color.prepared.is_some())
        && daemon
            .active_capabilities()
            .is_none_or(|caps| caps.fp16_linear_verified);
    output_color_state_from_declaration(surface.output_color.declaration.as_ref(), linear_mode)
}

/// The transport of the swapchain `surface` needs from `daemon`, or `None`
/// while the one it has still serves.
///
/// A picture the broker could not sample is copied through shared memory
/// instead, except on a display that scans its swapchain out, whose whole
/// frames need the DMA-BUFs.
pub(in crate::compositor) fn needed_swapchain(
    surface: &SurfaceRuntime,
    daemon: &rendering::daemon_host::RenderDaemonHost,
    output_id: u32,
) -> Option<seeddesk_core::renderer_protocol::TransportKind> {
    use seeddesk_core::renderer_protocol::TransportKind;
    let shape = daemon_output_shape(surface);
    let copies = !shape.scans_out
        && surface.daemon_background.refuses(daemon, output_id)
        && daemon
            .output_swapchain(output_id)
            .is_some_and(|backing| backing.transport_kind() == TransportKind::DmaBufSyncFile);
    if copies {
        return Some(TransportKind::MemfdShm);
    }
    (!daemon.output_matches(output_id, &shape)).then(|| {
        daemon
            .active_capabilities()
            .map_or(TransportKind::MemfdShm, |caps| caps.transport)
    })
}

/// Whether `daemon` can draw the background behind the broker's frames on
/// `surface`. One it drew that the broker could not show ends that until the
/// swapchain is another.
pub(in crate::compositor) fn daemon_offers_background(
    surface: &SurfaceRuntime,
    daemon: &rendering::daemon_host::RenderDaemonHost,
    output_id: u32,
) -> bool {
    daemon.is_running()
        && daemon.supports_background_only()
        && (!surface.daemon_background.refuses(daemon, output_id)
            || needed_swapchain(surface, daemon, output_id).is_some())
}

impl Runtime {
    fn pointer_particles_on(
        &self,
        node: DrmNode,
        crtc: crtc::Handle,
        at: std::time::Instant,
    ) -> Vec<crate::desktop_protocol::Particle> {
        let Some(display) = self
            .surface(OutputKey::Kms(node, crtc))
            .map(|surface| surface.rectangle)
        else {
            return Vec::new();
        };
        super::cursor_fun::particles_on(
            &self.wayland,
            self.effects_disabled,
            self.model.pointer(),
            display,
            at,
        )
    }

    /// How `(node, crtc)` may show the render daemon's frame this refresh, or
    /// why it may not: every invariant the daemon's composition does not
    /// reproduce holds, so what it draws is the picture the broker's own
    /// renderer would draw. A DMA-BUF swapchain with KMS framebuffers is
    /// scanned out ([`DaemonPresentation::Scanout`]); a `MemfdShm` one, which
    /// no display can scan out, is copied into a texture the broker draws
    /// ([`DaemonPresentation::Upload`]).
    #[allow(clippy::too_many_arguments)]
    fn daemon_presentation(
        &self,
        node: DrmNode,
        crtc: crtc::Handle,
        windows: &[WindowSnapshot],
        held_desktop: bool,
        broker_notice: bool,
    ) -> std::result::Result<DaemonPresentation, BrokerDraw> {
        if !render_daemon_kms_scanout_wired() {
            return Err(BrokerFrameReason::NotScannedOut.into());
        }
        if held_desktop {
            return Err(BrokerFrameReason::HeldDesktop.into());
        }
        if broker_notice {
            return Err(BrokerFrameReason::BrokerNotice.into());
        }
        if self
            .wayland
            .desktop_appearance
            .gpu_scene
            .retained_scene
            .is_none()
        {
            return Err(BrokerFrameReason::NoScene.into());
        }
        if self.wayland.desktop_appearance.zoom_percent.unwrap_or(100) > 100 {
            return Err(BrokerFrameReason::Magnified.into());
        }
        if legacy_theme_requires_broker(&self.wayland.desktop_appearance, self.effects_disabled) {
            return Err(BrokerFrameReason::Theme.into());
        }
        self.display_presentation(node, crtc, windows)
    }

    /// [`Self::daemon_presentation`] as far as the display, its daemon and
    /// `windows` decide it.
    fn display_presentation(
        &self,
        node: DrmNode,
        crtc: crtc::Handle,
        windows: &[WindowSnapshot],
    ) -> std::result::Result<DaemonPresentation, BrokerDraw> {
        let device = self
            .devices
            .get(&node)
            .ok_or(BrokerFrameReason::DisplayGone)?;
        let surface = device
            .surfaces
            .get(&crtc)
            .ok_or(BrokerFrameReason::DisplayGone)?;
        if !matches!(surface.backing, OutputBacking::Kms { .. }) {
            return Err(BrokerFrameReason::NotScannedOut.into());
        }
        if let Some(reason) = refitted_reason(surface) {
            return Err(reason.into());
        }
        let daemon = device
            .render_daemon()
            .ok_or(BrokerFrameReason::DaemonUnavailable)?;
        if !daemon.is_running() {
            return Err(BrokerFrameReason::DaemonStarting.into());
        }
        if rendering::managed::active()
            && !daemon
                .active_capabilities()
                .is_some_and(|caps| caps.fp16_linear_verified)
        {
            return Err(BrokerFrameReason::ColorManaged.into());
        }
        let output_id = u32::from(crtc);
        // The placements carry opacity, a window's scale and move, and the
        // bends and theme shaders this daemon draws; an effect that is only a
        // program and a fitted picture are drawn only by the broker.
        let output = surface.rectangle;
        let supports_surface_effects = daemon.supports_surface_effects();
        let supports_combined_surface_effects = daemon.supports_combined_surface_effects();
        for window in windows {
            let Some(reason) = window_drawn_only_by_broker_for_daemon(
                window,
                output,
                supports_surface_effects,
                supports_combined_surface_effects,
            ) else {
                continue;
            };
            return Err(BrokerDraw::about(
                reason,
                &self.wayland,
                &window.surface,
                None,
            ));
        }
        let transport = daemon
            .active_capabilities()
            .ok_or(BrokerFrameReason::DaemonStarting)?
            .transport;
        // A swapchain not yet allocated, or left from before the display was
        // turned or stopped mirroring, is allocated in the daemon's transport
        // by the submission that follows.
        let swapchain = daemon
            .output_swapchain(output_id)
            .filter(|_| daemon.output_matches(output_id, &daemon_output_shape(surface)));
        let swapchain_transport = swapchain.map_or(
            transport,
            rendering::daemon_host::SwapchainBacking::transport_kind,
        );
        if swapchain_transport == seeddesk_core::renderer_protocol::TransportKind::MemfdShm {
            // MemfdShm has no KMS fence and blocks the loop until CPU/readback draw finishes, so
            // auto keeps the broker drawing; color-managed frames also stay on the broker since the
            // copy is encoded sRGB.
            return rendering::daemon_upload::shows_memfd_frames(
                self.render_mode.mode(),
                rendering::managed::active(),
            )
            .then_some(DaemonPresentation::Upload)
            .ok_or_else(|| BrokerFrameReason::UploadNotShown.into());
        }
        if surface.cursor_planes == 0 {
            return Err(BrokerFrameReason::NoCursorPlane.into());
        }
        // A legacy (non-atomic) device cannot put the daemon's frame and the
        // hardware cursor on glass in one commit, so the pointer would vanish.
        let legacy = match &surface.backing {
            OutputBacking::Kms { managed, .. } => {
                managed.with_compositor(|compositor| compositor.surface().is_legacy())
            }
            #[cfg(test)]
            OutputBacking::Virtual => false,
        };
        // Only a commit carrying the daemon's render-done fence as its
        // `IN_FENCE_FD` keeps a frame off glass until it is drawn; without
        // one the broker would have to wait for the fence on its own thread.
        if !daemon_frames_wait_on_glass(legacy, device.syncobj_supported) {
            return Err(BrokerFrameReason::NoFence.into());
        }
        if swapchain.is_some() && !daemon.output_uses_dmabuf_framebuffers(output_id) {
            return Err(BrokerFrameReason::SwapchainWithoutFramebuffers.into());
        }
        let generation = daemon.swapchain_generation(output_id);
        if surface.daemon_scanout().is_some_and(|state| {
            state.failed_generation.is_some() && state.failed_generation == generation
        }) {
            return Err(BrokerFrameReason::SwapchainRefused.into());
        }
        Ok(DaemonPresentation::Scanout)
    }

    /// Prepares the hardware cursor plane for a daemon-scanned frame, or says
    /// why the pointer cannot be carried on it — no plane, a managed
    /// color pipeline, an arrow larger than the plane, or a client cursor that
    /// is not a plain SHM image of the plane's size — so the frame falls to the
    /// broker's renderer and the pointer never disappears.
    fn prepare_daemon_cursor_plane(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        pointer: crate::model::Point,
        client_cursor_surface: Option<&ClientCursorSurfaceSnapshot>,
    ) -> std::result::Result<DaemonCursorDecision, BrokerDraw> {
        if rendering::managed::active() {
            return Err(BrokerFrameReason::ColorManaged.into());
        }
        let client_surface_id =
            client_cursor_surface.map(|cursor| self.wayland.renderer_surface_id(&cursor.surface));
        let effect = self.wayland.desktop_appearance.gpu_scene.effect.as_ref();
        let effect_active = !self.effects_disabled
            && self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive;
        let cursor_draw = |wayland: &WaylandState, reason| {
            BrokerDraw::from(reason).with_surface(
                client_cursor_surface
                    .map(|cursor| SurfaceFacts::of(wayland, &cursor.surface, None)),
            )
        };
        let device = self
            .devices
            .get_mut(&node)
            .ok_or(BrokerFrameReason::DisplayGone)?;
        let cursor_size = device.manager.device().cursor_size();
        let drm_fd = device.manager.device().device_fd().clone();
        let surface = device
            .surfaces
            .get_mut(&crtc)
            .ok_or(BrokerFrameReason::DisplayGone)?;
        if surface.cursor_planes == 0 {
            return Err(BrokerFrameReason::NoCursorPlane.into());
        }
        // Recoloring screen effects stay on the daemon with the cursor plane above them, but
        // geometry-bending effects fall back to the broker so the cursor warps with the pixels
        // underneath.
        if effect_active
            && surface.effect_watchdog.enabled(effect)
            && effect.is_some_and(effect_bends_cursor_geometry)
        {
            return Err(BrokerFrameReason::CursorBent.into());
        }
        let plane = surface
            .managed()
            .with_compositor(|compositor| {
                compositor
                    .surface()
                    .planes()
                    .cursor
                    .first()
                    .map(|plane| plane.handle)
            })
            .ok_or(BrokerFrameReason::NoCursorPlane)?;
        let grid = surface.grid();
        let scale = f64::from(grid.scale_percent) / 100.0;
        // What the cursor plane already holds: a pointer that did not change
        // costs no pixel copy. Buffers of another plane or size are new.
        let held = surface
            .daemon_scanout()
            .and_then(|state| state.cursor.as_ref())
            .filter(|cursor| {
                cursor.plane == plane
                    && cursor.width == cursor_size.w
                    && cursor.height == cursor_size.h
            })
            .and_then(DaemonCursorPlane::current_content);
        // A client cursor overhanging this display from a neighbouring one is
        // drawn here too, on this display's cursor plane.
        let client_cursor = client_cursor_surface.filter(|cursor| {
            cursor.surface.is_alive() && rectangles_intersect(cursor.rectangle, grid.rectangle)
        });
        // The plane carries one image, the program's own pointer; the
        // companion keeping it company is drawn by the broker's frame, which
        // draws both.
        if client_cursor.is_some()
            && !self
                .wayland
                .display_cursor(pointer, grid)
                .companion
                .is_empty()
        {
            return Err(BrokerFrameReason::PointerEffects.into());
        }
        let mut client_surface = None;
        let mut withheld = None;
        let mut draw_client = None;
        if let Some(cursor) = client_cursor {
            // A client cursor is drawn unconverted, so an output color
            // transform it would need is the broker renderer's work. Run every
            // check even when withheld so a picture the plane could not carry
            // still falls back to the broker's renderer.
            if surface.output_color.prepared.is_some() {
                return Err(cursor_draw(&self.wayland, BrokerFrameReason::CursorColor));
            }
            let tree = surface_tree_back_to_front(&cursor.surface);
            if tree.len() != 1 {
                return Err(cursor_draw(
                    &self.wayland,
                    BrokerFrameReason::CursorSubsurfaces,
                ));
            }
            let surface_id = client_surface_id.unwrap_or(0);
            // What the cursor covers on this display: an X server's image
            // is as dense as its whole-number scale, not as this display.
            let shown = (
                (f64::from(cursor.rectangle.width) * scale).round() as u32,
                (f64::from(cursor.rectangle.height) * scale).round() as u32,
            );
            let (commit, image) = client_cursor_shm_image(&cursor.surface, |commit| {
                cursor.withheld
                    || held
                        == Some(CursorPlaneContent::Client {
                            surface: surface_id,
                            commit,
                            shown,
                        })
            })
            .ok_or_else(|| cursor_draw(&self.wayland, BrokerFrameReason::CursorBuffer))?;
            let (width, height, pixels) = plane_cursor_image(image, shown);
            if width == 0 || height == 0 || width > cursor_size.w || height > cursor_size.h {
                return Err(cursor_draw(&self.wayland, BrokerFrameReason::CursorSize));
            }
            let location = SmithayPoint::<i32, Physical>::from((
                (f64::from(cursor.origin.x - grid.rectangle.x) * scale).round() as i32,
                (f64::from(cursor.origin.y - grid.rectangle.y) * scale).round() as i32,
            ));
            let content = CursorPlaneContent::Client {
                surface: surface_id,
                commit,
                shown,
            };
            client_surface = Some(cursor.surface.clone());
            if cursor.withheld {
                withheld = Some((content, (location.x, location.y)));
            } else {
                draw_client = Some((content, location, width, height, pixels));
            }
        }
        let (content, location, width, height, pixels) = if let Some(client) = draw_client {
            client
        } else {
            // The pointer, or on a display the companion strayed onto, the
            // companion alone, hung from a point of this display.
            let displayed = self.wayland.display_cursor(pointer, grid);
            let pointer = displayed.at;
            let cursor_spans = super::cursor_swing::shown(
                &self.wayland.desktop_appearance.cursor,
                displayed.live.as_ref(),
            );
            if cursor_spans.is_empty() || !grid.rectangle.contains(pointer) {
                return Ok(DaemonCursorDecision {
                    plane,
                    shown: None,
                    client_surface,
                    withheld,
                });
            }
            let color = surface
                .output_color
                .declaration
                .as_ref()
                .and_then(|decl| {
                    rendering::cursor_lut::OutputCursorColor::from_output_color_declaration(
                        decl,
                        seeddesk_core::color::AlphaMode::Premultiplied,
                    )
                    .ok()
                })
                .unwrap_or_else(|| rendering::cursor_lut::OutputCursorColor {
                    alpha_mode: seeddesk_core::color::AlphaMode::Premultiplied,
                    ..rendering::cursor_lut::OutputCursorColor::identity()
                });
            let cursor_lut = match &mut surface.backing {
                OutputBacking::Kms { cursor_lut, .. } => cursor_lut,
                #[cfg(test)]
                OutputBacking::Virtual => return Err(BrokerFrameReason::NotScannedOut.into()),
            };
            if !surface.cursor_plane.refresh_with_lut(
                &mut device.renderer,
                grid,
                cursor_spans,
                pointer,
                cursor_lut,
                &color,
            ) {
                return Err(BrokerFrameReason::CursorArrow.into());
            }
            let element = surface
                .cursor_plane
                .element(pointer, grid)
                .ok_or(BrokerFrameReason::CursorArrow)?;
            let (geometry, pixels) = element.plane_pixels();
            let width =
                u32::try_from(geometry.size.w).map_err(|_| BrokerFrameReason::CursorArrow)?;
            let height =
                u32::try_from(geometry.size.h).map_err(|_| BrokerFrameReason::CursorArrow)?;
            let content = CursorPlaneContent::Declared(
                smithay::backend::renderer::element::Element::current_commit(&element),
            );
            // The plane already holds this arrow; `show` reads no pixels.
            let pixels = if held == Some(content) {
                Vec::new()
            } else {
                pixels.to_vec()
            };
            (content, geometry.loc, width, height, pixels)
        };
        let state = surface
            .daemon_scanout_mut()
            .ok_or(BrokerFrameReason::NotScannedOut)?;
        if state.cursor.as_ref().is_none_or(|cursor| {
            cursor.plane != plane || cursor.width != cursor_size.w || cursor.height != cursor_size.h
        }) {
            match DaemonCursorPlane::new(&drm_fd, plane, cursor_size.w, cursor_size.h) {
                Ok(cursor) => state.cursor = Some(cursor),
                Err(error) => {
                    warn!(
                        event = "render_daemon_cursor_plane_unavailable",
                        error = %format_args!("{error:#}"),
                        "the hardware cursor plane has no buffers; the broker draws this display"
                    );
                    return Err(BrokerFrameReason::CursorPlane.into());
                }
            }
        }
        let framebuffer = state
            .cursor
            .as_mut()
            .ok_or(BrokerFrameReason::CursorPlane)?
            .show(content, width, height, &pixels)
            .map_err(|_| BrokerFrameReason::CursorPlane)?;
        Ok(DaemonCursorDecision {
            plane,
            shown: Some(DaemonCursorShown {
                framebuffer,
                location,
                size: (cursor_size.w, cursor_size.h),
            }),
            client_surface,
            withheld,
        })
    }

    /// Hands a display that was scanning out the daemon's frames back to the
    /// broker's renderer: Smithay's compositor re-reads the CRTC and repaints
    /// a whole frame into fresh buffers, which also clears the cursor plane it
    /// never knew was in use, and the daemon forgets the frame it queued. The
    /// framebuffer still on screen stays pinned until the broker's frame
    /// replaces it (see the vblank handler).
    fn leave_daemon_scanout(&mut self, node: DrmNode, crtc: crtc::Handle) {
        let Some(surface) = self
            .devices
            .get_mut(&node)
            .and_then(|device| device.surfaces.get_mut(&crtc))
        else {
            return;
        };
        let Some(state) = surface.daemon_scanout_mut() else {
            return;
        };
        state.stale_pins = false;
        if !std::mem::take(&mut state.active) {
            return;
        }
        state.cursor_claim = None;
        surface.managed().with_compositor(|compositor| {
            compositor.reset_buffers();
            if let Err(error) = compositor.reset_state() {
                warn!(event = "render_daemon_scanout_reset_failed", %error);
            }
        });
        if let Some(daemon) = self.render_daemon_mut(node) {
            daemon.begin_leaving_scanout(u32::from(crtc));
        }
    }

    /// Asks the render daemon for the background behind a frame the broker
    /// draws for `reason`, where the theme's bundle draws there and the
    /// daemon is at hand (`rendering::daemon_background`). How the display
    /// itself is driven never matters: the broker samples or copies the
    /// picture, then turns, fits and colours it with the rest of its frame.
    fn daemon_background_frame(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        windows: &[WindowSnapshot],
        reason: BrokerFrameReason,
    ) -> Option<rendering::daemon_background::BackgroundFrame> {
        let key = OutputKey::Kms(node, crtc);
        let output_id = u32::from(crtc);
        let wanted = self.wants_daemon_background(reason);
        // A display the broker draws for a reason of its own, such as a
        // swapchain the display refused, never asks the daemon for its whole
        // frame, so nothing else would start a daemon that went away. Until
        // the new one is warm the broker draws its own background.
        if wanted {
            self.ensure_device_render_daemon(node);
        }
        let asks = wanted
            && self.devices.get(&node).is_some_and(|device| {
                device
                    .render_daemon()
                    .zip(device.surfaces.get(&crtc))
                    .is_some_and(|(daemon, surface)| {
                        daemon_offers_background(surface, daemon, output_id)
                    })
            })
            && self.sync_render_daemon_theme_bundle(node)
            && self
                .devices
                .get(&node)
                .and_then(|device| device.theme_bundle.as_ref())
                .is_some_and(ResolvedThemeBundle::draws);
        let surface = self.surface_mut(key)?;
        if !asks {
            surface.daemon_background.forget();
            return None;
        }
        surface.daemon_background.ask();
        let grid = surface.grid();
        let size = (grid.device_width as u32, grid.device_height as u32);
        match self.submit_retained_scene_frame(
            node,
            crtc,
            windows,
            &[],
            None,
            &[],
            DaemonFrameScope::Background,
        ) {
            Ok(Ok((outcome, _))) => {
                rendering::daemon_background::BackgroundFrame::of(outcome, size)
            }
            Ok(Err(draw)) => {
                debug!(
                    event = "render_daemon_background_absent",
                    output_id,
                    reason = draw.reason.key()
                );
                None
            }
            Err(error) => {
                warn!(
                    event = "render_daemon_background_error",
                    ?node,
                    ?crtc,
                    error = %format_args!("{error:#}"),
                    "the render daemon drew no background; the broker draws its own behind this frame"
                );
                None
            }
        }
    }

    /// Whether a frame the broker draws for `reason` wants the daemon's
    /// background behind it, whether or not a daemon is at hand to draw one.
    /// High contrast, a locked session and screen effects turned off leave
    /// the theme's bundle out of the scene, so the daemon has nothing to put
    /// there that the broker's own background does not.
    pub(in crate::compositor) fn wants_daemon_background(&self, reason: BrokerFrameReason) -> bool {
        let appearance = &self.wayland.desktop_appearance;
        let bundle_left_out = self.effects_disabled
            || appearance.lock_screen
            || self.wayland.desktop_power.lock_required
            || appearance
                .gpu_scene
                .theme_hint
                .as_ref()
                .is_some_and(|hint| hint.high_contrast);
        !bundle_left_out
            && daemon_background_allowed_for_reason(
                reason,
                &self.wayland.desktop_appearance,
                self.effects_disabled,
            )
            && !self.holds_desktop()
            && self
                .wayland
                .desktop_appearance
                .gpu_scene
                .retained_scene
                .is_some()
    }

    fn note_drawer(&mut self, node: DrmNode, crtc: crtc::Handle, drawer: Drawer) {
        let Some(surface) = self.surface_mut(OutputKey::Kms(node, crtc)) else {
            return;
        };
        let Some(state) = surface.daemon_scanout_mut() else {
            return;
        };
        if let Some(change) = state.drawer.note(drawer, crate::clock::behaviour()) {
            log_drawer_change(node, crtc, &surface.output.name(), &change);
        }
    }

    /// Forgets every display's KMS scanout proofs, for a session that came
    /// back: what the hardware accepted before the VT switch is no longer
    /// known.
    fn forget_daemon_scanout_proofs(&mut self) {
        for device in self.devices.values_mut() {
            for surface in device.surfaces.values_mut() {
                if let Some(state) = surface.daemon_scanout_mut() {
                    state.forget_scanout_proofs();
                }
            }
        }
    }

    /// Composes a frame on the render daemon and uploads its MemfdShm slot into a display texture
    /// (copying only damaged rows after a run's first frame).
    #[allow(clippy::too_many_arguments)]
    fn try_daemon_upload(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        windows: &[WindowSnapshot],
        inlays: &[InlaySnapshot],
        client_dnd_icon: Option<&ClientDndIconSnapshot>,
        frame_particles: &[seeddesk_core::renderer_protocol::FrameParticle],
        presented_at: std::time::Instant,
    ) -> Result<std::result::Result<rendering::daemon_upload::DaemonFrameElement, BrokerDraw>> {
        let (outcome, _placed_surfaces) = match self.submit_retained_scene_frame(
            node,
            crtc,
            windows,
            inlays,
            client_dnd_icon,
            frame_particles,
            DaemonFrameScope::Whole {
                reshows_displayed: false,
                presented_at,
            },
        )? {
            Ok(submitted) => submitted,
            Err(draw) => return Ok(Err(draw)),
        };
        let rendering::daemon_host::FrameOutcome::Presented {
            swapchain_slot,
            status,
            damage,
            reused_idle_frame,
            ..
        } = outcome
        else {
            return Ok(Err(BrokerFrameReason::DaemonFailed.into()));
        };
        if let Some(reason) = undrawn_frame(status) {
            return Ok(Err(reason.into()));
        }
        let output_id = u32::from(crtc);
        let Some(device) = self.devices.get_mut(&node) else {
            return Ok(Err(BrokerFrameReason::DisplayGone.into()));
        };
        let Some(daemon) = device.render_daemon.as_ref() else {
            return Ok(Err(BrokerFrameReason::DaemonUnavailable.into()));
        };
        // The plane this frame was drawn on: its damage counts from the
        // daemon's previous frame on the same plane, so a texture holding
        // another plane's frame is copied whole.
        let run = rendering::daemon_upload::FrameRun {
            swapchain: daemon.swapchain_generation(output_id),
            daemon: daemon.daemon_serial(),
            plane: daemon_plane(self.wayland.desktop_appearance.scene_plane),
        };
        let Some(slot) = daemon
            .output_swapchain(output_id)
            .and_then(|backing| backing.memfd_slot(swapchain_slot))
        else {
            return Ok(Err(BrokerFrameReason::UploadFailed.into()));
        };
        let Some(surface) = device.surfaces.get_mut(&crtc) else {
            return Ok(Err(BrokerFrameReason::DisplayGone.into()));
        };
        let uploaded = rendering::daemon_upload::upload_daemon_frame(
            &mut surface.daemon_upload,
            &mut device.renderer,
            &rendering::daemon_upload::SlotFrame {
                pixels: slot.memfd.as_slice(),
                width: slot.width,
                height: slot.height,
                stride: slot.stride,
                damage: &damage,
                unchanged: reused_idle_frame
                    || status == seeddesk_core::renderer_protocol::FrameStatus::ReusedIdle,
                run,
            },
        )?;
        debug!(
            event = "render_daemon_frame_uploaded",
            output_id,
            rows = uploaded.rows,
            whole = uploaded.whole,
        );
        Ok(surface
            .daemon_upload
            .as_ref()
            .map(rendering::daemon_upload::DaemonFrameTexture::element)
            .ok_or_else(|| BrokerFrameReason::UploadFailed.into()))
    }

    /// Composes `(node, crtc)`'s frame on the render daemon and queues its
    /// swapchain slot on the primary plane, with the pointer on the cursor
    /// plane, in one atomic commit. Answers `Ok(Ok(()))` when the frame was
    /// queued (or nothing changed) and the broker's renderer must draw
    /// nothing, and otherwise why it draws this frame.
    #[allow(clippy::too_many_arguments)]
    fn try_daemon_scanout(
        &mut self,
        node: DrmNode,
        crtc: crtc::Handle,
        started: std::time::Instant,
        windows: &[WindowSnapshot],
        inlays: &[InlaySnapshot],
        client_cursor_surface: Option<&ClientCursorSurfaceSnapshot>,
        client_dnd_icon: Option<&ClientDndIconSnapshot>,
        frame_particles: &[seeddesk_core::renderer_protocol::FrameParticle],
        presented_at: std::time::Instant,
    ) -> Result<std::result::Result<(), BrokerDraw>> {
        let recorder = performance::recorder();
        let output_id = u32::from(crtc);
        let pointer = self.model.pointer();
        let (was_active, stale_pins) = self
            .surface(OutputKey::Kms(node, crtc))
            .and_then(SurfaceRuntime::daemon_scanout)
            .map_or((false, false), |state| (state.active, state.stale_pins));
        let was_active = was_active && !stale_pins;
        let cursor =
            match self.prepare_daemon_cursor_plane(node, crtc, pointer, client_cursor_surface) {
                Ok(cursor) => cursor,
                Err(draw) => return Ok(Err(draw)),
            };
        if !was_active {
            // On resuming daemon scanout, clears all slot pins if stale from an abandoned commit or
            // VT release; after a broker frame, vblank already released displayed slots so only
            // unflipped pins are dropped.
            if let Some(daemon) = self.render_daemon_mut(node) {
                if stale_pins {
                    daemon.clear_scanout_slots(output_id);
                } else {
                    daemon.begin_leaving_scanout(output_id);
                }
            }
            if let Some(state) = self
                .surface_mut(OutputKey::Kms(node, crtc))
                .and_then(SurfaceRuntime::daemon_scanout_mut)
            {
                state.stale_pins = false;
            }
        }
        let mirror_sources = self
            .devices
            .values()
            .flat_map(|device| device.surfaces.values())
            .filter_map(|surface| surface.mirror_of.clone())
            .collect::<Vec<_>>();
        let (outcome, placed_surfaces) = match self.submit_retained_scene_frame(
            node,
            crtc,
            windows,
            inlays,
            client_dnd_icon,
            frame_particles,
            DaemonFrameScope::Whole {
                reshows_displayed: was_active,
                presented_at,
            },
        )? {
            Ok(submitted) => submitted,
            Err(draw) => return Ok(Err(draw)),
        };
        let rendering::daemon_host::FrameOutcome::Presented {
            swapchain_slot,
            status,
            damage,
            render_done_fence,
            reused_idle_frame,
            ..
        } = outcome
        else {
            return Ok(Err(BrokerFrameReason::DaemonFailed.into()));
        };
        if let Some(reason) = undrawn_frame(status) {
            return Ok(Err(reason.into()));
        }
        // An idle reply names the cached-frame slot so returning after a broker-drawn frame flips
        // back to zero-copy without re-rendering, or re-flips the currently displayed slot.
        let idle = reused_idle_frame
            || status == seeddesk_core::renderer_protocol::FrameStatus::ReusedIdle;
        let Some(device) = self.devices.get_mut(&node) else {
            return Ok(Err(BrokerFrameReason::DisplayGone.into()));
        };
        let Some(daemon) = device.render_daemon.as_ref() else {
            return Ok(Err(BrokerFrameReason::DaemonUnavailable.into()));
        };
        let generation = daemon.swapchain_generation(output_id);
        // When re-flipping the already-displayed slot on an idle frame, ignore the reply's
        // render_done_fence since that fence belongs to the reply's unused slot.
        let (swapchain_slot, render_done_fence) = slot_to_flip(
            daemon.displayed_slot(output_id),
            idle && was_active,
            swapchain_slot,
            render_done_fence,
        );
        let framebuffer = match daemon.swapchain_slot_framebuffer(output_id, swapchain_slot) {
            Ok(framebuffer) => framebuffer,
            Err(error) => {
                debug!(
                    event = "render_daemon_slot_framebuffer_unavailable",
                    output_id,
                    swapchain_slot,
                    error = %format_args!("{error:#}"),
                );
                return Ok(Err(BrokerFrameReason::SwapchainWithoutFramebuffers.into()));
            }
        };
        let syncobj_supported = device.syncobj_supported;
        let Some(surface) = device.surfaces.get_mut(&crtc) else {
            return Ok(Err(BrokerFrameReason::DisplayGone.into()));
        };
        // An idle frame still follows the display's adaptive-sync policy: a
        // window going fullscreen or leaving it changes nothing the daemon
        // draws.
        let presentation = if self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive {
            OutputPresentation::default()
        } else {
            self.wayland.output_presentation(surface.rectangle)
        };
        let independent = surface.mirror_of.is_none()
            && !mirror_sources
                .iter()
                .any(|source| *source == surface.output.name());
        update_adaptive_sync(surface, presentation.immersive, independent);
        if idle && was_active && damage.is_empty() {
            // Nothing the daemon draws changed and its last frame is on
            // screen. The cursor plane alone may still have moved, which a
            // flip of the displayed slot carries.
            let unchanged_cursor = surface.daemon_scanout().and_then(|state| state.last_cursor)
                == Some(cursor_signature(&cursor));
            if unchanged_cursor {
                // The broker's renderer drew none of this display's frames
                // since its last flip, so that flip charges no effect.
                surface.effect_watchdog.sampling = false;
                recorder.increment(Counter::FramesEmpty);
                surface.frame_rendered(false);
                // Nothing changed, so no flip is queued; deliver waiting frame
                // callbacks at the display's next refresh, when a flip would
                // have answered them.
                let mode_period = refresh_period(surface.mode);
                let now = crate::clock::behaviour();
                let due = surface.jit_vblank().map_or(mode_period, |jit| {
                    jit.idle_wake_after(now, mode_period, surface.adaptive_sync.active())
                });
                if let Some(generation) = surface.flip.claim_idle_frame_callbacks() {
                    self.arm_idle_frame_callbacks(node, crtc, generation, due);
                }
                return Ok(Ok(()));
            }
        }
        let (raw_w, raw_h) = surface.mode.size();
        let (width, height) = (i32::from(raw_w), i32::from(raw_h));
        let first_of_generation = surface
            .daemon_scanout()
            .is_none_or(|state| state.tested_generation != generation);
        let output_name = surface.output.name();
        let cursor_claim = surface
            .daemon_scanout_mut()
            .and_then(|state| state.cursor_claim.take());
        let committed = surface.managed().with_compositor(|compositor| {
            let drm_surface = compositor.surface();
            let supports_fencing =
                daemon_frames_wait_on_glass(drm_surface.is_legacy(), syncobj_supported);
            if render_done_fence.is_some() && !supports_fencing {
                // Eligibility keeps such a device on the broker's renderer: a
                // frame the daemon may still be drawing is never committed,
                // and the broker never waits for it on its own thread.
                return Err(DaemonFlipFailure::Refused(anyhow!(
                    "this display cannot hold a frame off glass until the render daemon finished drawing it"
                )));
            }
            // The cursor plane is only touched while this display holds it,
            // turning a hidden pointer's plane off included; one another
            // display claimed is left as that display set it.
            let cursor_claim = match (&cursor.shown, cursor_claim) {
                (_, Some(claim)) => Some(claim),
                (Some(_), None) => match drm_surface.claim_plane(cursor.plane) {
                    Some(claim) => Some(claim),
                    None => {
                        return Err(DaemonFlipFailure::Transient(anyhow!(
                            "the hardware cursor plane is claimed by another display"
                        )))
                    }
                },
                (None, None) => drm_surface.claim_plane(cursor.plane),
            };
            let primary = smithay::backend::drm::PlaneState {
                handle: drm_surface.plane(),
                config: Some(smithay::backend::drm::PlaneConfig {
                    src: SmithayRectangle::from_size((width, height).into()).to_f64(),
                    dst: SmithayRectangle::from_size((width, height).into()),
                    transform: smithay::utils::Transform::Normal,
                    alpha: 1.0,
                    damage_clips: None,
                    fb: framebuffer,
                    fence: render_done_fence
                        .as_ref()
                        .filter(|_| supports_fencing)
                        .map(AsFd::as_fd),
                }),
            };
            let cursor_state = smithay::backend::drm::PlaneState {
                handle: cursor.plane,
                config: cursor.shown.as_ref().map(|shown| {
                    let size = (shown.size.0 as i32, shown.size.1 as i32);
                    smithay::backend::drm::PlaneConfig {
                        src: SmithayRectangle::from_size(size.into()).to_f64(),
                        dst: SmithayRectangle::new(shown.location, size.into()),
                        transform: smithay::utils::Transform::Normal,
                        alpha: 1.0,
                        damage_clips: None,
                        fb: shown.framebuffer,
                        fence: None,
                    }
                }),
            };
            let mut planes = vec![primary];
            if cursor_claim.is_some() {
                planes.push(cursor_state);
            }
            if !was_active && !drm_surface.is_legacy() {
                // When taking over from the broker on atomic DRM, turn off claimable overlay planes
                // so stale broker-scanned client buffers do not stay frozen above the daemon frame
                // (preserving other displays' planes).
                planes.extend(
                    drm_surface
                        .planes()
                        .overlay
                        .iter()
                        .filter(|overlay| drm_surface.claim_plane(overlay.handle).is_some())
                        .map(|overlay| smithay::backend::drm::PlaneState {
                            handle: overlay.handle,
                            config: None,
                        }),
                );
            }
            // A pending modeset (a mode or refresh change) is tested as the
            // modeset the commit below performs.
            let modeset = drm_surface.commit_pending();
            if first_of_generation || modeset {
                if let Err(error) = drm_surface.test_state(planes.clone(), modeset) {
                    let failure = daemon_test_failure(&error);
                    return Err(cursor_plane_test_refusal(
                        failure,
                        cursor.shown.is_some(),
                        || {
                            let without_cursor = planes
                                .iter()
                                .cloned()
                                .map(|mut plane| {
                                    if plane.handle == cursor.plane {
                                        plane.config = None;
                                    }
                                    plane
                                })
                                .collect::<Vec<_>>();
                            drm_surface.test_state(without_cursor, modeset).is_ok()
                        },
                    ));
                }
            }
            if modeset {
                drm_surface.commit(planes, true)
            } else {
                drm_surface.page_flip(planes, true)
            }
            .map_err(|error| daemon_queue_failure(&error))?;
            Ok::<_, DaemonFlipFailure>(cursor_claim)
        });
        let cursor_claim = match committed {
            Ok(claim) => claim,
            Err(failure) => {
                let refused = matches!(failure, DaemonFlipFailure::Refused(_));
                if let Some(state) = surface.daemon_scanout_mut() {
                    latch_daemon_flip_failure(state, &failure, generation);
                }
                let error = failure.into_error();
                warn!(
                    event = "render_daemon_kms_flip_fallback",
                    output = %output_name,
                    output_id,
                    swapchain_slot,
                    first_of_generation,
                    refused,
                    error = %format_args!("{error:#}"),
                    "KMS did not take the render daemon's frame; the broker draws this frame, and every frame of this swapchain when KMS refused it"
                );
                return Ok(Err(if refused {
                    BrokerFrameReason::FlipRefused
                } else {
                    BrokerFrameReason::FlipBusy
                }
                .into()));
            }
        };
        // The frame is queued: nothing below may fall back to a second render.
        let mut states = smithay::backend::renderer::element::RenderElementStates {
            states: std::collections::HashMap::new(),
        };
        for placed in &placed_surfaces {
            states.states.insert(
                smithay::backend::renderer::element::Id::from_wayland_resource(placed),
                smithay::backend::renderer::element::RenderElementState {
                    visible_area: 1,
                    presentation_state:
                        smithay::backend::renderer::element::RenderElementPresentationState::Rendering {
                            reason: None,
                        },
                },
            );
        }
        if let Some(client) = &cursor.client_surface {
            states.states.insert(
                smithay::backend::renderer::element::Id::from_wayland_resource(client),
                smithay::backend::renderer::element::RenderElementState {
                    visible_area: 1,
                    presentation_state:
                        smithay::backend::renderer::element::RenderElementPresentationState::Rendering {
                            reason: None,
                        },
                },
            );
        }
        let lock_screen = self.wayland.desktop_appearance.lock_screen;
        let state_revision = self.wayland.state_revision;
        let scene_revision = self.wayland.desktop_scene_revision;
        let dispatched_pointer = self.wayland.pointer_positions.input;
        let generation_motion_pending = self.desktop_motion_owed;
        let consumed_input = self.input_consumption.watermark();
        let Some(device) = self.devices.get_mut(&node) else {
            return Ok(Ok(()));
        };
        if let Some(daemon) = device.render_daemon.as_mut() {
            daemon.mark_slot_queued(output_id, swapchain_slot);
        }
        let source_domain = device.raster_textures.managed.domain();
        let Some(surface) = device.surfaces.get_mut(&crtc) else {
            return Ok(Ok(()));
        };
        let mut submission = collect_output_presentation(
            &surface.output,
            windows,
            inlays,
            client_cursor_surface,
            client_dnd_icon,
            &states,
        );
        surface.output_color.application_ready();
        submission.output_color = surface.output_color.submission();
        submission.variable_refresh = surface.adaptive_sync.active();
        submission.tearing = false;
        submission.color_state_revision = state_revision;
        submission.source_domain = source_domain;
        submission.observation = Some(surface.frame_observation.begin(ObservedComposition {
            state_revision,
            scene_revision,
            pointer,
            dispatched_pointer,
            generation_motion_pending,
            consumed_input,
        }));
        let planed = cursor.shown.is_some();
        let signature = cursor_signature(&cursor);
        // The daemon drew this frame, so the flip it completes charges the
        // broker renderer's effect watchdog nothing, whatever the last frame
        // the broker drew left it sampling.
        surface.effect_watchdog.sampling = false;
        if let Some(state) = surface.daemon_scanout_mut() {
            state.pending = Some(PendingDaemonFlip {
                slot: swapchain_slot,
                submission,
            });
            state.cursor_claim = cursor_claim;
            state.tested_generation = generation;
            state.last_cursor = Some(signature);
        }
        recorder.increment(Counter::FramesScannedOut);
        if planed {
            recorder.increment(Counter::FramesCursorPlaned);
        }
        performance::frame_carried_cursor(&performance::normalized_key(&output_name), planed);
        recorder.increment(Counter::FramesQueued);
        if lock_screen {
            surface.pending_lock_frame = false;
        }
        let elapsed = crate::clock::measured_since(started);
        if let Some(jit) = surface.jit_vblank_mut() {
            jit.record_frame_duration(elapsed);
        }
        if elapsed > refresh_period(surface.mode) {
            recorder.increment(Counter::FramesOverBudget);
            let output_key = performance::normalized_key(&surface.output.name());
            let nanoseconds = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
            recorder.record_keyed(
                KeyedGroup::Output,
                &format!("{output_key}.frames_over_budget"),
                1,
                nanoseconds,
                nanoseconds,
            );
        }
        surface.frame_rendered(true);
        let model_index = surface.model_index;
        if let Some(state) = surface.daemon_scanout_mut() {
            state.active = true;
        }
        self.model.frame_submitted(model_index);
        debug!(event = "render_daemon_frame_scanned_out", device = ?node, output = %output_name, swapchain_slot);
        self.note_drawer(node, crtc, Drawer::Daemon);
        if lock_screen {
            self.clear_lock_frame_grace_if_satisfied();
        }
        Ok(Ok(()))
    }
}

fn undrawn_frame(
    status: seeddesk_core::renderer_protocol::FrameStatus,
) -> Option<BrokerFrameReason> {
    use seeddesk_core::renderer_protocol::FrameStatus;
    match status {
        FrameStatus::Rejected => Some(BrokerFrameReason::FrameRejected),
        FrameStatus::DeviceLost => Some(BrokerFrameReason::DeviceLost),
        _ => None,
    }
}

/// Whether `surface` is the display the pointer at `pointer` stands on,
/// whose frames play the pointer's swing on that display's own clock. A
/// mirror shows the same place at its own pace and is never that display.
pub(super) fn holds_pointer(surface: &SurfaceRuntime, pointer: crate::model::Point) -> bool {
    surface.mirror_of.is_none() && surface.rectangle.contains(pointer)
}

/// What the cursor plane carried, so an idle frame knows whether the pointer
/// moved and must still be flipped.
fn cursor_signature(cursor: &DaemonCursorDecision) -> CursorSignature {
    (
        cursor
            .shown
            .as_ref()
            .map(|shown| (shown.location.x, shown.location.y)),
        cursor
            .shown
            .as_ref()
            .map(|shown| u32::from(shown.framebuffer)),
        cursor.withheld,
    )
}

#[derive(Debug)]
enum DaemonFlipFailure {
    /// A `TEST_ONLY` check refused this swapchain's configuration: no later
    /// frame of it can do better, so it is not offered again.
    Refused(anyhow::Error),
    /// The commit itself failed for a reason of the moment — a busy CRTC, a
    /// VT switch taking DRM master, a plane another display claimed — so the
    /// next frame tries the daemon again.
    Transient(anyhow::Error),
}

impl DaemonFlipFailure {
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Refused(error) | Self::Transient(error) => error,
        }
    }
}

/// Takes the render daemon's frame whose page flip the kernel just reported complete and counts
/// it for its display. A flip of the broker's own frame finds none pending and counts nothing.
fn take_completed_daemon_flip(
    state: &mut DaemonScanoutState,
    output_key: &str,
    recorder: &performance::Recorder,
) -> Option<PendingDaemonFlip> {
    let flip = state.pending.take()?;
    recorder.record_daemon_page_flip(output_key);
    Some(flip)
}

/// Records what a failed daemon frame says about its swapchain: a refusal
/// latches the generation so it is not offered again; a failure of the moment
/// latches nothing.
fn latch_daemon_flip_failure(
    state: &mut DaemonScanoutState,
    failure: &DaemonFlipFailure,
    generation: Option<u64>,
) {
    if matches!(failure, DaemonFlipFailure::Refused(_)) {
        state.failed_generation = generation;
    }
}

/// Whether a DRM ioctl failed with an errno of the moment rather than
/// because the request itself is unacceptable: no DRM master (a VT switch),
/// a busy CRTC, or an interrupted call.
fn transient_drm_errno(errno: Option<i32>) -> bool {
    matches!(
        errno,
        Some(libc::EACCES | libc::EPERM | libc::EBUSY | libc::EINTR | libc::EAGAIN)
    )
}

fn transient_drm_error(error: &smithay::backend::drm::DrmError) -> bool {
    match error {
        smithay::backend::drm::DrmError::DeviceInactive => true,
        smithay::backend::drm::DrmError::Access(access) => {
            transient_drm_errno(access.source.raw_os_error())
        }
        _ => false,
    }
}

/// A failed `TEST_ONLY` check of a daemon frame: a refusal of its
/// configuration unless the device was merely unavailable.
fn daemon_test_failure(error: &smithay::backend::drm::DrmError) -> DaemonFlipFailure {
    let error_text = anyhow!("test daemon scanout state: {error}");
    if transient_drm_error(error) {
        DaemonFlipFailure::Transient(error_text)
    } else {
        DaemonFlipFailure::Refused(error_text)
    }
}

/// Selects the slot and fence to flip: returns displayed with no fence when repeating the current
/// frame (since fence belongs only to answered), else answered with fence.
fn slot_to_flip<F>(
    displayed: Option<u32>,
    repeats: bool,
    answered: u32,
    fence: Option<F>,
) -> (u32, Option<F>) {
    match displayed {
        Some(displayed) if repeats && displayed != answered => (displayed, None),
        _ => (answered, fence),
    }
}

/// Re-tests a Refused cursor-plane failure without the cursor plane; if it passes, downgrades to
/// Transient so only this frame falls back to the broker without poisoning the swapchain
/// generation.
fn cursor_plane_test_refusal(
    failure: DaemonFlipFailure,
    cursor_shown: bool,
    passes_without_cursor: impl FnOnce() -> bool,
) -> DaemonFlipFailure {
    match failure {
        DaemonFlipFailure::Refused(error) if cursor_shown && passes_without_cursor() => {
            DaemonFlipFailure::Transient(
                error.context("KMS refused this frame's pointer on the hardware cursor plane"),
            )
        }
        other => other,
    }
}

/// A failed commit or page flip of a daemon frame: only the `TEST_ONLY`
/// check a modesetting commit runs first is a refusal of its configuration.
fn daemon_queue_failure(error: &smithay::backend::drm::DrmError) -> DaemonFlipFailure {
    let error_text = anyhow!("queue daemon scanout flip: {error}");
    if matches!(error, smithay::backend::drm::DrmError::TestFailed(_)) {
        DaemonFlipFailure::Refused(error_text)
    } else {
        DaemonFlipFailure::Transient(error_text)
    }
}

/// Whether the active desktop appearance declares a legacy broker GLES living background or
/// full-screen effect (older external themes until Phase 5 removal) that has no Theme Bundle 2.0
/// daemon shader and therefore must route to the broker's renderer (`BrokerFrameReason::Theme`).
fn legacy_theme_requires_broker(
    appearance: &crate::desktop_protocol::DesktopAppearance,
    effects_disabled: bool,
) -> bool {
    !effects_disabled
        && appearance.scene_plane != ScenePlane::Exclusive
        && (appearance.gpu_scene.background_program.is_some()
            || appearance.gpu_scene.effect.is_some())
}

/// Whether a display's commits hold a render daemon frame off glass until
/// its render-done fence signals: an atomic commit taking `IN_FENCE_FD`. A
/// display that cannot is drawn by the broker's renderer alone.
fn daemon_frames_wait_on_glass(legacy: bool, in_fence_supported: bool) -> bool {
    !legacy && in_fence_supported
}

/// A client cursor commit and its `(width, height, ARGB8888 pixels)`.
type ClientCursorImage = (
    smithay::backend::renderer::utils::CommitCounter,
    (u32, u32, Vec<u8>),
);

/// The DRM FourCC whose memory layout a `wl_shm` buffer in `format` has, for
/// the four-byte formats the render daemon reads; `None` for any other.
fn shm_format_fourcc(
    format: smithay::reexports::wayland_server::protocol::wl_shm::Format,
) -> Option<u32> {
    use seeddesk_core::renderer_protocol::{
        SHM_ABGR8888_FOURCC, SHM_ARGB8888_FOURCC, SHM_XBGR8888_FOURCC, SHM_XRGB8888_FOURCC,
    };
    use smithay::reexports::wayland_server::protocol::wl_shm::Format;
    match format {
        Format::Argb8888 => Some(SHM_ARGB8888_FOURCC),
        Format::Xrgb8888 => Some(SHM_XRGB8888_FOURCC),
        Format::Abgr8888 => Some(SHM_ABGR8888_FOURCC),
        Format::Xbgr8888 => Some(SHM_XBGR8888_FOURCC),
        _ => None,
    }
}

/// Extracts a client cursor's wl_shm image as tightly packed ARGB8888 rows, or returns empty pixels
/// with the size when held(commit) confirms the cursor plane already holds it.
fn client_cursor_shm_image(
    surface: &WlSurface,
    held: impl Fn(smithay::backend::renderer::utils::CommitCounter) -> bool,
) -> Option<ClientCursorImage> {
    use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
    use smithay::reexports::wayland_server::protocol::wl_shm::Format;
    smithay::wayland::compositor::with_states(surface, |states| {
        let data = states.data_map.get::<RendererSurfaceStateUserData>()?;
        let guard = data.lock().ok()?;
        if guard.buffer_transform() != smithay::utils::Transform::Normal {
            return None;
        }
        let buffer = guard.buffer()?;
        let commit = guard.current_commit();
        let image = smithay::wayland::shm::with_buffer_contents(buffer, |ptr, len, spec| {
            let opaque = match spec.format {
                Format::Argb8888 => false,
                Format::Xrgb8888 => true,
                _ => return None,
            };
            let width = u32::try_from(spec.width).ok()?;
            let height = u32::try_from(spec.height).ok()?;
            let stride = usize::try_from(spec.stride).ok()?;
            let offset = usize::try_from(spec.offset).ok()?;
            let row = width as usize * 4;
            if width == 0 || height == 0 || stride < row {
                return None;
            }
            let needed = stride.checked_mul(height as usize)?;
            if offset.checked_add(needed)? > len {
                return None;
            }
            if held(commit) {
                return Some((width, height, Vec::new()));
            }
            // SAFETY: Smithay guarantees `ptr` is valid for `len` bytes inside
            // `with_buffer_contents`, and `offset + needed <= len` was verified.
            let bytes = unsafe { std::slice::from_raw_parts(ptr.add(offset), needed) };
            let mut pixels = Vec::with_capacity(row * height as usize);
            for y in 0..height as usize {
                pixels.extend_from_slice(&bytes[y * stride..y * stride + row]);
            }
            if opaque {
                for pixel in pixels.as_chunks_mut::<4>().0 {
                    pixel[3] = 0xff;
                }
            }
            Some((width, height, pixels))
        })
        .ok()??;
        Some((commit, image))
    })
}

/// Returns the cursor image scaled to shown when it differs by more than a pixel (matching broker
/// resampling); passes through empty pixels when the plane already holds the commit.
fn plane_cursor_image(
    (width, height, pixels): (u32, u32, Vec<u8>),
    shown: (u32, u32),
) -> (u32, u32, Vec<u8>) {
    if width.abs_diff(shown.0) <= 1 && height.abs_diff(shown.1) <= 1 {
        return (width, height, pixels);
    }
    if pixels.is_empty() || shown.0 > MAX_PLANE_CURSOR || shown.1 > MAX_PLANE_CURSOR {
        return (shown.0, shown.1, Vec::new());
    }
    let texel = |x: u32, y: u32, channel: usize| {
        let x = x.min(width - 1) as usize;
        let y = y.min(height - 1) as usize;
        f64::from(pixels[(y * width as usize + x) * 4 + channel])
    };
    let sample = |index: u32, shown: u32, from: u32| {
        let at = ((f64::from(index) + 0.5) * f64::from(from) / f64::from(shown) - 0.5).max(0.0);
        (at as u32, at.fract())
    };
    let mut resampled = Vec::with_capacity(shown.0 as usize * shown.1 as usize * 4);
    for y in 0..shown.1 {
        let (top, down) = sample(y, shown.1, height);
        for x in 0..shown.0 {
            let (left, right) = sample(x, shown.0, width);
            // Premultiplied, so every channel mixes alike.
            for channel in 0..4 {
                let mix = |row: u32| {
                    texel(left, row, channel) * (1.0 - right)
                        + texel(left + 1, row, channel) * right
                };
                resampled.push((mix(top) * (1.0 - down) + mix(top + 1) * down).round() as u8);
            }
        }
    }
    (shown.0, shown.1, resampled)
}

/// The largest cursor plane any driver offers; a larger image never fits one.
const MAX_PLANE_CURSOR: u32 = 512;

/// Extracts a single-surface `wl_shm` client cursor resampled to `grid`'s scale as premultiplied
/// ARGB8888 (little-endian `[B, G, R, A]`) plus its physical `(x, y)` origin on `grid`, or `None`
/// if the cursor uses subsurfaces, a non-SHM/transformed buffer, or exceeds `MAX_PLANE_CURSOR`.
pub(in crate::compositor) fn capture_client_cursor_bgra(
    cursor: &ClientCursorSurfaceSnapshot,
    grid: scene::OutputGrid,
) -> Option<(i32, i32, u32, u32, Vec<u8>)> {
    if surface_tree_back_to_front(&cursor.surface).len() != 1 {
        return None;
    }
    let scale = f64::from(grid.scale_percent) / 100.0;
    let shown = (
        (f64::from(cursor.rectangle.width) * scale).round() as u32,
        (f64::from(cursor.rectangle.height) * scale).round() as u32,
    );
    let (_, image) = client_cursor_shm_image(&cursor.surface, |_| false)?;
    let (width, height, pixels) = plane_cursor_image(image, shown);
    if width == 0 || height == 0 || pixels.is_empty() {
        return None;
    }
    let x = (f64::from(cursor.origin.x - grid.rectangle.x) * scale).round() as i32;
    let y = (f64::from(cursor.origin.y - grid.rectangle.y) * scale).round() as i32;
    Some((x, y, width, height, pixels))
}

/// True if effect bends cursor geometry (a crt layer with curvature > 0 in its _bulge helper
/// reading theme_parameters, or unparseable bulge); scanlines/vignette/grain/aberration/sweep/flat
/// crt leave pixels unmoved.
fn effect_bends_cursor_geometry(effect: &crate::desktop_protocol::FullScreenEffect) -> bool {
    const BULGE: &str = "_bulge(vec2 uv) {";
    const CURVATURE: &str = "centred *= (1.0 + theme_parameters[";
    let mut rest = effect.source.as_str();
    while let Some(found) = rest.find(BULGE) {
        rest = &rest[found + BULGE.len()..];
        let slot = rest.find(CURVATURE).and_then(|at| {
            let uniform = &rest[at + CURVATURE.len()..];
            let (vector, component) = uniform.split_once("].")?;
            let vector: usize = vector.parse().ok()?;
            let lane = match component.as_bytes().first()? {
                b'x' => 0,
                b'y' => 1,
                b'z' => 2,
                b'w' => 3,
                _ => return None,
            };
            vector.checked_mul(4)?.checked_add(lane)
        });
        match slot.and_then(|slot| effect.parameters.get(slot)) {
            Some(curvature) if *curvature <= 0 => {}
            _ => return true,
        }
    }
    false
}

/// Parses repository:<repo>:<id> only when both segments are safe single folder names (<=64 chars
/// of [a-z0-9._-], repo != SeedDesk, id not dot-prefixed).
fn asset_theme_reference(reference: &str) -> Option<(&str, &str)> {
    let (repository, id) = reference.strip_prefix("repository:")?.split_once(':')?;
    let segment = |name: &str| {
        !name.is_empty()
            && name.len() <= 64
            && !name.starts_with('.')
            && name.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
            })
    };
    (segment(repository) && repository != "seeddesk" && segment(id)).then_some((repository, id))
}

/// Syncs the device's theme bundle, re-resolving only when the desktop hint, repository listing, or
/// approval changes (zero file I/O per frame); returns false if the daemon failed.
#[must_use]
pub(in crate::compositor) fn sync_theme_bundle(
    resolved: &mut Option<ResolvedThemeBundle>,
    daemon: &mut rendering::daemon_host::RenderDaemonHost,
    home: &std::path::Path,
    hint: Option<&crate::desktop_protocol::ActiveThemeHint>,
    listing: ThemeRepositoryListing<'_>,
) -> bool {
    if !resolved
        .as_ref()
        .is_some_and(|resolved| resolved.resolved_from(hint, &listing))
    {
        *resolved = Some(resolve_render_daemon_theme_bundle(home, hint, listing));
    }
    let Some(bundle) = resolved.as_ref() else {
        return true;
    };
    let failures_before = daemon.total_failures();
    if let Err(error) = daemon.stage_theme_bundle(
        &bundle.theme_name,
        bundle.bundle_dir.as_deref(),
        bundle.trust_mode,
    ) {
        debug!(
            event = "render_daemon_theme_bundle_failed",
            error = %format_args!("{error:#}"),
            "render daemon did not take the theme bundle"
        );
    }
    daemon.total_failures() == failures_before
}

pub(in crate::compositor) fn render_daemon_frame_request(
    wayland: &WaylandState,
    windows: &[WindowSnapshot],
    pointer: crate::model::Point,
    screen_effects_off: bool,
    output_id: u32,
    target_present_ns: u64,
) -> rendering::daemon_host::FrameSubmitRequest<'static> {
    let appearance = &wayland.desktop_appearance;
    // The person's own High contrast and Reduce motion, as the desktop
    // declares them with its theme, hold on the daemon's frames too.
    let (high_contrast, reduce_motion) = appearance
        .gpu_scene
        .theme_hint
        .as_ref()
        .map_or((false, false), |hint| {
            (hint.high_contrast, hint.reduce_motion)
        });
    rendering::daemon_host::FrameSubmitRequest {
        output_id,
        target_present_ns,
        swapchain_slot: None,
        reshows_displayed: false,
        plane: daemon_plane(appearance.scene_plane),
        scene_delta_bytes: &[],
        frame_particles: &[],
        frame_particle_sprites: &[],
        background_rgba: rgba_f32(appearance.background_rgba),
        pointer_pos: [pointer.x as f32, pointer.y as f32],
        pointer_vel: [0.0, 0.0],
        reduce_motion,
        high_contrast,
        screen_effects_off,
        host_card_shown: windows.iter().any(|window| window.private_input),
        background_only: false,
    }
}

/// In-memory lookup of repository trust and approval for hint; when watched is false, external
/// approvals are ignored because a withdrawal might go unseen.
pub(in crate::compositor) fn theme_repository_listing<'a>(
    listing: &'a RepositoryListing,
    watched: bool,
    hint: Option<&crate::desktop_protocol::ActiveThemeHint>,
) -> ThemeRepositoryListing<'a> {
    let Some((repository, theme)) = hint.and_then(|hint| asset_theme_reference(&hint.reference))
    else {
        if let Some(mode) = hint
            .filter(|hint| !hint.preview && hint.commit.is_none())
            .and_then(|hint| {
                crate::compositor::application_repository_listing::built_in_effects(&hint.reference)
            })
            .and_then(|effects| effects.bundle)
        {
            return ThemeRepositoryListing::BuiltInEffects(mode);
        }
        return ThemeRepositoryListing::NotAsset;
    };
    let listed = match listing {
        RepositoryListing::Unknown => return ThemeRepositoryListing::Unread,
        RepositoryListing::Listed(listed) => listed,
    };
    let grant = hint
        .filter(|_| watched)
        .and_then(|hint| listed.package_grant(hint));
    let Some(entry) = listed.repositories.get(repository) else {
        return match grant {
            Some(mode) if hint.is_some_and(|hint| hint.preview) => {
                ThemeRepositoryListing::Listed(RepositoryTrust::External, None, Some(mode))
            }
            _ => ThemeRepositoryListing::Unlisted,
        };
    };
    let approved = listed
        .approved_module(repository, theme)
        .filter(|_| watched)
        .map(|approved| ListedThemeModule {
            commit: Cow::Borrowed(approved.commit),
            module: approved.module,
        });
    ThemeRepositoryListing::Listed(entry.trust, approved, grant)
}

/// Resolves the daemon's theme bundle from the desktop's hint (by name for built-ins, or
/// materialized commit folder under home for asset repos); folder path and trust/approval are
/// solely broker-owned and nothing the desktop sends can claim either.
fn resolve_render_daemon_theme_bundle(
    home: &std::path::Path,
    hint: Option<&crate::desktop_protocol::ActiveThemeHint>,
    listing: ThemeRepositoryListing<'_>,
) -> ResolvedThemeBundle {
    let resolved = |theme_name: &str, bundle_dir: Option<String>, trust_mode| ResolvedThemeBundle {
        hint: hint.map(|hint| (hint.reference.clone(), hint.commit.clone(), hint.preview)),
        listing: listing.clone().into_owned(),
        theme_name: theme_name.to_owned(),
        bundle_dir,
        trust_mode,
    };
    let original = || resolved("original", None, ThemeBundleTrustMode::Clear);
    let Some(hint) = hint.filter(|hint| hint.validate().is_ok()) else {
        return original();
    };
    let reference = hint.reference.as_str();
    if seeddesk_ui::appearance::theme::named(reference).is_some_and(|theme| theme.bundle.is_some())
    {
        let mode = match listing {
            ThemeRepositoryListing::BuiltInEffects(mode) => mode,
            _ => ThemeBundleTrustMode::BuiltIn,
        };
        return resolved(reference, None, mode);
    }
    let Some((repository, id)) = asset_theme_reference(reference) else {
        return original();
    };
    let Some(commit) = hint
        .commit
        .as_deref()
        .filter(|commit| is_full_commit(commit))
    else {
        return original();
    };
    let trust = match &listing {
        ThemeRepositoryListing::Listed(_, _, Some(mode)) => *mode,
        ThemeRepositoryListing::Listed(_, _, None) | ThemeRepositoryListing::Unread => {
            ThemeBundleTrustMode::AssetRepoExternal
        }
        ThemeRepositoryListing::Unlisted if hint.preview => ThemeBundleTrustMode::AssetRepoExternal,
        ThemeRepositoryListing::Unlisted
        | ThemeRepositoryListing::NotAsset
        | ThemeRepositoryListing::BuiltInEffects(_) => return original(),
    };
    let dir = seeddesk_core::renderer_protocol::asset_theme_bundle_dir(
        home,
        repository,
        id,
        commit,
        hint.preview,
    );
    let manifest = dir.join(seeddesk_core::renderer_protocol::ASSET_THEME_BUNDLE_MANIFEST_FILE);
    if !std::fs::symlink_metadata(&manifest).is_ok_and(|metadata| metadata.is_file()) {
        return original();
    }
    let Some(dir) = dir.to_str() else {
        warn!(
            event = "render_daemon_theme_bundle_path_not_utf8",
            theme = %reference,
            "the theme's folder has a path that is not UTF-8; Original is drawn instead"
        );
        return original();
    };
    resolved(reference, Some(dir.to_owned()), trust)
}

fn is_full_commit(commit: &str) -> bool {
    commit.len() == 40
        && commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
pub(in crate::compositor) struct RetainedSceneFrameInput<'a> {
    pub(in crate::compositor) output_id: u32,
    pub(in crate::compositor) target_present_ns: u64,
    pub(in crate::compositor) scene_plane: ScenePlane,
    pub(in crate::compositor) payload: &'a crate::desktop_protocol::RetainedScenePayload,
    pub(in crate::compositor) background_rgba: [f32; 4],
    pub(in crate::compositor) pointer_pos: [f32; 2],
    pub(in crate::compositor) pointer_vel: [f32; 2],
    pub(in crate::compositor) reduce_motion: bool,
    pub(in crate::compositor) high_contrast: bool,
    pub(in crate::compositor) screen_effects_off: bool,
    pub(in crate::compositor) host_card_shown: bool,
}

/// The pointer a screen effect is told: none at all, `[0, 0]`, while a card
/// or private field shows on any display, as the render daemon tells a theme's
/// programs, so where the pointer is cannot tell what the person answers.
pub(in crate::compositor) fn withheld_pointer(
    pointer: [f32; 2],
    private: PrivateShown,
) -> [f32; 2] {
    if private.anywhere {
        [0.0, 0.0]
    } else {
        pointer
    }
}

/// The render daemon plane a desktop scene plane is drawn on: the lock
/// screen and the other trusted sheets on `Exclusive`, everything else on
/// `Normal`. The daemon keeps each plane's frames, and their damage, apart.
fn daemon_plane(scene_plane: ScenePlane) -> seeddesk_core::renderer_protocol::ScenePlaneKind {
    match scene_plane {
        ScenePlane::Exclusive => seeddesk_core::renderer_protocol::ScenePlaneKind::Exclusive,
        ScenePlane::Chrome | ScenePlane::Modal | ScenePlane::Inspection => {
            seeddesk_core::renderer_protocol::ScenePlaneKind::Normal
        }
    }
}

#[cfg(test)]
pub(in crate::compositor) fn submit_retained_scene_frame_to_host(
    daemon: &mut rendering::daemon_host::RenderDaemonHost,
    input: &RetainedSceneFrameInput<'_>,
) -> Result<rendering::daemon_host::FrameOutcome> {
    let plane = daemon_plane(input.scene_plane);
    let delta_bytes = daemon.delta_bytes_for_frame(input.output_id, plane, input.payload);
    let outcome = daemon.submit_frame(rendering::daemon_host::FrameSubmitRequest {
        output_id: input.output_id,
        target_present_ns: input.target_present_ns,
        swapchain_slot: None,
        reshows_displayed: false,
        plane,
        scene_delta_bytes: delta_bytes,
        frame_particles: &[],
        frame_particle_sprites: &[],
        background_rgba: input.background_rgba,
        pointer_pos: input.pointer_pos,
        pointer_vel: input.pointer_vel,
        reduce_motion: input.reduce_motion,
        high_contrast: input.high_contrast,
        screen_effects_off: input.screen_effects_off,
        host_card_shown: input.host_card_shown,
        background_only: false,
    })?;
    if matches!(
        outcome,
        rendering::daemon_host::FrameOutcome::Presented { status, .. }
            if status != seeddesk_core::renderer_protocol::FrameStatus::Rejected
    ) {
        daemon.record_submitted_scene_revision(
            input.output_id,
            plane,
            input.payload.scene_id,
            input.payload.revision,
        );
    }
    Ok(outcome)
}

#[cfg(test)]
pub(in crate::compositor) fn submit_retained_scene_capture_to_host(
    daemon: &mut rendering::daemon_host::RenderDaemonHost,
    output_id: u32,
    width: u32,
    height: u32,
    payload: &crate::desktop_protocol::RetainedScenePayload,
    background_rgba: [f32; 4],
) -> Result<rendering::daemon_host::CaptureOutcome> {
    let delta_bytes = daemon.delta_bytes_for_capture(output_id, payload);
    let outcome = daemon.submit_capture(rendering::daemon_host::CaptureRequest {
        output_id,
        width,
        height,
        scene_delta_bytes: delta_bytes,
        background_rgba,
        target_present_ns: 0,
        pointer_pos: [0.0; 2],
        reduce_motion: false,
        high_contrast: false,
        screen_effects_off: false,
        host_card_shown: false,
        composite_desktop: false,
    })?;
    if matches!(
        outcome,
        rendering::daemon_host::CaptureOutcome::Captured { .. }
    ) {
        daemon.record_submitted_capture_revision(output_id, payload.scene_id, payload.revision);
    }
    Ok(outcome)
}

#[cfg(test)]
mod display_recovery_tests {
    use super::*;

    #[test]
    fn display_recovery_elects_a_working_primary_when_the_previous_one_failed() {
        assert_eq!(recovery_primary(&[(false, true), (true, false)]), Some(1));
        assert_eq!(recovery_primary(&[(true, false), (true, true)]), Some(1));
        assert_eq!(recovery_primary(&[(false, true), (false, false)]), None);
    }

    #[test]
    fn display_trial_rejects_stale_late_and_invalidated_confirmation() {
        let now = crate::clock::behaviour();
        let mut trial = DisplayTrial {
            id: 4,
            deadline: now + Duration::from_secs(15),
            previous: Vec::new(),
            inventory: Vec::new(),
            proposed_state: serde_json::Value::Null,
            original_state: serde_json::Value::Null,
            previous_colors: Vec::new(),
            previous_color_inventory: Vec::new(),
            previous_color_resources: Vec::new(),
            previous_store: DesktopStoreContents::default(),
            proposed_colors: Vec::new(),
            color_requested: false,
            rollback_reason: None,
            invalidated: false,
        };
        assert!(trial.accepts_resolution(4, now));
        assert!(!trial.accepts_resolution(3, now));
        assert!(!trial.accepts_resolution(4, trial.deadline));
        assert!(!trial.accepts_resolution(4, trial.deadline + Duration::from_secs(1)));
        trial.invalidated = true;
        assert!(!trial.accepts_resolution(4, now));
    }

    #[test]
    fn display_recovery_continues_after_a_failed_connector_and_partial_application() {
        let mut hardware = [60, 144];
        let mut attempts = Vec::new();
        let recovered = recover_output_modes(
            vec![(0, vec![60, 75]), (1, vec![60, 144])],
            |output, mode| {
                attempts.push((output, mode));
                if output == 0 {
                    return false;
                }
                hardware[output] = mode;
                true
            },
        );
        assert_eq!(hardware, [60, 60]);
        assert_eq!(recovered, vec![(0, None), (1, Some(60))]);
        assert_eq!(attempts, vec![(0, 60), (0, 75), (1, 60)]);
    }

    #[test]
    fn display_recovery_uses_a_working_mode_when_the_old_mode_fails() {
        let recovered = recover_output_modes(vec![(0, vec![144, 60, 75])], |_, mode| mode == 60);
        assert_eq!(recovered, vec![(0, Some(60))]);
    }

    #[test]
    fn target_present_ns_follows_real_display_refresh_and_jit_vblank_phase() {
        let now_instant = crate::clock::behaviour();
        let now_monotonic = Duration::from_secs(10);

        let pacer = JitVblankPacer::new();
        let refresh_144 = Duration::from_nanos(1_000_000_000_000 / 144_000);
        let cold_144 =
            compute_target_present_ns(Some(&pacer), refresh_144, now_instant, now_monotonic);
        assert_eq!(
            cold_144,
            u64::try_from((now_monotonic + refresh_144).as_nanos()).unwrap()
        );

        let refresh_240 = Duration::from_nanos(1_000_000_000_000 / 240_000);
        let cold_240 = compute_target_present_ns(None, refresh_240, now_instant, now_monotonic);
        assert_eq!(
            cold_240,
            u64::try_from((now_monotonic + refresh_240).as_nanos()).unwrap()
        );

        let mut locked = JitVblankPacer::new();
        locked.record_vblank(now_instant, refresh_144, 0);
        let mid_frame = now_instant + Duration::from_millis(2);
        let mid_mono = now_monotonic + Duration::from_millis(2);
        let locked_target =
            compute_target_present_ns(Some(&locked), refresh_144, mid_frame, mid_mono);
        let expected = u64::try_from((now_monotonic + refresh_144).as_nanos()).unwrap();
        assert_eq!(locked_target, expected);
    }

    #[test]
    fn output_color_state_maps_identity_and_non_identity_declarations() {
        let default_state = output_color_state_from_declaration(None, false);
        assert!(!default_state.linear_mode);
        assert_eq!(
            default_state.matrix_3x3,
            rendering::cursor_lut::IDENTITY_MATRIX_3X3_F32
        );
        assert!(default_state.encode_luts.is_none());

        let decl = OutputColorDeclaration {
            target: crate::desktop_protocol::PhysicalOutputTarget {
                name: "DP-1".to_owned(),
                incarnation: 1,
                capability_revision: 1,
                monitor_fingerprint: None,
            },
            encoding: seeddesk_core::color::SdrImageDescription::named(
                seeddesk_core::color::SdrPrimaries::DisplayP3,
                seeddesk_core::color::SdrTransfer::CompoundPower24,
            ),
            linear_adjustment: seeddesk_core::color::ColorMatrix::identity(),
            calibration: None,
            profile: None,
        };
        assert!(!decl.is_identity());
        let p3_state = output_color_state_from_declaration(Some(&decl), true);
        assert!(p3_state.linear_mode);
        assert_ne!(
            p3_state.matrix_3x3,
            rendering::cursor_lut::IDENTITY_MATRIX_3X3_F32
        );
        assert!(p3_state.encode_luts.is_some());
    }
}

/// Chooses DRM compositor plane flags for a frame.
///
/// Colour-managed frames keep everything on the primary plane so the output's
/// colour pipeline transforms the whole picture. Magnified displays also forgo
/// every hardware plane, whether or not unmagnified privacy signs are drawn:
/// the cursor plane always stands above the composed picture and a client's
/// pointer buffer could otherwise cover the signs, while disabling planes only
/// while signs appear would let a client infer from presentation feedback's
/// zero-copy flag that another program started recording.
fn scanout_flags(
    color_managed: bool,
    magnified: bool,
) -> smithay::backend::drm::compositor::FrameFlags {
    if color_managed || magnified {
        smithay::backend::drm::compositor::FrameFlags::empty()
    } else {
        smithay::backend::drm::compositor::FrameFlags::DEFAULT
    }
}

#[cfg(test)]
mod daemon_scanout_tests {
    use super::*;

    #[test]
    fn a_magnified_display_uses_no_hardware_planes() {
        use smithay::backend::drm::compositor::FrameFlags;
        assert_eq!(scanout_flags(false, false), FrameFlags::DEFAULT);
        assert_eq!(scanout_flags(true, false), FrameFlags::empty());
        assert_eq!(scanout_flags(false, true), FrameFlags::empty());
        assert_eq!(scanout_flags(true, true), FrameFlags::empty());
    }

    #[test]
    fn only_a_display_showing_an_unimportable_buffer_falls_back_to_the_broker() {
        let placement =
            |surface_id: u64| seeddesk_core::renderer_protocol::CompositedSurfacePlacement {
                surface_id,
                buffer_id: surface_id + 100,
                bounds: [0.0, 0.0, 10.0, 10.0],
                source_rect: [0.0; 4],
                clip: None,
                corner_radius: 0.0,
                opacity: 1.0,
                layer: seeddesk_core::renderer_protocol::CompositedSurfaceLayer::Window,
                above_shell: false,
                color_description_id: None,
                y_inverted: false,
                shows_host_card: false,
                deform: None,
                effect: None,
                chrome: None,
            };
        let refusal = BufferRefusal {
            reason: BrokerFrameReason::BufferLayout,
            refusal: None,
        };
        let refused = RefusedSurfaces::from([(7, refusal.clone())]);
        assert_eq!(
            shown_refused_buffer(&[placement(3), placement(7)], &refused),
            Some((7, &refusal))
        );
        assert_eq!(
            shown_refused_buffer(&[placement(3), placement(4)], &refused),
            None
        );
        assert_eq!(
            shown_refused_buffer(&[placement(7)], &RefusedSurfaces::new()),
            None
        );
    }

    #[test]
    fn a_dmabuf_refusal_covers_every_buffer_of_one_client_swapchain_and_nothing_else() {
        let key = client_dmabuf_refusal_key(5, (640, 480), 0x3432_5241, 0);
        assert_eq!(
            key,
            client_dmabuf_refusal_key(5, (640, 480), 0x3432_5241, 0)
        );
        for other in [
            client_dmabuf_refusal_key(6, (640, 480), 0x3432_5241, 0),
            client_dmabuf_refusal_key(5, (480, 640), 0x3432_5241, 0),
            client_dmabuf_refusal_key(5, (640, 480), 0x3432_5258, 0),
            client_dmabuf_refusal_key(5, (640, 480), 0x3432_5241, 1),
        ] {
            assert_ne!(key, other);
        }
    }

    fn daemon_caps(
        transport: seeddesk_core::renderer_protocol::TransportKind,
        importable: &[(u32, u64, u32, Option<bool>)],
    ) -> rendering::daemon_host::DaemonCapabilities {
        rendering::daemon_host::DaemonCapabilities {
            backend: seeddesk_core::renderer_protocol::RendererBackendKind::Vulkan,
            transport,
            device_identity: "test".to_owned(),
            fp16_linear_verified: false,
            importable_formats: importable
                .iter()
                .map(|&(fourcc, modifier, plane_count, sampleable)| {
                    seeddesk_core::renderer_protocol::DrmFormatModifier {
                        fourcc,
                        modifier,
                        plane_count,
                        renderable: false,
                        sampleable,
                    }
                })
                .collect(),
            build_id: String::new(),
        }
    }

    const XB24: u32 = 0x3432_4258;
    const COMPRESSED_BLOCK_LINEAR: u64 = 0x0300_0000_00e0_8014;
    const BLOCK_LINEAR: u64 = 0x0300_0000_0060_6014;

    #[test]
    fn a_client_dmabuf_the_daemon_never_listed_is_refused_without_asking_it() {
        use seeddesk_core::renderer_protocol::TransportKind;
        let caps = daemon_caps(
            TransportKind::DmaBufSyncFile,
            &[
                (XB24, BLOCK_LINEAR, 1, Some(true)),
                (XB24, 0, 1, Some(false)),
            ],
        );
        assert_eq!(
            daemon_refuses_client_dmabuf(&caps, XB24, BLOCK_LINEAR, 1),
            None
        );
        assert_eq!(
            daemon_refuses_client_dmabuf(&caps, XB24, COMPRESSED_BLOCK_LINEAR, 1),
            Some("the daemon did not list this layout")
        );
        assert_eq!(
            daemon_refuses_client_dmabuf(&caps, XB24, 0, 1),
            Some("the daemon cannot sample this layout")
        );
        assert_eq!(
            daemon_refuses_client_dmabuf(&caps, XB24, BLOCK_LINEAR, 2),
            Some("the daemon listed this layout with another plane count")
        );
        assert_eq!(
            daemon_refuses_client_dmabuf(
                &caps,
                XB24,
                u64::from(smithay::backend::allocator::Modifier::Invalid),
                1
            ),
            Some("the layout is implicit")
        );
        assert_eq!(daemon_refuses_client_dmabuf(&caps, 0x3432_5241, 7, 1), None);
        let unknown = daemon_caps(TransportKind::DmaBufSyncFile, &[(XB24, 0, 1, None)]);
        assert_eq!(daemon_refuses_client_dmabuf(&unknown, XB24, 0, 1), None);
        let shm = daemon_caps(
            TransportKind::MemfdShm,
            &[(XB24, BLOCK_LINEAR, 1, Some(true))],
        );
        assert_eq!(
            daemon_refuses_client_dmabuf(&shm, XB24, BLOCK_LINEAR, 1),
            Some("the daemon imports no DMA-BUF")
        );
    }

    #[test]
    fn a_shared_memory_copy_names_the_layout_its_client_wrote() {
        use smithay::reexports::wayland_server::protocol::wl_shm::Format;
        assert_eq!(
            shm_format_fourcc(Format::Argb8888),
            Some(u32::from_le_bytes(*b"AR24"))
        );
        assert_eq!(
            shm_format_fourcc(Format::Xrgb8888),
            Some(u32::from_le_bytes(*b"XR24"))
        );
        assert_eq!(
            shm_format_fourcc(Format::Abgr8888),
            Some(u32::from_le_bytes(*b"AB24"))
        );
        assert_eq!(
            shm_format_fourcc(Format::Xbgr8888),
            Some(u32::from_le_bytes(*b"XB24"))
        );
        assert_eq!(shm_format_fourcc(Format::Rgb565), None);
    }

    #[test]
    fn what_only_the_broker_draws_keeps_the_display_from_the_daemon() {
        use crate::compositor::presentation_tracks::PresentationTracks;
        use crate::desktop_protocol::{
            GpuScene, Particle, ParticleEmitter, ParticleSpawn, ParticleSprite, ScenePresentation,
        };
        let at = crate::clock::behaviour();
        let tracks = PresentationTracks::default();
        let resting = GpuScene::default();
        assert_eq!(
            drawn_only_by_broker(&[], &[], false, &resting, &tracks, at, None, &|_, _| false),
            None
        );

        let star = Particle {
            sprite: ParticleSprite::Star,
            custom_sprite: None,
            layer: Default::default(),
            centre: [4096.0, 4096.0],
            length: 1024.0,
            size: 1024.0,
            axis: [1.0, 0.0],
            flip: 1.0,
            rgba: [1.0, 0.85, 0.25, 1.0],
            glow: 0.0,
            variant: 0.0,
        };
        let star_on_left = particles_for_output(&[star], display(0));
        let star_on_right = particles_for_output(&[star], display(1920));
        assert_eq!(star_on_left.len(), 1);
        assert!(star_on_right.is_empty());
        assert_eq!(
            drawn_only_by_broker(
                &star_on_left,
                &[],
                false,
                &resting,
                &tracks,
                at,
                None,
                &|_, _| false
            ),
            Some(BrokerFrameReason::PointerEffects)
        );
        assert_eq!(
            drawn_only_by_broker(
                &star_on_left,
                &[],
                true,
                &resting,
                &tracks,
                at,
                None,
                &|_, _| false
            ),
            None
        );
        assert_eq!(
            drawn_only_by_broker(
                &star_on_right,
                &[],
                false,
                &resting,
                &tracks,
                at,
                None,
                &|_, _| false
            ),
            None
        );

        let sparks = GpuScene {
            particles: vec![ParticleEmitter {
                id: 7,
                seed: 1,
                layer: Default::default(),
                sprite: ParticleSprite::Spark,
                custom_sprite: None,
                spawn: ParticleSpawn::Line {
                    from: [0, 0],
                    to: [0, 4096],
                },
                carrier: None,
                delay_micros: 0,
                burst: 5,
                interval_micros: 0,
                emit_micros: 0,
                looping: false,
                life_micros: [100_000, 100_000],
                speed: [0, 0],
                direction: 0,
                spread: 0,
                outward: false,
                gravity: [0, 0],
                drag: 0,
                turbulence: 0,
                turbulence_millihertz: 0,
                target: None,
                size: [4096, 4096],
                size_spread: 0,
                stretch_ms: 0,
                spin: [0, 0],
                align: false,
                flutter_millihertz: 0,
                colours: vec![[255; 4]],
                colouring: Default::default(),
                fade: [0, 0],
                glow: 0,
                built_in: true,
            }],
            ..GpuScene::default()
        };
        let simulated = tracks.particles_at(&sparks, at);
        let sparks_on_left = particles_for_output(&simulated, display(0));
        let sparks_on_right = particles_for_output(&simulated, display(1920));
        assert!(!sparks_on_left.is_empty());
        assert!(sparks_on_right.is_empty());
        assert_eq!(
            drawn_only_by_broker(
                &[],
                &sparks_on_left,
                false,
                &sparks,
                &tracks,
                at,
                None,
                &|_, _| false
            ),
            Some(BrokerFrameReason::SceneParticles)
        );
        assert_eq!(
            drawn_only_by_broker(
                &[],
                &sparks_on_left,
                true,
                &sparks,
                &tracks,
                at,
                None,
                &|_, _| false
            ),
            None
        );
        assert_eq!(
            drawn_only_by_broker(
                &[],
                &sparks_on_right,
                false,
                &sparks,
                &tracks,
                at,
                None,
                &|_, _| false
            ),
            None
        );

        let flying = GpuScene {
            scene_presentations: vec![ScenePresentation {
                solid_elements: [0, 1],
                opacity: 1000,
                scale: [1000, 1000],
                pivot: [0, 0],
                translation: [4096, 0],
                effect: None,
                track: None,
                deform: None,
            }],
            ..GpuScene::default()
        };
        assert_eq!(
            drawn_only_by_broker(&[], &[], true, &flying, &tracks, at, None, &|_, _| false),
            Some(BrokerFrameReason::ShellArtPresented)
        );
        let art_left = [crate::desktop_protocol::SolidSceneElement {
            rectangle: crate::desktop_protocol::SceneRect::from_logical(Rect {
                x: 100,
                y: 100,
                width: 110,
                height: 30,
            }),
            rgba: [255; 4],
            pointer_opaque: false,
        }];
        assert_eq!(
            drawn_only_by_broker(
                &[],
                &[],
                true,
                &flying,
                &tracks,
                at,
                Some((&art_left, display(0))),
                &|_, _| false
            ),
            Some(BrokerFrameReason::ShellArtPresented)
        );
        assert_eq!(
            drawn_only_by_broker(
                &[],
                &[],
                true,
                &flying,
                &tracks,
                at,
                Some((&art_left, display(1920))),
                &|_, _| false
            ),
            None
        );
        let mut dragged = flying.clone();
        let run = &mut dragged.scene_presentations[0];
        run.translation = [0, 0];
        run.deform = Some(crate::desktop_protocol::Deformation {
            lattice: [2, 2],
            frame: [0, 0, 102400, 102400],
            keeps_input: true,
            smooth: true,
            step_micros: 20000,
            frames: vec![crate::desktop_protocol::DeformationFrame {
                offsets: vec![[16 * 1024, 0]; 4],
                shade: vec![],
            }],
        });
        let art = [crate::desktop_protocol::SolidSceneElement {
            rectangle: crate::desktop_protocol::SceneRect::from_logical(Rect {
                x: 1800,
                y: 100,
                width: 110,
                height: 30,
            }),
            rgba: [255; 4],
            pointer_opaque: false,
        }];
        for (x, expected) in [(0, true), (1920, true), (3840, false), (-1920, false)] {
            let reason = drawn_only_by_broker(
                &[],
                &[],
                true,
                &dragged,
                &tracks,
                at,
                Some((&art, display(x))),
                &|_, _| false,
            );
            assert_eq!(reason.is_some(), expected, "display {x}");
        }
        let landed = GpuScene {
            scene_presentations: vec![ScenePresentation {
                translation: [0, 0],
                ..flying.scene_presentations[0].clone()
            }],
            ..GpuScene::default()
        };
        assert_eq!(
            drawn_only_by_broker(&[], &[], true, &landed, &tracks, at, None, &|_, _| false),
            None
        );
    }

    #[test]
    fn clients_are_offered_first_what_both_renderers_import() {
        use seeddesk_core::renderer_protocol::TransportKind;
        let broker = [
            (XB24, 0),
            (XB24, BLOCK_LINEAR),
            (XB24, COMPRESSED_BLOCK_LINEAR),
            (
                XB24,
                u64::from(smithay::backend::allocator::Modifier::Invalid),
            ),
        ];
        let caps = daemon_caps(
            TransportKind::DmaBufSyncFile,
            &[
                (XB24, 0, 1, Some(false)),
                (XB24, BLOCK_LINEAR, 1, Some(true)),
                (
                    XB24,
                    u64::from(smithay::backend::allocator::Modifier::Invalid),
                    1,
                    Some(true),
                ),
                (0x3432_5241, 0, 1, Some(true)),
            ],
        );
        assert_eq!(
            daemon_importable_client_formats(&caps, &broker),
            [(XB24, BLOCK_LINEAR)]
        );
        assert!(daemon_importable_client_formats(
            &daemon_caps(
                TransportKind::MemfdShm,
                &[(XB24, BLOCK_LINEAR, 1, Some(true))]
            ),
            &broker
        )
        .is_empty());
        let offer = DmabufOffer::new(
            7,
            broker
                .iter()
                .map(|&(code, modifier)| smithay::backend::allocator::Format {
                    code: smithay::backend::allocator::Fourcc::try_from(code).unwrap(),
                    modifier: smithay::backend::allocator::Modifier::from(modifier),
                }),
        )
        .unwrap()
        .preferring([(XB24, BLOCK_LINEAR), (0x3432_5241, 0)]);
        assert_eq!(offer.preferred, [(XB24, BLOCK_LINEAR)]);
    }

    #[test]
    fn a_cursor_denser_than_its_display_is_resampled_for_the_plane() {
        let mut pixels = Vec::new();
        for _ in 0..64 {
            for x in 0..64_u32 {
                let value = if x < 32 { 0 } else { 255 };
                pixels.extend_from_slice(&[value, value, value, 255]);
            }
        }
        let same = plane_cursor_image((64, 64, pixels.clone()), (64, 64));
        assert_eq!(same, (64, 64, pixels.clone()));
        let (width, height, shown) = plane_cursor_image((64, 64, pixels), (56, 56));
        assert_eq!((width, height, shown.len()), (56, 56, 56 * 56 * 4));
        let pixel = |x: usize, y: usize| &shown[(y * 56 + x) * 4..][..4];
        assert_eq!(pixel(0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel(55, 55), [255, 255, 255, 255]);
        assert_eq!(pixel(20, 30), [0, 0, 0, 255]);
        assert_eq!(
            plane_cursor_image((64, 64, Vec::new()), (56, 56)),
            (56, 56, Vec::new())
        );
    }

    #[test]
    fn only_a_display_whose_commit_waits_on_the_render_done_fence_scans_out_daemon_frames() {
        assert!(daemon_frames_wait_on_glass(false, true));
        assert!(!daemon_frames_wait_on_glass(false, false));
        assert!(!daemon_frames_wait_on_glass(true, true));
        assert!(!daemon_frames_wait_on_glass(true, false));
    }

    #[test]
    fn a_frame_that_repeats_what_is_shown_flips_the_displayed_slot() {
        assert_eq!(slot_to_flip::<()>(Some(1), true, 1, None), (1, None));
        assert_eq!(slot_to_flip(Some(1), true, 2, Some(())), (1, None));
        assert_eq!(slot_to_flip(Some(1), false, 2, Some(())), (2, Some(())));
        assert_eq!(slot_to_flip(None, true, 2, Some(())), (2, Some(())));
        assert_eq!(slot_to_flip(Some(1), true, 1, Some(())), (1, Some(())));
    }

    #[test]
    fn a_render_node_of_the_scanout_gpu_is_not_foreign() {
        let card1_render = libc::makedev(226, 128);
        let other_gpu_render = libc::makedev(226, 129);
        assert!(!render_node_is_foreign(
            Some(card1_render),
            Some(card1_render)
        ));
        assert!(render_node_is_foreign(
            Some(card1_render),
            Some(other_gpu_render)
        ));
        assert!(render_node_is_foreign(None, Some(other_gpu_render)));
        assert!(!render_node_is_foreign(Some(card1_render), None));
        assert!(!render_node_is_foreign(None, None));
    }

    #[test]
    fn the_render_daemon_drives_only_kms_displays_once_their_swapchain_scans_out() {
        const { assert!(RENDER_DAEMON_KMS_SCANOUT_WIRED) };
        assert!(render_daemon_kms_scanout_wired());
        assert!(!render_daemon_drives_output(false, true));
        assert!(!render_daemon_drives_output(true, false));
        assert!(render_daemon_drives_output(true, true));
        {
            let _wired = override_render_daemon_kms_scanout(true);
            assert!(render_daemon_kms_scanout_wired());
            {
                let _unwired = override_render_daemon_kms_scanout(false);
                assert!(!render_daemon_kms_scanout_wired());
            }
            assert!(render_daemon_kms_scanout_wired());
        }
        assert!(render_daemon_kms_scanout_wired());
    }

    #[test]
    fn a_double_buffered_client_gets_a_distinct_buffer_id_for_every_commit() {
        let surface_id = 0x0000_0003_0000_0011;
        let commits = [(0, 20), (1, 21), (2, 20), (3, 21)];
        let ids: std::collections::BTreeSet<u64> = commits
            .iter()
            .map(|&(commit, buffer)| client_buffer_cache_id(surface_id, commit, buffer))
            .collect();
        assert_eq!(ids.len(), commits.len());
        assert!(!ids.contains(&0));
        assert_eq!(
            client_buffer_cache_id(surface_id, 1, 21),
            client_buffer_cache_id(surface_id, 1, 21)
        );
        assert_ne!(
            client_buffer_cache_id(surface_id, 1, 21),
            client_buffer_cache_id(surface_id + 1, 1, 21)
        );
    }

    #[test]
    fn raster_resource_ids_match_the_desktop_scene_fnv1a_names() {
        assert_eq!(raster_resource_id(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(raster_resource_id("a"), 0xaf63_dc4c_8601_ec8c);
        assert_ne!(raster_resource_id("wallpaper"), raster_resource_id("icon"));
    }

    #[test]
    fn placement_transforms_route_deform_and_theme_effects_to_daemon_and_refuse_unsupported() {
        let identity = placement_transform(None, true, true).unwrap();
        assert_eq!(identity, PlacementPresentation::IDENTITY);
        assert_eq!(
            identity.transform.bounds((10.0, 20.0), (300.0, 200.0)),
            [10.0, 20.0, 300.0, 200.0]
        );
        let mut visual = crate::desktop_protocol::WindowVisualTransform {
            window: 7,
            opacity: 500,
            scale: [500, 500],
            pivot: [100 * 1024, 100 * 1024],
            translation: [10 * 1024, 0],
            effect: None,
            track: None,
            deform: None,
            catch: None,
            toward: None,
        };
        let halved = placement_transform(Some(&visual), true, true)
            .unwrap()
            .transform;
        assert_eq!(halved.opacity, 0.5);
        assert_eq!(
            halved.bounds((100.0, 100.0), (200.0, 100.0)),
            [110.0, 100.0, 100.0, 50.0]
        );
        assert_eq!(
            halved.bounds((0.0, 0.0), (10.0, 10.0)),
            [60.0, 50.0, 5.0, 5.0]
        );

        // An empty WindowEffect (neither material nor morph) is rejected.
        let empty_effect = crate::desktop_protocol::WindowEffect {
            progress: 500,
            frame: [0, 0, 200 * 1024, 100 * 1024],
            time_ms: 420,
            material: None,
            morph: None,
        };
        visual.effect = Some(empty_effect.clone());
        for supported in [true, false] {
            assert_eq!(
                placement_transform(Some(&visual), supported, supported),
                Err(BrokerFrameReason::WindowEffect)
            );
        }

        // Morph-only WindowEffect routes directly to the daemon on every daemon minor with NO
        // SurfaceWindowEffect and NO BrokerFrameReason::WindowEffect.
        visual.effect = Some(crate::desktop_protocol::WindowEffect {
            progress: 250, // holding
            morph: Some(crate::desktop_protocol::WindowMorphCrop {
                reach: [512, 1024],
                stagger: [0, 0],
            }),
            ..empty_effect.clone()
        });
        for supported in [true, false] {
            let morph_only = placement_transform(Some(&visual), supported, supported).unwrap();
            assert!(morph_only.effect.is_none());
            let (clip, holding) = morph_only.morph.expect("morph clip");
            assert!(holding);
            // raw_crop is [0, 0, 100, 100], mapped via scale=0.5 pivot=(100,100) tx=(10,0):
            // x0 = 100 + (0 - 100)*0.5 + 10 = 60, y0 = 100 + (0 - 100)*0.5 = 50, size = [50, 50].
            assert_eq!(clip, [60.0, 50.0, 50.0, 50.0]);
        }

        // Morph + material routes both clip and decoded `shown` progress to the daemon.
        let mat = crate::desktop_protocol::WindowEffectMaterial {
            shader: 0x5eb5_0000_0000_0042,
            uniforms: std::array::from_fn(|slot| slot as i32 * 512),
            margin: Some([20 * 1024, 191 * 1024, 20 * 1024, 0]),
            reads_backdrop: true,
            quality_cost: 64,
        };
        visual.effect = Some(crate::desktop_protocol::WindowEffect {
            progress: 750, // travelling, shown = 0.5
            material: Some(mat.clone()),
            morph: Some(crate::desktop_protocol::WindowMorphCrop {
                reach: [512, 1024],
                stagger: [0, 0],
            }),
            ..empty_effect.clone()
        });
        let morph_and_mat = placement_transform(Some(&visual), true, true).unwrap();
        let (eff_m, _) = morph_and_mat.effect.expect("morph+material shader");
        assert!((eff_m.progress - 0.5).abs() < 1e-6);
        // Surface-local `morph_reach` is projected per placed surface in `push_placement_group`
        // once surface `bounds` are known, never forwarded raw in `effect.frame` coordinates.
        assert_eq!(eff_m.morph_reach, None);
        let (clip_m, holding_m) = morph_and_mat.morph.expect("morph+material clip");
        assert!(!holding_m);
        // cur_reach_x = mix(0.5, 1.0, 0.5) = 0.75 -> raw_crop w = 150 -> scaled w = 75.
        assert_eq!(clip_m, [60.0, 50.0, 75.0, 50.0]);

        visual.effect = Some(crate::desktop_protocol::WindowEffect {
            material: Some(mat),
            ..empty_effect
        });
        assert_eq!(
            placement_transform(Some(&visual), false, false),
            Err(BrokerFrameReason::WindowEffect)
        );
        let routed_effect = placement_transform(Some(&visual), true, true).unwrap();
        let (eff, eff_frame) = routed_effect.effect.expect("daemon window effect");
        assert_eq!(eff.morph_reach, None);
        assert_eq!(
            eff.shader,
            seeddesk_core::renderer_protocol::SurfaceWindowEffectShader::Custom(
                0x5eb5_0000_0000_0042
            )
        );
        // All sixteen uniforms are the theme's, the last four among them.
        assert_eq!(eff.uniforms, std::array::from_fn(|slot| slot as f32 * 0.5));
        assert_eq!(eff.margin, [20.0, 191.0, 20.0, 0.0]);
        assert!(eff.reads_backdrop);
        assert_eq!(eff.quality_cost, 64);
        assert!((eff.progress - 0.5).abs() < 1e-6);
        assert_eq!(eff.time_ms, Some(420));
        assert_eq!(eff_frame, [0.0, 0.0, 200.0, 100.0]);

        // Pleated lattice deformation routes directly to the daemon when supported, and falls back
        // on older daemons.
        let pleat_deform = crate::desktop_protocol::Deformation {
            lattice: [5, 2],
            frame: [0, 0, 200 * 1024, 100 * 1024],
            smooth: false,
            keeps_input: false,
            step_micros: 40_000,
            frames: vec![crate::desktop_protocol::DeformationFrame {
                offsets: vec![[0, 0]; 10],
                shade: vec![0, 500, -400, 500, 0, 0, 500, -400, 500, 0],
            }],
        };
        visual.deform = Some(pleat_deform.clone());
        // A bent window keeps its effect: both go to a daemon that draws them together, and
        // neither to one that would refuse the pair.
        let combined = placement_transform(Some(&visual), true, true).unwrap();
        assert_eq!(combined.deform, Some(&pleat_deform));
        assert_eq!(combined.effect, Some((eff, eff_frame)));
        assert_eq!(combined.transform, halved);
        for supports_surface_effects in [true, false] {
            assert_eq!(
                placement_transform(Some(&visual), supports_surface_effects, false),
                Err(BrokerFrameReason::WindowEffect)
            );
        }
        // Half of a combination the daemon cannot express names that half.
        let mut broken = visual.clone();
        broken.deform.as_mut().unwrap().frames.clear();
        assert_eq!(
            placement_transform(Some(&broken), true, true),
            Err(BrokerFrameReason::WindowDeform)
        );
        for spoil in [
            (|effect| effect.material = None) as fn(&mut crate::desktop_protocol::WindowEffect),
            |effect| effect.frame[2] = 0,
        ] {
            let mut broken = visual.clone();
            spoil(broken.effect.as_mut().unwrap());
            assert_eq!(
                placement_transform(Some(&broken), true, true),
                Err(BrokerFrameReason::WindowEffect)
            );
        }
        visual.effect = None;
        assert_eq!(
            placement_transform(Some(&visual), true, false).map(|routed| routed.deform),
            Ok(Some(&pleat_deform)),
            "a daemon that cannot combine them still draws a bend alone"
        );
        assert_eq!(
            placement_transform(Some(&visual), false, false),
            Err(BrokerFrameReason::WindowDeform)
        );
        let routed_deform = placement_transform(Some(&visual), true, true).unwrap();
        assert_eq!(routed_deform.deform, Some(&pleat_deform));

        // Displacements exceeding MAX_SURFACE_DEFORM_EXTENT (8192 px) return None so outputs.rs
        // falls back cleanly to BrokerFrameReason::WindowDeform instead of snapping unbent.
        let bounds = [0.0, 0.0, 200.0, 100.0];
        assert!(placement_surface_deform(
            &pleat_deform,
            PlacementTransform::IDENTITY,
            bounds,
            bounds,
            bounds,
        )
        .is_some());
        let mut oversized = pleat_deform;
        oversized.frames[0].offsets[1] = [9000 * 1024, 0];
        assert!(placement_surface_deform(
            &oversized,
            PlacementTransform::IDENTITY,
            bounds,
            bounds,
            bounds,
        )
        .is_none());
    }

    #[test]
    fn morph_clip_omits_redundant_crop_and_expands_for_effect_margins() {
        let bounds = [100.0, 80.0, 400.0, 300.0];
        let margin_effect = seeddesk_core::renderer_protocol::SurfaceWindowEffect {
            shader: seeddesk_core::renderer_protocol::SurfaceWindowEffectShader::Custom(42),
            uniforms: [0.0; 16],
            progress: 0.5,
            time_ms: Some(100),
            margin: [12.0, 24.0, 16.0, 8.0],
            unscaled_size: None,
            morph_reach: Some([0.5, 0.75]),
            reads_backdrop: false,
            quality_cost: 1,
            frame: None,
        };
        let zero_margin_effect = seeddesk_core::renderer_protocol::SurfaceWindowEffect {
            margin: [0.0; 4],
            ..margin_effect.clone()
        };

        // Containing morph_clip (within 0.5 px) is omitted so effect margins are never cut off.
        assert_eq!(
            effective_morph_clip(
                Some([100.4, 80.4, 399.3, 299.3]),
                bounds,
                Some(&margin_effect),
                [1.0, 1.0]
            ),
            None
        );
        assert_eq!(
            effective_morph_clip(Some([90.0, 60.0, 500.0, 400.0]), bounds, None, [1.0, 1.0]),
            None
        );

        // Active morph crop with no effect or zero margin stays strictly cropped.
        let active_crop = [100.0, 80.0, 200.0, 225.0];
        assert_eq!(
            effective_morph_clip(Some(active_crop), bounds, None, [1.0, 1.0]),
            Some(active_crop)
        );
        assert_eq!(
            effective_morph_clip(
                Some(active_crop),
                bounds,
                Some(&zero_margin_effect),
                [1.0, 1.0]
            ),
            Some(active_crop)
        );

        // Active morph crop with non-zero margin expands outward by scaled [left, top, right, bottom].
        assert_eq!(
            effective_morph_clip(Some(active_crop), bounds, Some(&margin_effect), [0.5, 2.0]),
            Some([94.0, 32.0, 214.0, 289.0])
        );
        // Intersecting the expanded clip with an outer group clip still enforces output/parent clipping.
        let group_clip = [98.0, 40.0, 300.0, 200.0];
        let expanded =
            effective_morph_clip(Some(active_crop), bounds, Some(&margin_effect), [0.5, 2.0])
                .unwrap();
        assert_eq!(
            intersect_f32_rects(group_clip, expanded),
            [98.0, 40.0, 210.0, 200.0]
        );
    }

    #[test]
    fn surface_morph_reach_projects_clip_into_surface_bounds() {
        // 1. Pre-redraw morph: old 400px client inside 600px outer frame at cur_reach.x = 0.75
        //    gives morph_clip width 450px, covering 100% of client bounds -> None (no crop).
        let client = [100.0, 100.0, 400.0, 300.0];
        let pre_redraw_clip = [100.0, 68.0, 450.0, 432.0];
        assert_eq!(surface_morph_reach(Some(pre_redraw_clip), client), None);
        assert_eq!(surface_morph_reach(None, client), None);
        // Exact full coverage (including fractional coordinates) also returns None.
        let fractional_client = [100.3, 80.7, 400.0, 300.0];
        assert_eq!(
            surface_morph_reach(Some(fractional_client), fractional_client),
            None
        );

        // 2. SSD window with 32px titlebar (frame = [100, 68, 400, 332], bounds = [100, 100, 400, 300]):
        //    at cur_reach = [0.75, 0.5], morph_clip bottom is 68 + 332 * 0.5 = 234 ->
        //    surface_reach.y = (332 * 0.5 - 32) / 300 = 134 / 300, matching morph_clip bottom exactly.
        let ssd_clip = [100.0, 68.0, 400.0 * 0.75, 332.0 * 0.5];
        let [rx, ry] = surface_morph_reach(Some(ssd_clip), client).expect("cropped reach");
        assert!((rx - 0.75).abs() < 1e-6);
        let expected_ry = (332.0_f32 * 0.5 - 32.0) / 300.0;
        assert!((ry - expected_ry).abs() < 1e-6);
        assert!(((client[0] + client[2] * rx) - (ssd_clip[0] + ssd_clip[2])).abs() < 1e-4);
        assert!(((client[1] + client[3] * ry) - (ssd_clip[1] + ssd_clip[3])).abs() < 1e-4);

        // 3. SSD window while morph_clip bottom is still inside the 32px titlebar above bounds.y:
        //    surface_reach.y clamps cleanly to 0.0.
        let titlebar_only_clip = [100.0, 68.0, 400.0, 20.0];
        assert_eq!(
            surface_morph_reach(Some(titlebar_only_clip), client),
            Some([1.0, 0.0])
        );

        // 4. Scaled + translated PlacementTransform preserves exact subpixel reach agreement.
        let scaled = PlacementTransform {
            opacity: 1.0,
            factor: [0.5, 0.5],
            pivot: [100.0, 100.0],
            translation: [10.0, 0.0],
        };
        let scaled_bounds = scaled.bounds((100.0, 100.0), (400.0, 300.0));
        let scaled_clip = scaled.bounds((100.0, 68.0), (400.0 * 0.75, 332.0 * 0.5));
        let [srx, sry] =
            surface_morph_reach(Some(scaled_clip), scaled_bounds).expect("scaled reach");
        assert!((srx - 0.75).abs() < 1e-6);
        assert!((sry - expected_ry).abs() < 1e-6);
        assert!(
            ((scaled_bounds[0] + scaled_bounds[2] * srx) - (scaled_clip[0] + scaled_clip[2])).abs()
                < 1e-4
        );
        assert!(
            ((scaled_bounds[1] + scaled_bounds[3] * sry) - (scaled_clip[1] + scaled_clip[3])).abs()
                < 1e-4
        );
    }

    fn display(x: i32) -> Rect {
        Rect {
            x,
            y: 0,
            width: 1920,
            height: 1080,
        }
    }

    #[test]
    fn only_a_refused_test_latches_the_daemon_swapchain() {
        use smithay::backend::drm::DrmError;
        let crtc: crtc::Handle = smithay::reexports::drm::control::from_u32(41).unwrap();
        for errno in [
            libc::EACCES,
            libc::EPERM,
            libc::EBUSY,
            libc::EINTR,
            libc::EAGAIN,
        ] {
            assert!(transient_drm_errno(Some(errno)), "errno {errno}");
        }
        assert!(!transient_drm_errno(Some(libc::EINVAL)));
        assert!(!transient_drm_errno(Some(libc::ERANGE)));
        assert!(!transient_drm_errno(None));

        let mut state = DaemonScanoutState::default();
        for transient in [
            daemon_test_failure(&DrmError::DeviceInactive),
            daemon_queue_failure(&DrmError::DeviceInactive),
            daemon_queue_failure(&DrmError::NoPlane),
        ] {
            assert!(matches!(transient, DaemonFlipFailure::Transient(_)));
            latch_daemon_flip_failure(&mut state, &transient, Some(7));
            assert_eq!(state.failed_generation, None);
        }

        for refused in [
            daemon_test_failure(&DrmError::NoPlane),
            daemon_queue_failure(&DrmError::TestFailed(crtc)),
        ] {
            assert!(matches!(refused, DaemonFlipFailure::Refused(_)));
            state.failed_generation = None;
            latch_daemon_flip_failure(&mut state, &refused, Some(7));
            assert_eq!(state.failed_generation, Some(7));
        }

        state.tested_generation = Some(7);
        state.forget_scanout_proofs();
        assert_eq!(state.failed_generation, None);
        assert_eq!(state.tested_generation, None);
    }

    #[test]
    fn only_a_flip_that_showed_the_daemon_s_frame_counts_as_one() {
        use smithay::output::{Output, PhysicalProperties, Subpixel};
        let output = Output::new(
            "DP-2".to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "SeedDesk".to_owned(),
                model: "test".to_owned(),
            },
        );
        let recorder = performance::Recorder::new();
        let mut state = DaemonScanoutState::default();
        let flips = || {
            recorder
                .take()
                .report()
                .outputs
                .get("card1_dp_2.daemon_page_flips")
                .map(|tally| tally.count)
        };

        // The broker's own frame flips with nothing of the daemon's pending.
        assert!(take_completed_daemon_flip(&mut state, "card1_dp_2", &recorder).is_none());
        assert_eq!(flips(), None);

        state.pending = Some(PendingDaemonFlip {
            slot: 2,
            submission: rendering::collect_output_presentation(
                &output,
                &[],
                &[],
                None,
                None,
                &RenderElementStates::default(),
            ),
        });
        // Queued is not shown: only the completed flip counts, and only once.
        assert_eq!(flips(), None);
        let flip = take_completed_daemon_flip(&mut state, "card1_dp_2", &recorder);
        assert_eq!(flip.map(|flip| flip.slot), Some(2));
        assert!(take_completed_daemon_flip(&mut state, "card1_dp_2", &recorder).is_none());
        assert_eq!(flips(), Some(1));
    }

    #[test]
    fn a_refusal_of_only_the_pointer_on_the_cursor_plane_latches_nothing() {
        let refused = || DaemonFlipFailure::Refused(anyhow!("test refused"));
        let mut state = DaemonScanoutState::default();

        let mut retried = false;
        let failure = cursor_plane_test_refusal(refused(), true, || {
            retried = true;
            true
        });
        assert!(retried);
        assert!(matches!(failure, DaemonFlipFailure::Transient(_)));
        latch_daemon_flip_failure(&mut state, &failure, Some(3));
        assert_eq!(state.failed_generation, None);

        let failure = cursor_plane_test_refusal(refused(), true, || false);
        assert!(matches!(failure, DaemonFlipFailure::Refused(_)));
        let failure = cursor_plane_test_refusal(refused(), false, || {
            panic!("retried a frame that showed no pointer")
        });
        assert!(matches!(failure, DaemonFlipFailure::Refused(_)));
        let failure =
            cursor_plane_test_refusal(DaemonFlipFailure::Transient(anyhow!("busy")), true, || {
                panic!("retested a failure of the moment")
            });
        assert!(matches!(failure, DaemonFlipFailure::Transient(_)));
        latch_daemon_flip_failure(&mut state, &refused(), Some(3));
        assert_eq!(state.failed_generation, Some(3));
    }

    #[test]
    fn placements_intersect_only_the_output_they_overlap() {
        let output = Rect {
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert!(placement_intersects([1900.0, 10.0, 40.0, 40.0], output));
        assert!(!placement_intersects([0.0, 0.0, 1920.0, 1080.0], output));
        assert!(!placement_intersects([2000.0, 10.0, 0.0, 40.0], output));
    }
}

#[cfg(test)]
mod theme_bundle_reference_tests {
    use super::{asset_theme_reference, is_full_commit};

    #[test]
    fn only_a_safe_repository_and_theme_id_resolve_to_a_bundle_folder() {
        assert_eq!(
            asset_theme_reference("repository:our-apps:neon"),
            Some(("our-apps", "neon"))
        );
        assert_eq!(
            asset_theme_reference("repository:team.tools_2:dusk-2"),
            Some(("team.tools_2", "dusk-2"))
        );
        for refused in [
            "paper",
            "repository:",
            "repository:demo",
            "repository::neon",
            "repository:demo:",
            "repository:seeddesk:neon",
            "repository:..:neon",
            "repository:demo:..",
            "repository:demo:.hidden",
            "repository:demo:a/b",
            "repository:Demo:neon",
            "repository:demo:neon:extra",
        ] {
            assert_eq!(asset_theme_reference(refused), None, "{refused}");
        }
        let long = format!("repository:{}:neon", "a".repeat(65));
        assert_eq!(asset_theme_reference(&long), None);
    }

    #[test]
    fn only_a_full_lowercase_commit_names_a_bundle() {
        assert!(is_full_commit(&"0123456789abcdef".repeat(3)[..40]));
        assert!(!is_full_commit(&"0123456789ABCDEF".repeat(3)[..40]));
        assert!(!is_full_commit("0123456"));
        assert!(!is_full_commit(&"g".repeat(40)));
    }
}

#[cfg(test)]
mod daemon_cursor_effect_tests {
    /// A full-screen effect moves what the cursor plane points at only where it bulges the
    /// picture by a curvature above nothing, or where the curvature cannot be read.
    #[test]
    fn only_a_curved_bulge_bends_what_the_daemon_cursor_plane_points_at() {
        use super::effect_bends_cursor_geometry;
        use crate::generation_primitives::builders::full_screen_effect;
        const BULGE: &str = "vec2 crt_bulge(vec2 uv) {\n    vec2 centred = uv - 0.5;\n    \
            centred *= (1.0 + theme_parameters[0].x * dot(centred, centred));\n    \
            return centred + 0.5;\n}\n";
        let mut parameters = [0; 16];
        assert!(!effect_bends_cursor_geometry(&full_screen_effect(
            String::from("void main() {}"),
            parameters
        )));
        assert!(!effect_bends_cursor_geometry(&full_screen_effect(
            BULGE.to_owned(),
            parameters
        )));
        parameters[0] = 205;
        assert!(effect_bends_cursor_geometry(&full_screen_effect(
            BULGE.to_owned(),
            parameters
        )));
        let unreadable = BULGE.replace("theme_parameters[", "theme_values[");
        assert!(effect_bends_cursor_geometry(&full_screen_effect(
            unreadable, [0; 16]
        )));
    }

    #[test]
    fn legacy_external_themes_route_to_broker_while_migrated_bundles_stay_on_daemon() {
        use super::legacy_theme_requires_broker;
        use crate::desktop_protocol::{DesktopAppearance, ScenePlane};
        use crate::generation_primitives::builders::{background_program, full_screen_effect};

        // Migrated Theme Bundle 2.0 themes emit neither legacy `background_program` nor legacy
        // `effect`, so they stay 100% on daemon frames.
        let migrated = DesktopAppearance::default();
        assert!(!legacy_theme_requires_broker(&migrated, false));

        // Legacy external theme declaring a legacy `background_program` routes to the broker GLES
        // path (`BrokerFrameReason::Theme`) unless effects are disabled or on an exclusive plane.
        let mut legacy_bg = DesktopAppearance::default();
        legacy_bg.gpu_scene.background_program = Some(background_program(
            String::from("void main() {}"),
            [0; 16],
            100,
        ));
        assert!(legacy_theme_requires_broker(&legacy_bg, false));
        assert!(!legacy_theme_requires_broker(&legacy_bg, true));
        legacy_bg.scene_plane = ScenePlane::Exclusive;
        assert!(!legacy_theme_requires_broker(&legacy_bg, false));

        // Legacy external theme declaring a legacy `effect` also routes to the broker GLES path.
        let mut legacy_effect = DesktopAppearance::default();
        legacy_effect.gpu_scene.effect =
            Some(full_screen_effect(String::from("void main() {}"), [0; 16]));
        assert!(legacy_theme_requires_broker(&legacy_effect, false));
        assert!(!legacy_theme_requires_broker(&legacy_effect, true));
    }

    #[test]
    fn daemon_background_allowed_handles_mixed_bundle_and_legacy_themes() {
        use super::daemon_background_allowed_for_reason;
        use crate::desktop_protocol::{DesktopAppearance, ScenePlane};
        use crate::generation_primitives::builders::{background_program, full_screen_effect};
        use crate::performance::BrokerFrameReason;

        // Case (a): Mixed bundle desktop layers + legacy `effect` (no `background_program`)
        // routes to `BrokerFrameReason::Theme`; daemon background stays allowed so bundle
        // desktop layers still render behind the broker's legacy screen effect.
        let mut legacy_effect_only = DesktopAppearance::default();
        legacy_effect_only.gpu_scene.effect =
            Some(full_screen_effect(String::from("void main() {}"), [0; 16]));
        assert!(daemon_background_allowed_for_reason(
            BrokerFrameReason::Theme,
            &legacy_effect_only,
            false,
        ));
        assert!(!daemon_background_allowed_for_reason(
            BrokerFrameReason::Theme,
            &legacy_effect_only,
            true,
        ));

        // Case (b): Theme with legacy `background_program` (with or without bundle layers):
        // daemon background is refused even for `stands_behind` reasons like `Magnified` or
        // `BrokerNotice` so the broker draws `background_program` instead of replacing it.
        let mut legacy_bg = DesktopAppearance::default();
        legacy_bg.gpu_scene.background_program = Some(background_program(
            String::from("void main() {}"),
            [0; 16],
            100,
        ));
        for reason in [
            BrokerFrameReason::Magnified,
            BrokerFrameReason::BrokerNotice,
            BrokerFrameReason::NoCursorPlane,
            BrokerFrameReason::NoFence,
            BrokerFrameReason::Theme,
        ] {
            assert!(
                !daemon_background_allowed_for_reason(reason, &legacy_bg, false),
                "legacy background_program must refuse daemon background for {reason:?}"
            );
        }

        // Exclusive plane always refuses daemon background.
        legacy_effect_only.scene_plane = ScenePlane::Exclusive;
        assert!(!daemon_background_allowed_for_reason(
            BrokerFrameReason::Theme,
            &legacy_effect_only,
            false,
        ));
        assert!(!daemon_background_allowed_for_reason(
            BrokerFrameReason::Magnified,
            &legacy_effect_only,
            false,
        ));
    }
}

/// Whether the render daemon may supply its `background_only` layer behind a broker-drawn frame
/// for `reason`. Refuses on the exclusive plane and whenever a legacy `background_program` is
/// present (so the broker keeps drawing the legacy wallpaper instead of hiding it under a plain
/// daemon layer). Allows `BrokerFrameReason::Theme` when `background_program` is absent, meaning
/// only a legacy full-screen `effect` triggered broker rendering and the theme's bundle desktop
/// layers still render behind it.
fn daemon_background_allowed_for_reason(
    reason: BrokerFrameReason,
    appearance: &crate::desktop_protocol::DesktopAppearance,
    effects_disabled: bool,
) -> bool {
    if appearance.scene_plane == ScenePlane::Exclusive {
        return false;
    }
    if appearance.gpu_scene.background_program.is_some() {
        return false;
    }
    rendering::daemon_background::stands_behind(reason)
        || (reason == BrokerFrameReason::Theme
            && !effects_disabled
            && appearance.gpu_scene.effect.is_some())
}

#[cfg(test)]
mod render_daemon_theme_bundle_tests {
    use super::{resolve_render_daemon_theme_bundle, theme_repository_listing};
    use crate::compositor::{
        ListedRepositories, ListedRepository, RepositoryListing, RepositoryTrust,
        ThemeRepositoryListing,
    };
    use crate::desktop_protocol::ActiveThemeHint;
    use seeddesk_core::renderer_protocol::{
        asset_theme_bundle_dir, ThemeBundleTrustMode, ASSET_THEME_BUNDLE_MANIFEST_FILE,
    };
    use std::path::Path;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER_COMMIT: &str = "fedcba9876543210fedcba9876543210fedcba98";

    fn hint(reference: &str, preview: bool) -> ActiveThemeHint {
        ActiveThemeHint {
            reference: reference.to_owned(),
            commit: reference
                .starts_with("repository:")
                .then(|| COMMIT.to_owned()),
            preview,
            ..ActiveThemeHint::default()
        }
    }

    fn listed(trust: Option<RepositoryTrust>) -> RepositoryListing {
        RepositoryListing::Listed(ListedRepositories {
            package_grants: Default::default(),
            desktop_grants: Default::default(),
            repositories: trust
                .map(|trust| {
                    (
                        "demo".to_owned(),
                        ListedRepository {
                            trust,
                            approved_commit: None,
                        },
                    )
                })
                .into_iter()
                .collect(),
            approvals: Some(Default::default()),
        })
    }

    fn external_recorded(approved: Option<&str>, recorded: Option<&str>) -> RepositoryListing {
        use seeddesk_asset_approvals::{Approvals, ApprovedRepository, RepositoryName, RiskLevel};
        let record = |commit: &str| {
            ApprovedRepository::new(
                commit,
                RiskLevel::IsolatedOffline,
                Default::default(),
                ["neon".to_owned(), "plain".to_owned()].into(),
                1,
            )
            .unwrap()
            .with_theme_modules([("neon".to_owned(), "ab".repeat(32))].into())
            .unwrap()
        };
        RepositoryListing::Listed(ListedRepositories {
            package_grants: Default::default(),
            desktop_grants: Default::default(),
            repositories: [("demo".to_owned(), ListedRepository::external(approved))]
                .into_iter()
                .collect(),
            approvals: Some(Approvals {
                repositories: recorded
                    .map(|commit| (RepositoryName::parse("demo").unwrap(), record(commit)))
                    .into_iter()
                    .collect(),
            }),
        })
    }

    fn external_sighted(approved: Option<&str>, sighted: &[&str]) -> RepositoryListing {
        let RepositoryListing::Listed(mut listed) = external(approved) else {
            unreachable!("a list");
        };
        let approvals = listed.approvals.take().unwrap();
        let sight =
            seeddesk_asset_approvals::ThemeSight::of(&seeddesk_asset_approvals::Approvals {
                repositories: approvals
                    .repositories
                    .iter()
                    .map(|(name, record)| {
                        let mut record = record.clone();
                        record.theme_sight =
                            sighted.iter().map(|&theme| theme.to_owned()).collect();
                        (name.clone(), record)
                    })
                    .collect(),
            });
        listed.approvals = Some(approvals.with_theme_sight(&sight));
        RepositoryListing::Listed(listed)
    }

    fn external(approved: Option<&str>) -> RepositoryListing {
        external_recorded(
            approved,
            approved.filter(|commit| seeddesk_asset_approvals::is_valid_commit(commit)),
        )
    }

    fn materialize(home: &Path, preview: bool) -> std::path::PathBuf {
        let dir = asset_theme_bundle_dir(home, "demo", "neon", COMMIT, preview);
        std::fs::create_dir_all(&dir).unwrap();
        seeddesk_atomic_file::write(dir.join(ASSET_THEME_BUNDLE_MANIFEST_FILE), b"{}").unwrap();
        dir
    }

    fn resolve(
        home: &Path,
        hint: Option<&ActiveThemeHint>,
        listing: &RepositoryListing,
    ) -> (String, Option<String>, ThemeBundleTrustMode) {
        let resolved = resolve_render_daemon_theme_bundle(
            home,
            hint,
            theme_repository_listing(listing, true, hint),
        );
        assert!(resolved.resolved_from(hint, &theme_repository_listing(listing, true, hint)));
        (
            resolved.theme_name,
            resolved.bundle_dir,
            resolved.trust_mode,
        )
    }

    fn original() -> (String, Option<String>, ThemeBundleTrustMode) {
        ("original".to_owned(), None, ThemeBundleTrustMode::Clear)
    }

    #[test]
    fn shipped_bundles_use_the_embedded_file_even_without_a_repository_watch() {
        use seeddesk_core::renderer_protocol::ThemeBundlePermissions;
        use seeddesk_ui::appearance::theme::SHIPPED;
        let home = tempfile::tempdir().unwrap();
        let path = home
            .path()
            .join(seeddesk_asset_approvals::theme_permissions::UNDER_HOME);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, "malformed").unwrap();
        let broken = RepositoryListing::read(home.path());
        for name in ["sci-fi", "kintsugi", "vitrail"] {
            let selected = hint(name, false);
            let theme = SHIPPED.iter().find(|theme| theme.name == name).unwrap();
            let expected = ThemeBundleTrustMode::BuiltInGranted {
                manifest_sha256: crate::digest::sha256(theme.file.as_bytes()),
                permissions: ThemeBundlePermissions {
                    read_pointer: true,
                    read_screen: false,
                    // Each bends windows in a module of its own.
                    run_module: true,
                    draw_overlay: true,
                    deform_windows: true,
                    link_controls: false,
                    react_to_windows: false,
                },
            };
            let active = resolve_render_daemon_theme_bundle(
                home.path(),
                Some(&selected),
                theme_repository_listing(&RepositoryListing::Unknown, false, Some(&selected)),
            );
            assert_eq!(active.trust_mode, expected);
            assert!(active.resolved_from(
                Some(&selected),
                &theme_repository_listing(&broken, true, Some(&selected))
            ));
            assert_eq!(
                resolve(home.path(), Some(&hint(name, true)), &broken),
                original()
            );
            assert_eq!(
                resolve(
                    home.path(),
                    Some(&hint(&format!("repository:demo:{name}"), true)),
                    &broken
                ),
                original()
            );
        }
    }

    #[test]
    fn a_repository_theme_draws_under_its_list_trust_and_anything_unvouched_draws_original() {
        let home = tempfile::tempdir().unwrap();
        let dir = materialize(home.path(), false);
        let dir = dir.to_str().unwrap().to_owned();
        let neon = hint("repository:demo:neon", false);
        assert_eq!(
            resolve(
                home.path(),
                Some(&neon),
                &listed(Some(RepositoryTrust::CoDev))
            ),
            (
                "repository:demo:neon".to_owned(),
                Some(dir.clone()),
                ThemeBundleTrustMode::AssetRepoExternal
            )
        );
        assert_eq!(
            resolve(
                home.path(),
                Some(&neon),
                &listed(Some(RepositoryTrust::External))
            ),
            (
                "repository:demo:neon".to_owned(),
                Some(dir.clone()),
                ThemeBundleTrustMode::AssetRepoExternal
            )
        );
        assert_eq!(
            resolve(home.path(), Some(&neon), &RepositoryListing::Unknown).2,
            ThemeBundleTrustMode::AssetRepoExternal
        );
        assert_eq!(resolve(home.path(), Some(&neon), &listed(None)), original());
        assert_eq!(resolve(home.path(), None, &listed(None)), original());
        assert_eq!(
            resolve(home.path(), Some(&hint("afterglow", false)), &listed(None)),
            ("afterglow".to_owned(), None, ThemeBundleTrustMode::BuiltIn),
            "afterglow ships a built-in Theme Bundle 2.0"
        );
        for bending in [
            "paper",
            "conversation-pit",
            "kohaku",
            "concertina",
            "sailcloth",
        ] {
            let file = seeddesk_ui::appearance::theme::SHIPPED
                .iter()
                .find(|theme| theme.name == bending)
                .unwrap()
                .file;
            assert_eq!(
                resolve(home.path(), Some(&hint(bending, false)), &listed(None)),
                (
                    bending.to_owned(),
                    None,
                    ThemeBundleTrustMode::BuiltInGranted {
                        manifest_sha256: crate::digest::sha256(file.as_bytes()),
                        permissions: seeddesk_core::renderer_protocol::ThemeBundlePermissions {
                            read_pointer: true,
                            run_module: true,
                            deform_windows: true,
                            ..Default::default()
                        },
                    }
                ),
                "{bending} runs the module that bends its windows, following the pointer"
            );
        }
        let preview = hint("repository:demo:neon", true);
        assert_eq!(
            resolve(home.path(), Some(&preview), &listed(None)),
            original()
        );
        materialize(home.path(), true);
        assert_eq!(
            resolve(home.path(), Some(&preview), &listed(None)).2,
            ThemeBundleTrustMode::AssetRepoExternal
        );
    }

    #[test]
    fn repository_approval_alone_does_not_authorize_a_theme_program() {
        use ThemeBundleTrustMode::AssetRepoExternal;
        let home = tempfile::tempdir().unwrap();
        let unreadable_record = {
            let RepositoryListing::Listed(listed) = external(Some(COMMIT)) else {
                unreachable!("a list");
            };
            RepositoryListing::Listed(ListedRepositories {
                approvals: None,
                ..listed
            })
        };
        for preview in [false, true] {
            materialize(home.path(), preview);
            let neon = hint("repository:demo:neon", preview);
            for (listing, expected) in [
                (external(Some(COMMIT)), Some(AssetRepoExternal)),
                (external(Some(OTHER_COMMIT)), Some(AssetRepoExternal)),
                (external(Some(&COMMIT[..10])), Some(AssetRepoExternal)),
                (external(Some("HEAD")), Some(AssetRepoExternal)),
                (external(Some("")), Some(AssetRepoExternal)),
                (external(None), Some(AssetRepoExternal)),
                (
                    external_recorded(Some(COMMIT), None),
                    Some(AssetRepoExternal),
                ),
                (
                    external_recorded(Some(COMMIT), Some(OTHER_COMMIT)),
                    Some(AssetRepoExternal),
                ),
                (
                    external_recorded(None, Some(COMMIT)),
                    Some(AssetRepoExternal),
                ),
                (unreadable_record.clone(), Some(AssetRepoExternal)),
                (
                    listed(Some(RepositoryTrust::CoDev)),
                    Some(AssetRepoExternal),
                ),
                (RepositoryListing::Unknown, Some(AssetRepoExternal)),
                (listed(None), preview.then_some(AssetRepoExternal)),
            ] {
                let (name, dir, mode) = resolve(home.path(), Some(&neon), &listing);
                match expected {
                    Some(expected) => {
                        assert_eq!(mode, expected, "preview: {preview}, {listing:?}");
                        assert_eq!(name, "repository:demo:neon");
                        assert!(dir.is_some());
                    }
                    None => assert_eq!((name, dir, mode), original(), "{listing:?}"),
                }
            }
            for commit in [OTHER_COMMIT, &COMMIT[..10], "HEAD", ""] {
                let mut moved = neon.clone();
                moved.commit = Some(commit.to_owned());
                let dir =
                    asset_theme_bundle_dir(home.path(), "demo", "neon", OTHER_COMMIT, preview);
                std::fs::create_dir_all(&dir).unwrap();
                seeddesk_atomic_file::write(dir.join(ASSET_THEME_BUNDLE_MANIFEST_FILE), b"{}")
                    .unwrap();
                let mode = resolve(home.path(), Some(&moved), &external(Some(COMMIT))).2;
                assert_eq!(mode.permissions(), Default::default(), "{commit:?}");
                assert_eq!(
                    mode == AssetRepoExternal,
                    commit == OTHER_COMMIT,
                    "{commit:?}"
                );
            }
        }
        let plain = hint("repository:demo:plain", false);
        let dir = asset_theme_bundle_dir(home.path(), "demo", "plain", COMMIT, false);
        std::fs::create_dir_all(&dir).unwrap();
        seeddesk_atomic_file::write(dir.join(ASSET_THEME_BUNDLE_MANIFEST_FILE), b"{}").unwrap();
        assert_eq!(
            resolve(home.path(), Some(&plain), &external(Some(COMMIT))).2,
            AssetRepoExternal
        );
        let neon = hint("repository:demo:neon", false);
        let listing = external(Some(COMMIT));
        let unwatched = resolve_render_daemon_theme_bundle(
            home.path(),
            Some(&neon),
            theme_repository_listing(&listing, false, Some(&neon)),
        );
        assert_eq!(unwatched.trust_mode, AssetRepoExternal);
        assert!(!unwatched.resolved_from(
            Some(&neon),
            &theme_repository_listing(&listing, true, Some(&neon))
        ));
    }

    #[test]
    fn legacy_sight_and_module_approvals_grant_no_individual_permissions() {
        use ThemeBundleTrustMode::AssetRepoExternal;
        let home = tempfile::tempdir().unwrap();
        for preview in [false, true] {
            materialize(home.path(), preview);
        }
        let plain_dir = asset_theme_bundle_dir(home.path(), "demo", "plain", COMMIT, false);
        std::fs::create_dir_all(&plain_dir).unwrap();
        seeddesk_atomic_file::write(plain_dir.join(ASSET_THEME_BUNDLE_MANIFEST_FILE), b"{}")
            .unwrap();
        let neon = hint("repository:demo:neon", false);
        let plain = hint("repository:demo:plain", false);
        let granted = external_sighted(Some(COMMIT), &["neon", "plain"]);
        for theme in [&neon, &plain] {
            assert_eq!(
                resolve(home.path(), Some(theme), &granted).2,
                AssetRepoExternal
            );
        }
        assert_eq!(
            resolve(
                home.path(),
                Some(&hint("repository:demo:neon", true)),
                &granted
            )
            .2,
            AssetRepoExternal
        );
        assert_eq!(
            resolve(
                home.path(),
                Some(&neon),
                &external_sighted(Some(OTHER_COMMIT), &["neon"])
            )
            .2,
            AssetRepoExternal
        );
        let unwatched = resolve_render_daemon_theme_bundle(
            home.path(),
            Some(&neon),
            theme_repository_listing(&granted, false, Some(&neon)),
        );
        assert_eq!(unwatched.trust_mode, AssetRepoExternal);
        for theme in [&neon, &plain] {
            let mode = resolve(home.path(), Some(theme), &granted).2;
            for minor in 0..seeddesk_core::renderer_protocol::RENDERER_REPOSITORY_PERMISSIONS_MINOR
            {
                assert_eq!(
                    mode.for_peer(minor),
                    ThemeBundleTrustMode::Clear,
                    "minor {minor}"
                );
            }
            assert_eq!(mode.permissions(), Default::default());
        }
    }

    #[test]
    fn a_changed_approval_resolves_the_active_themes_bundle_again() {
        let home = tempfile::tempdir().unwrap();
        materialize(home.path(), false);
        let neon = hint("repository:demo:neon", false);
        let approved = external(Some(COMMIT));
        let resolved = resolve_render_daemon_theme_bundle(
            home.path(),
            Some(&neon),
            theme_repository_listing(&approved, true, Some(&neon)),
        );
        let stands = |listing: &RepositoryListing| {
            resolved.resolved_from(
                Some(&neon),
                &theme_repository_listing(listing, true, Some(&neon)),
            )
        };
        assert!(stands(&external(Some(COMMIT))));
        for changed in [
            external(None),
            external(Some(OTHER_COMMIT)),
            listed(Some(RepositoryTrust::CoDev)),
            listed(None),
            RepositoryListing::Unknown,
        ] {
            assert!(!stands(&changed), "{changed:?}");
        }
    }

    #[test]
    fn a_linked_theme_manifest_is_never_followed() {
        let home = tempfile::tempdir().unwrap();
        let dir = materialize(home.path(), false);
        let manifest = dir.join(ASSET_THEME_BUNDLE_MANIFEST_FILE);
        let elsewhere = home.path().join("elsewhere.json");
        std::fs::rename(&manifest, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &manifest).unwrap();
        let neon = hint("repository:demo:neon", false);
        assert_eq!(
            resolve(
                home.path(),
                Some(&neon),
                &listed(Some(RepositoryTrust::CoDev))
            ),
            original()
        );
    }

    #[test]
    fn a_theme_folder_whose_path_is_not_utf8_draws_original() {
        use std::os::unix::ffi::OsStrExt;
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join(std::ffi::OsStr::from_bytes(b"home-\xff"));
        materialize(&home, false);
        let neon = hint("repository:demo:neon", false);
        assert_eq!(
            resolve(&home, Some(&neon), &listed(Some(RepositoryTrust::CoDev))),
            original()
        );
    }

    #[test]
    fn a_cached_bundle_stands_only_for_the_hint_and_list_it_was_resolved_from() {
        let home = tempfile::tempdir().unwrap();
        materialize(home.path(), false);
        let neon = hint("repository:demo:neon", false);
        let codev = listed(Some(RepositoryTrust::CoDev));
        let listing = theme_repository_listing(&codev, true, Some(&neon));
        assert_eq!(
            listing,
            ThemeRepositoryListing::Listed(RepositoryTrust::CoDev, None, None)
        );
        let resolved =
            resolve_render_daemon_theme_bundle(home.path(), Some(&neon), listing.clone());
        let contrast = ActiveThemeHint {
            high_contrast: true,
            reduce_motion: true,
            ..neon.clone()
        };
        assert!(resolved.resolved_from(Some(&contrast), &listing));
        assert!(!resolved.resolved_from(Some(&hint("repository:demo:neon", true)), &listing));
        assert!(!resolved.resolved_from(Some(&hint("sci-fi", false)), &listing));
        assert!(!resolved.resolved_from(None, &listing));
        let external = listed(Some(RepositoryTrust::External));
        assert!(!resolved.resolved_from(
            Some(&neon),
            &theme_repository_listing(&external, true, Some(&neon))
        ));
        assert_eq!(
            theme_repository_listing(&codev, true, Some(&hint("afterglow", false))),
            ThemeRepositoryListing::NotAsset
        );
        assert_eq!(
            theme_repository_listing(&RepositoryListing::Unknown, true, Some(&neon)),
            ThemeRepositoryListing::Unread
        );
        assert_eq!(
            theme_repository_listing(&listed(None), true, Some(&neon)),
            ThemeRepositoryListing::Unlisted
        );
    }
}

#[cfg(test)]
mod daemon_cursor_signature_tests {
    use super::{cursor_signature, DaemonCursorDecision, DaemonCursorShown};
    use crate::compositor::CursorPlaneContent;
    use smithay::backend::renderer::utils::CommitCounter;
    use smithay::reexports::drm::control::{framebuffer, plane};
    use smithay::utils::Point as SmithayPoint;

    #[test]
    fn withheld_client_cursor_changes_daemon_cursor_signature_on_commit_or_motion() {
        let plane = plane::Handle::from(std::num::NonZeroU32::new(7).unwrap());
        let arrow_fb = framebuffer::Handle::from(std::num::NonZeroU32::new(42).unwrap());
        let shown = || {
            Some(DaemonCursorShown {
                framebuffer: arrow_fb,
                location: SmithayPoint::from((120, 80)),
                size: (64, 64),
            })
        };
        let mut commit1 = CommitCounter::default();
        commit1.increment();
        let mut commit2 = commit1;
        commit2.increment();
        let key1 = CursorPlaneContent::Client {
            surface: 9,
            commit: commit1,
            shown: (32, 32),
        };
        let key2 = CursorPlaneContent::Client {
            surface: 9,
            commit: commit2,
            shown: (32, 32),
        };

        let plain_arrow = cursor_signature(&DaemonCursorDecision {
            plane,
            shown: shown(),
            client_surface: None,
            withheld: None,
        });
        let withheld_c1 = cursor_signature(&DaemonCursorDecision {
            plane,
            shown: shown(),
            client_surface: None,
            withheld: Some((key1, (100, 60))),
        });
        let withheld_c2 = cursor_signature(&DaemonCursorDecision {
            plane,
            shown: shown(),
            client_surface: None,
            withheld: Some((key2, (100, 60))),
        });
        let withheld_moved = cursor_signature(&DaemonCursorDecision {
            plane,
            shown: shown(),
            client_surface: None,
            withheld: Some((key1, (101, 60))),
        });
        assert_ne!(plain_arrow, withheld_c1);
        assert_ne!(
            withheld_c1, withheld_c2,
            "new commit of a withheld cursor must change the cursor signature"
        );
        assert_ne!(
            withheld_c1, withheld_moved,
            "new location of a withheld cursor must change the cursor signature"
        );

        // On a neighbouring display where the arrow is hidden (`shown: None`),
        // commits and motion of an overhanging withheld cursor still differ.
        let hidden_c1 = cursor_signature(&DaemonCursorDecision {
            plane,
            shown: None,
            client_surface: None,
            withheld: Some((key1, (-10, 40))),
        });
        let hidden_c2 = cursor_signature(&DaemonCursorDecision {
            plane,
            shown: None,
            client_surface: None,
            withheld: Some((key2, (-10, 40))),
        });
        assert_ne!(hidden_c1, hidden_c2);
    }
}

//! Connector inventory survives intentional release of its scanout resource.
//! Active surface collections alone own rendering and desktop output indices.

use super::*;
use smithay::reexports::drm::control::Device as _;
use smithay_drm_extras::drm_scanner::CrtcMapper;

impl Runtime {
    pub(super) fn disabled_display_inventory(&self) -> Vec<DesktopDisplay> {
        self.disabled_outputs
            .values()
            .map(|output| output.inventory.clone())
            .collect()
    }

    pub(super) fn connected_display_inventory(&self) -> Vec<DesktopDisplay> {
        self.display_inventory()
            .into_iter()
            .chain(self.disabled_display_inventory())
            .collect()
    }

    pub(super) fn connector_name(&self, node: DrmNode, connector: &connector::Info) -> String {
        let device = self
            .devices
            .get(&node)
            .and_then(|device| device.path.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or("drm");
        format!(
            "{device}-{}-{}",
            connector.interface().as_str(),
            connector.interface_id()
        )
    }

    pub(super) fn remember_disabled_connector(
        &mut self,
        node: DrmNode,
        connector: &connector::Info,
    ) -> Result<()> {
        let name = self.connector_name(node, connector);
        if self.disabled_outputs.contains_key(&name) {
            return Ok(());
        }
        let discovered = select_drm_mode(connector.modes())
            .context("connected connector advertises no usable mode")?;
        let stored = stored_display_arrangement(
            self.desktop_store.display(&name),
            connector.modes(),
            discovered,
            display_mode_of,
        );
        let mode = display_mode_of(&stored.mode);
        let device = self
            .devices
            .get(&node)
            .context("unknown connector device")?;
        let (monitor, capabilities) =
            query_disabled_display_hardware(device.manager.device(), connector.handle());
        let physical = crate::desktop_protocol::PhysicalDisplayInfo {
            incarnation: frame_observation::OutputFrameObservation::default()
                .observe()
                .incarnation,
            capability_revision: 1,
            monitor,
            capabilities,
        };
        let inventory = DesktopDisplay {
            adaptive_sync: stored.adaptive_sync,
            adaptive_sync_state: DisplayAdaptiveSyncState::Inactive,
            name: name.clone(),
            physical: Some(physical),
            output_color: None,
            modes: reportable_modes(connector.modes(), stored.mode)
                .iter()
                .map(display_mode_of)
                .collect(),
            mode,
            scale_percent: stored.scale_percent,
            orientation: stored.orientation,
            primary: false,
            mirror_of: None,
        };
        self.disabled_outputs.insert(
            name.clone(),
            DisabledOutput {
                color: None,
                connection: DisabledConnection::Kms {
                    node,
                    connector: connector.handle(),
                },
                inventory,
                configuration: DisplayConfiguration {
                    adaptive_sync: stored.adaptive_sync,
                    name,
                    enabled: false,
                    x: stored.position.map_or(0, |p| p.0),
                    y: stored.position.map_or(0, |p| p.1),
                    mode,
                    scale_percent: stored.scale_percent,
                    orientation: stored.orientation,
                    primary: false,
                    mirror_of: None,
                },
            },
        );
        Ok(())
    }

    pub(super) fn disable_connected_output(&mut self, key: OutputKey) -> Result<()> {
        let before = self
            .surface(key)
            .context("output disappeared before disabling")?
            .inventory_entry();
        let color = self
            .wayland
            .desktop_appearance
            .output_colors
            .iter()
            .find(|color| color.target.matches_display(&before))
            .cloned()
            .map(|color| (before, color));
        let surface = self
            .surface_mut(key)
            .context("output disappeared before disabling")?;
        let connection = match key {
            OutputKey::Kms(node, _) => {
                let connector = match surface.backing {
                    OutputBacking::Kms { connector, .. } => connector,
                    #[cfg(test)]
                    OutputBacking::Virtual => unreachable!(),
                };
                // This is a native DPMS-off/planes-off transition. Failure
                // leaves custody in the active collection for trial rollback.
                surface
                    .managed()
                    .with_compositor(|compositor| compositor.clear())
                    .context("disable connector scanout")?;
                DisabledConnection::Kms { node, connector }
            }
            #[cfg(test)]
            OutputKey::Virtual(index) => DisabledConnection::Virtual {
                index,
                surface: None,
            },
        };
        surface.frame_observation.invalidate();
        surface.output_color.interrupted();
        surface.pending_lock_frame = false;
        let mut inventory = surface.inventory_entry();
        inventory.primary = false;
        inventory.mirror_of = None;
        inventory.output_color = None;
        inventory.adaptive_sync_state = DisplayAdaptiveSyncState::Inactive;
        let configuration = DisplayConfiguration {
            adaptive_sync: surface.adaptive_sync.preference(),
            name: surface.output.name(),
            enabled: false,
            x: surface.rectangle.x,
            y: surface.rectangle.y,
            mode: display_mode_of(&surface.mode),
            scale_percent: surface.scale_percent,
            orientation: surface.orientation,
            primary: false,
            mirror_of: None,
        };
        let mut surface = match key {
            OutputKey::Kms(node, crtc) => self
                .devices
                .get_mut(&node)
                .unwrap()
                .surfaces
                .remove(&crtc)
                .unwrap(),
            #[cfg(test)]
            OutputKey::Virtual(index) => self.virtual_outputs.remove(&index).unwrap(),
        };
        if let Some(global) = surface.global.take() {
            self.wayland.retire_color_tracked_output_global(global);
        }
        let mut disabled = DisabledOutput {
            color,
            connection,
            inventory,
            configuration,
        };
        match &mut disabled.connection {
            DisabledConnection::Kms { node, connector } => {
                self.devices
                    .get_mut(node)
                    .unwrap()
                    .scanner
                    .crtc_mapper_mut()
                    .set_enabled(*connector, false);
                // DrmOutput::drop removes the compositor and releases the
                // native surface; no scanout or render resource is retained.
                drop(surface);
            }
            #[cfg(test)]
            DisabledConnection::Virtual { surface: held, .. } => *held = Some(Box::new(surface)),
        }
        self.disabled_outputs
            .insert(disabled.inventory.name.clone(), disabled);
        if let Some((node, crtc)) = key.kms() {
            self.forget_render_daemon_output(node, crtc);
        }
        self.clear_lock_frame_grace_if_satisfied();
        if matches!(key, OutputKey::Kms(..)) {
            // Publishing this inventory must not attribute the former CRTC's
            // calibration/VRR facts to a connector that no longer owns it.
            self.refresh_disabled_output_inventory();
        }
        Ok(())
    }

    pub(super) fn enable_connected_output(&mut self, name: &str) -> Result<()> {
        let Some(mut disabled) = self.disabled_outputs.remove(name) else {
            return Ok(());
        };
        let result = match &mut disabled.connection {
            DisabledConnection::Kms { node, connector } => {
                let node = *node;
                let connector = *connector;
                let result = (|| {
                    let device = self
                        .devices
                        .get_mut(&node)
                        .context("display device disappeared")?;
                    let info = device.manager.device().get_connector(connector, true)?;
                    ensure!(
                        info.state() == connector::State::Connected,
                        "display is no longer connected"
                    );
                    device
                        .scanner
                        .crtc_mapper_mut()
                        .set_enabled(connector, true);
                    let infos = device
                        .scanner
                        .connectors()
                        .values()
                        .map(|known| {
                            if known.handle() == connector {
                                info.clone()
                            } else {
                                known.clone()
                            }
                        })
                        .collect::<Vec<_>>();
                    device
                        .scanner
                        .crtc_mapper_mut()
                        .map(device.manager.device(), infos.iter());
                    let crtc = device
                        .scanner
                        .crtc_for_connector(&connector)
                        .context("no compatible display controller is available")?;
                    self.connect_output(node, info, crtc)
                })();
                if result.is_err() {
                    if let Some(device) = self.devices.get_mut(&node) {
                        device
                            .scanner
                            .crtc_mapper_mut()
                            .set_enabled(connector, false);
                    }
                }
                result
            }
            #[cfg(test)]
            DisabledConnection::Virtual { index, surface } => {
                if self.refused_virtual_enables.contains(name) {
                    Err(anyhow!(
                        "injected virtual display enable refusal for {name}"
                    ))
                } else {
                    let mut surface = *surface
                        .take()
                        .expect("disabled virtual output owns its resource");
                    surface.frame_observation.invalidate();
                    surface.output_color.interrupted();
                    surface.pending_lock_frame = false;
                    self.virtual_outputs.insert(*index, surface);
                    Ok(())
                }
            }
        };
        if result.is_err() {
            self.disabled_outputs.insert(name.to_owned(), disabled);
        } else if let Some((before, color)) = disabled.color {
            // Only retained verified hardware may authorize the new scanout
            // lifetime. A connector name alone cannot retarget calibration.
            let current = self
                .display_inventory()
                .into_iter()
                .filter(|display| {
                    before
                        .physical
                        .as_ref()
                        .zip(display.physical.as_ref())
                        .is_some_and(|(old, fresh)| {
                            old.monitor == fresh.monitor && old.capabilities == fresh.capabilities
                        })
                })
                .collect::<Vec<_>>();
            let (colors, _) = Self::rebase_output_color_targets(&[before], &current, &[color]);
            self.wayland.desktop_appearance.output_colors.extend(colors);
        }
        result
    }

    pub(super) fn apply_output_enablement(
        &mut self,
        requested: &[DisplayConfiguration],
    ) -> Result<()> {
        // Retire requested removals before allocating additions: selecting C
        // in place of B must work when B held the last compatible controller.
        let retire = self
            .sorted_surface_keys()
            .into_iter()
            .filter(|key| {
                let name = self.surface(*key).unwrap().output.name();
                requested
                    .iter()
                    .any(|slot| slot.name == name && !slot.enabled)
            })
            .collect::<Vec<_>>();
        let mut errors = Vec::new();
        for key in retire {
            if let Err(error) = self.disable_connected_output(key) {
                errors.push(format!("{error:#}"));
            }
        }
        // Mark every deliberate disabled connector before allocation, even
        // one already waiting without a controller. It must not take the
        // resource this complete configuration gives to a different output.
        for slot in requested.iter().filter(|slot| !slot.enabled) {
            if let Some(disabled) = self.disabled_outputs.get_mut(&slot.name) {
                disabled.configuration = slot.clone();
                match &disabled.connection {
                    DisabledConnection::Kms { node, connector } => {
                        if let Some(device) = self.devices.get_mut(node) {
                            device
                                .scanner
                                .crtc_mapper_mut()
                                .set_enabled(*connector, false);
                        }
                    }
                    #[cfg(test)]
                    DisabledConnection::Virtual { .. } => {}
                }
            }
        }
        for slot in requested.iter().filter(|slot| slot.enabled) {
            if let Err(error) = self.enable_connected_output(&slot.name) {
                errors.push(format!("{error:#}"));
            }
        }
        ensure!(errors.is_empty(), "{}", errors.join("; "));
        Ok(())
    }

    pub(super) fn refresh_disabled_output_inventory(&mut self) -> bool {
        let mut verified = true;
        let names = self.disabled_outputs.keys().cloned().collect::<Vec<_>>();
        for name in names {
            let disabled = self.disabled_outputs.get(&name).unwrap();
            let (node, connector) = match &disabled.connection {
                DisabledConnection::Kms { node, connector } => (*node, *connector),
                #[cfg(test)]
                DisabledConnection::Virtual { .. } => continue,
            };
            let Some(device) = self.devices.get(&node) else {
                self.disabled_outputs.remove(&name);
                continue;
            };
            match device.manager.device().get_connector(connector, true) {
                Ok(info) if info.state() == connector::State::Connected => {
                    let (monitor, capabilities) =
                        query_disabled_display_hardware(device.manager.device(), connector);
                    let Some(discovered) = select_drm_mode(info.modes()) else {
                        verified = false;
                        continue;
                    };
                    let disabled = self.disabled_outputs.get_mut(&name).unwrap();
                    let known_mode = info
                        .modes()
                        .iter()
                        .copied()
                        .find(|mode| display_mode_of(mode) == disabled.inventory.mode)
                        .unwrap_or(discovered);
                    disabled.inventory.modes = reportable_modes(info.modes(), known_mode)
                        .iter()
                        .map(display_mode_of)
                        .collect();
                    disabled.inventory.mode = display_mode_of(&known_mode);
                    disabled.configuration.mode = disabled.inventory.mode;
                    if oriented_display_size(
                        disabled.inventory.mode,
                        disabled.configuration.scale_percent,
                        disabled.configuration.orientation,
                    )
                    .is_none()
                    {
                        disabled.configuration.scale_percent = 100;
                        disabled.inventory.scale_percent = 100;
                    }
                    if let Some(physical) = &mut disabled.inventory.physical {
                        if physical.monitor != monitor || physical.capabilities != capabilities {
                            physical.capability_revision = physical
                                .capability_revision
                                .checked_add(1)
                                .expect("display capability revision exhausted");
                            if physical.monitor != monitor {
                                // Once an observed replacement breaks this
                                // session's custody, a later matching EDID
                                // cannot resurrect the retired declaration.
                                disabled.color = None;
                                physical.incarnation =
                                    frame_observation::OutputFrameObservation::default()
                                        .observe()
                                        .incarnation;
                            }
                            physical.monitor = monitor;
                            physical.capabilities = capabilities;
                        }
                    }
                }
                Ok(info) if info.state() == connector::State::Disconnected => {
                    self.disabled_outputs.remove(&name);
                }
                _ => {
                    verified = false;
                }
            }
        }
        verified
    }

    /// Try preferred connectors then remaining connected disabled connectors in deterministic order
    /// to prevent zero active scanout surfaces after an enablement transition fails.
    /// Returns the rescued connector name, if any, without persisting this temporary rescue as a
    /// deliberate enabled choice.
    pub(super) fn rescue_zero_surface_connector(&mut self, preferred: &[String]) -> Option<String> {
        if self.surface_count() > 0 {
            return None;
        }
        let mut candidates = Vec::new();
        for name in preferred {
            if self.disabled_outputs.contains_key(name)
                && !candidates.iter().any(|candidate| candidate == name)
            {
                candidates.push(name.clone());
            }
        }
        for name in self.disabled_outputs.keys() {
            if !candidates.iter().any(|candidate| candidate == name) {
                candidates.push(name.clone());
            }
        }
        candidates
            .into_iter()
            .find(|name| self.enable_connected_output(name).is_ok())
    }

    /// Reapply only accepted enable choices at a real topology boundary.
    /// Fallback never writes them and cannot resurrect an older pending save.
    pub(super) fn restore_stored_output_enablement(&mut self) -> Result<()> {
        if self.display_trial.is_some() {
            return Ok(());
        }
        self.refresh_disabled_output_inventory();
        let mut requested = self.current_display_configuration();
        for slot in &mut requested {
            if let Some(stored) = self.desktop_store.display(&slot.name) {
                slot.enabled = stored.enabled;
            }
            if !slot.enabled {
                slot.primary = false;
                slot.mirror_of = None;
            }
        }
        if !requested.iter().any(|slot| slot.enabled) {
            if let Some(slot) = requested.first_mut() {
                slot.enabled = true;
                slot.primary = true;
            }
        }
        let result = self.apply_output_enablement(&requested);
        // Try each remaining connected connector before reporting topology failure so an
        // unavailable preferred controller cannot strand other hardware.
        // Never persist this temporary rescue as a deliberate enabled choice.
        let _ = self.rescue_zero_surface_connector(&[]);
        result
    }
}

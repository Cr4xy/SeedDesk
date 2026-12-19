//! Native output-global custody and immutable nominal color descriptions.
//! Publication is deliberately separate from constructing this state: the
//! complete renderer must establish its required precision first.
use super::wayland_color_management::{
    ColorManagementHandler, ColorManagementState, ImageDescriptionRecord, OutputColorLifetime,
};
use super::*;
use seeddesk_core::color::SdrImageDescription;
use smithay::output::WeakOutput;
use smithay::reexports::wayland_server::{protocol::wl_output::WlOutput, Weak as ResourceWeak};
use std::sync::Weak;

struct NominalOutput {
    output: WeakOutput,
    record: Arc<ImageDescriptionRecord>,
}

struct NativeOutputGlobal {
    id: GlobalId,
    output: WeakOutput,
    lifetime: Arc<OutputColorLifetime>,
    description: Arc<ImageDescriptionRecord>,
}
struct OutputBinding {
    resource: ResourceWeak<WlOutput>,
    lifetime: Weak<OutputColorLifetime>,
}
pub(super) struct NativeColorDescriptions {
    pub(super) protocol: ColorManagementState,
    globals: Vec<NativeOutputGlobal>,
    bindings: Vec<OutputBinding>,
    current: Vec<NominalOutput>,
    prepared: Vec<Arc<ImageDescriptionRecord>>,
    content_changed: bool,
    publication_allowed: bool,
    published: Option<GlobalId>,
}
impl NativeColorDescriptions {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            protocol: ColorManagementState::new()?,
            globals: Vec::new(),
            bindings: Vec::new(),
            current: Vec::new(),
            prepared: Vec::new(),
            content_changed: false,
            publication_allowed: false,
            published: None,
        })
    }
    fn prepare(&mut self, descriptions: &[(Output, SdrImageDescription)]) -> Result<()> {
        let mut prepared: Vec<Arc<ImageDescriptionRecord>> = Vec::new();
        for (_, description) in descriptions {
            if prepared
                .iter()
                .any(|record| record.description() == description)
            {
                continue;
            }
            prepared.push(self.protocol.prepare_description(description.clone())?);
        }
        self.prepared = prepared;
        Ok(())
    }
    fn adopt(&mut self, descriptions: &[(Output, SdrImageDescription)]) -> Result<()> {
        // Resolve the whole set before replacing any live record. Missing cold
        // preparation must retain the accepted information, never invent sRGB.
        let mut current = Vec::with_capacity(descriptions.len());
        for (output, description) in descriptions {
            let record = self
                .prepared
                .iter()
                .chain(self.current.iter().map(|entry| &entry.record))
                .find(|record| record.description() == description)
                .cloned()
                .or_else(|| {
                    let preferred = self.protocol.preferred();
                    (preferred.description() == description).then_some(preferred)
                })
                .context("nominal output description was not prepared")?;
            current.push(NominalOutput {
                output: output.downgrade(),
                record,
            });
        }
        for global in &mut self.globals {
            if let Some(entry) = current.iter().find(|entry| entry.output == global.output) {
                if global.description.description() != entry.record.description() {
                    global.description = entry.record.clone();
                    if let Some(output) = global.output.upgrade() {
                        self.protocol.notify_output_encoding_changed(&output);
                    }
                }
            }
        }
        self.current = current;
        Ok(())
    }
    fn registered(&mut self, id: GlobalId, output: Output) {
        self.globals.retain(|g| {
            if !g.output.is_alive() {
                g.lifetime.retire();
            }
            g.lifetime.is_live()
        });
        let weak = output.downgrade();
        assert!(!self.globals.iter().any(|g| g.output == weak));
        let description = self
            .current
            .iter()
            .find(|entry| entry.output == weak)
            .map_or_else(|| self.protocol.preferred(), |entry| entry.record.clone());
        self.globals.push(NativeOutputGlobal {
            id,
            output: weak,
            lifetime: OutputColorLifetime::new(),
            description,
        });
    }
    fn retired(&mut self, id: &GlobalId) {
        for global in &self.globals {
            if &global.id == id {
                global.lifetime.retire();
            }
        }
        self.globals.retain(|g| g.lifetime.is_live());
    }
    pub(super) fn bound(&mut self, output: Output, resource: WlOutput) {
        self.bindings.retain(|b| b.resource.is_alive());
        if let Some(global) = self.globals.iter().find(|g| g.output == output.downgrade()) {
            self.bindings.push(OutputBinding {
                resource: resource.downgrade(),
                lifetime: Arc::downgrade(&global.lifetime),
            });
        }
    }
    fn lifetime(&self, resource: &WlOutput) -> Option<Arc<OutputColorLifetime>> {
        self.bindings
            .iter()
            .find(|b| b.resource.id() == resource.id())
            .and_then(|b| b.lifetime.upgrade())
    }
    fn description(&self, resource: &WlOutput) -> Option<Arc<ImageDescriptionRecord>> {
        let output = Output::from_resource(resource)?;
        self.globals
            .iter()
            .find(|g| g.output == output.downgrade() && g.lifetime.is_live())
            .map(|g| g.description.clone())
    }
}
impl WaylandState {
    pub(super) fn source_color_management_published(&self) -> bool {
        self.source_colors.published.is_some()
    }
    pub(super) fn note_source_color_commits(&mut self, surface: &WlSurface) {
        #[derive(Default)]
        struct SeenRevision(AtomicU64);
        let mut changed = false;
        compositor::with_surface_tree_downward(
            surface,
            (),
            |_, _, _| compositor::TraversalAction::DoChildren(()),
            |_, states, _| {
                let revision =
                    wayland_color_management::committed_surface_color_from_states(states).revision;
                states.data_map.insert_if_missing(SeenRevision::default);
                let previous = states
                    .data_map
                    .get::<SeenRevision>()
                    .unwrap()
                    .0
                    .swap(revision, Ordering::Relaxed);
                changed |= previous != revision;
            },
            |_, _, _| true,
        );
        if changed {
            self.source_colors.content_changed = true;
            self.redraw_requested.everything();
        }
    }
    pub(super) fn take_source_color_content_change(&mut self) -> bool {
        std::mem::take(&mut self.source_colors.content_changed)
    }
    pub(super) fn create_color_tracked_output_global(&mut self, output: &Output) -> GlobalId {
        // Native remove_global immediately rejects subsequent binds to a
        // removed global. Serial dispatch therefore associates every bind with
        // precisely this published lifetime, including a republished Output.
        let global = output.create_global::<Self>(&self.display_handle);
        self.source_colors
            .registered(global.clone(), output.clone());
        global
    }
    pub(super) fn retire_color_tracked_output_global(&mut self, global: GlobalId) {
        self.source_colors.retired(&global);
        self.display_handle.remove_global::<Self>(global);
    }
}
impl Runtime {
    /// Call after device discovery and before exposing the socket; an issued global is never
    /// withdrawn.
    pub(super) fn enable_source_color_management(&mut self) {
        self.wayland.source_colors.publication_allowed = true;
        self.try_publish_source_color_management();
    }
    pub(super) fn try_publish_source_color_management(&mut self) {
        if !self.wayland.source_colors.publication_allowed
            || self.wayland.source_color_management_published()
            || self.surface_count() == 0
            || self.display_trial.is_some()
            || self.display_save.is_some()
        {
            return;
        }
        let colors = self.wayland.desktop_appearance.output_colors.clone();
        let prepared = (|| -> Result<()> {
            self.prepare_source_management()?;
            ensure!(
                self.source_management_ready(),
                "source-aware output paths are not ready"
            );
            self.prepare_output_color_descriptions(&colors)?;
            self.adopt_output_color_descriptions(&colors)
        })();
        if let Err(error) = prepared {
            warn!(event="source_color_protocol_unavailable", error=%format_args!("{error:#}"));
            return;
        }
        // The renderer latch survives all current device owners. Retire older
        // completion proof before exposing the contract to any client.
        self.require_source_management();
        self.adopt_output_colors(&colors, self.wayland.state_revision);
        self.wayland.source_colors.published = Some(ColorManagementState::publish::<WaylandState>(
            &self.wayland.display_handle,
        ));
        self.redraw_all();
        info!(event = "source_color_protocol_published", version = 3);
    }
    fn output_color_descriptions(
        &self,
        colors: &[crate::desktop_protocol::OutputColorDeclaration],
    ) -> Vec<(Output, SdrImageDescription)> {
        let assumed = self.wayland.source_colors.protocol.preferred();
        self.sorted_surface_keys()
            .into_iter()
            .filter_map(|key| {
                let surface = self.surface(key)?;
                let display = surface.inventory_entry();
                let description = colors
                    .iter()
                    .find(|color| color.target.matches_display(&display))
                    .map_or_else(
                        || assumed.description().clone(),
                        |color| color.encoding.clone(),
                    );
                Some((surface.output.clone(), description))
            })
            .collect()
    }
    pub(super) fn prepare_output_color_descriptions(
        &mut self,
        colors: &[crate::desktop_protocol::OutputColorDeclaration],
    ) -> Result<()> {
        let descriptions = self.output_color_descriptions(colors);
        self.wayland.source_colors.prepare(&descriptions)
    }
    pub(super) fn adopt_output_color_descriptions(
        &mut self,
        colors: &[crate::desktop_protocol::OutputColorDeclaration],
    ) -> Result<()> {
        let descriptions = self.output_color_descriptions(colors);
        self.wayland.source_colors.adopt(&descriptions)
    }
}
impl ColorManagementHandler for WaylandState {
    fn color_management_state(&mut self) -> &mut ColorManagementState {
        &mut self.source_colors.protocol
    }
    fn output_color_lifetime(&self, output: &WlOutput) -> Option<Arc<OutputColorLifetime>> {
        self.source_colors.lifetime(output)
    }
    fn output_image_description(&self, output: &WlOutput) -> Option<Arc<ImageDescriptionRecord>> {
        self.source_colors.description(output)
    }
}
wayland_color_management::delegate_color_management!(WaylandState);

#[cfg(test)]
#[path = "color_integration_tests.rs"]
mod tests;

//! `zwlr_layer_shell_v1`: panels, launchers and overlays that third-party
//! programs draw beside and above the windows — bars such as Waybar,
//! launchers such as fuzzel, notification daemons, wallpapers, and the region
//! picker `slurp` puts over the screen.
//!
//! A panel is a client surface the desktop places rather than lays out as a
//! window, which is exactly what an inlay already is, so each one is kept as
//! an inlay record carrying [`LayerFacts`]: it is committed, drawn, clipped
//! to its box, given frame callbacks and its display's scale the way an
//! offered surface is. What differs is where it stands. Background and
//! bottom panels are drawn under every window; top panels over the windows
//! but under the desktop's own bar and menus; overlay panels over those too,
//! where offered surfaces stand. None is ever drawn over a modal or exclusive
//! scene, so no panel can cover or imitate the lock screen or a consent
//! prompt.
//!
//! What the client asked — layer, anchors, margins, size, the space it
//! reserves and whether it wants the keyboard — is reported to the generation
//! as a [`DesktopLayerSurface`], which answers with where it stands and which
//! panel, if any, holds the keyboard. The client is then configured with that
//! box's size. A panel whose launch may not yet use [`DesktopTool::Overlay`]
//! is neither reported nor configured, so its client waits; a refused one is
//! closed.
//!
//! Popups rooted in a panel — a bar's tray menu — are not shown yet: each is
//! dismissed as soon as it is made, which the protocol lets every client
//! expect of a popup.
use super::*;
use crate::desktop_protocol::{
    DesktopLayerSurface, DesktopTool, LayerAnchor, LayerKeyboard, LayerLevel, LayerMargin,
    MAX_LAYER_NAMESPACE_BYTES, MAX_LAYER_SURFACES,
};
use smithay::wayland::shell::{
    wlr_layer::{
        Anchor, KeyboardInteractivity, Layer, LayerSurface, LayerSurfaceCachedState,
        WlrLayerShellHandler, WlrLayerShellState,
    },
    xdg::PopupSurface,
};
use wayland_desktop_tools::{desktop_tool_owner, ToolAccess};

smithay::delegate_layer_shell!(WaylandState);

pub(super) fn create_layer_shell(display_handle: &DisplayHandle) -> WlrLayerShellState {
    WlrLayerShellState::new_with_filter::<WaylandState, _>(display_handle, |client| {
        desktop_tool_owner(client).is_some()
    })
}

fn level(layer: Layer) -> LayerLevel {
    match layer {
        Layer::Background => LayerLevel::Background,
        Layer::Bottom => LayerLevel::Bottom,
        Layer::Top => LayerLevel::Top,
        Layer::Overlay => LayerLevel::Overlay,
    }
}

fn requested(surface: &WlSurface) -> LayerSurfaceCachedState {
    compositor::with_states(surface, |states| {
        *states
            .cached_state
            .get::<LayerSurfaceCachedState>()
            .current()
    })
}

fn refresh_request(request: &mut DesktopLayerSurface, committed: &LayerSurfaceCachedState) {
    request.level = level(committed.layer);
    request.anchor = LayerAnchor {
        top: committed.anchor.contains(Anchor::TOP),
        bottom: committed.anchor.contains(Anchor::BOTTOM),
        left: committed.anchor.contains(Anchor::LEFT),
        right: committed.anchor.contains(Anchor::RIGHT),
    };
    request.margin = LayerMargin {
        top: committed.margin.top,
        right: committed.margin.right,
        bottom: committed.margin.bottom,
        left: committed.margin.left,
    };
    request.exclusive_zone = committed.exclusive_zone.into();
    request.width = u32::try_from(committed.size.w).unwrap_or(0);
    request.height = u32::try_from(committed.size.h).unwrap_or(0);
    request.keyboard = match committed.keyboard_interactivity {
        KeyboardInteractivity::None => LayerKeyboard::None,
        KeyboardInteractivity::Exclusive => LayerKeyboard::Exclusive,
        KeyboardInteractivity::OnDemand => LayerKeyboard::OnDemand,
    };
}

/// A namespace bounded at a character boundary, so a long one is shortened
/// rather than refused.
fn bounded_namespace(namespace: String) -> String {
    if namespace.len() <= MAX_LAYER_NAMESPACE_BYTES {
        return namespace;
    }
    let mut end = MAX_LAYER_NAMESPACE_BYTES;
    while !namespace.is_char_boundary(end) {
        end -= 1;
    }
    namespace[..end].to_owned()
}

impl WlrLayerShellHandler for WaylandState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        output: Option<wl_output::WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        let Some(client) = surface.wl_surface().client() else {
            return;
        };
        let Some((owner, _)) = desktop_tool_owner(&client) else {
            surface.send_close();
            return;
        };
        let layers = self
            .inlays
            .iter()
            .filter(|inlay| inlay.layer.is_some())
            .count();
        if layers >= MAX_LAYER_SURFACES {
            warn!(
                event = "layer_surface_rejected",
                reason = "too_many",
                maximum = MAX_LAYER_SURFACES
            );
            surface.send_close();
            return;
        }
        let allowed = match self.desktop_tool_access(&client, DesktopTool::Overlay) {
            ToolAccess::Allowed => true,
            ToolAccess::Waiting => false,
            ToolAccess::Refused => {
                surface.send_close();
                return;
            }
        };
        let display = output
            .as_ref()
            .and_then(Output::from_resource)
            .map(|output| output.name());
        let id = self.next_inlay_id;
        self.next_inlay_id = self.next_inlay_id.saturating_add(1);
        let mut request = DesktopLayerSurface {
            id,
            owner,
            namespace: bounded_namespace(namespace),
            display,
            level: level(layer),
            anchor: LayerAnchor::default(),
            margin: LayerMargin::default(),
            exclusive_zone: 0,
            width: 0,
            height: 0,
            keyboard: LayerKeyboard::None,
            mapped: false,
            placement: None,
        };
        refresh_request(&mut request, &requested(surface.wl_surface()));
        request.level = level(layer);
        info!(
            event = "layer_surface_created",
            layer_surface = id,
            level = ?request.level,
            allowed
        );
        self.inlays.push(InlayRecord {
            id,
            surface: surface.wl_surface().clone(),
            resource: InlayResource::Layer(surface),
            layer: Some(LayerFacts { request, allowed }),
            role: String::new(),
            mapped: false,
            placement: None,
            configured: None,
        });
        if allowed {
            self.inlays_changed = true;
            self.state_revision = self.state_revision.saturating_add(1);
        }
    }

    fn new_popup(&mut self, _parent: LayerSurface, popup: PopupSurface) {
        popup.send_popup_done();
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        let Some(id) = self
            .inlays
            .iter()
            .find(|inlay| inlay.surface == *surface.wl_surface())
            .map(|inlay| inlay.id)
        else {
            return;
        };
        if self.focused_layer_surface == Some(id) {
            self.focused_layer_surface = None;
            self.restate_keyboard_focus();
        }
        self.forget_inlay(id);
    }
}

impl WaylandState {
    /// The panels the generation is told about: those whose launch may have
    /// one, in the order they were made.
    pub(super) fn desktop_layer_surfaces(&self) -> Vec<DesktopLayerSurface> {
        self.inlays
            .iter()
            .filter_map(|inlay| {
                let layer = inlay.layer.as_ref().filter(|layer| layer.allowed)?;
                Some(DesktopLayerSurface {
                    mapped: inlay.mapped,
                    placement: inlay.placement,
                    ..layer.request.clone()
                })
            })
            .collect()
    }

    /// Handles a layer-surface commit: per the layer-shell protocol, removing content unmaps the
    /// panel and requires a fresh configure before it can draw again.
    pub(super) fn layer_surface_committed(&mut self, surface: &WlSurface) {
        let committed = requested(surface);
        let has_content = surface_has_content(surface);
        let Some(inlay) = self
            .inlays
            .iter_mut()
            .find(|inlay| inlay.layer.is_some() && inlay.surface == *surface)
        else {
            return;
        };
        let Some(layer) = inlay.layer.as_mut() else {
            return;
        };
        let before = layer.request.clone();
        refresh_request(&mut layer.request, &committed);
        let mut changed = before != layer.request;
        if inlay.mapped && !has_content {
            inlay.mapped = false;
            inlay.configured = None;
            changed = true;
        }
        if let InlayResource::Layer(layer_surface) = &inlay.resource {
            // A buffer committed before the first configure breaks the
            // protocol; Smithay reports that to the client itself.
            if has_content && !layer_surface.ensure_configured() {
                return;
            }
        }
        let allowed = layer.allowed;
        if changed && allowed {
            self.inlays_changed = true;
            self.state_revision = self.state_revision.saturating_add(1);
        }
    }

    /// The person answered for one launch: its waiting panels are reported
    /// to the generation, which places them, or closed.
    pub(super) fn layer_surfaces_decided(&mut self, instance: DesktopApplicationInstance) {
        let waiting = self
            .inlays
            .iter()
            .filter_map(|inlay| {
                let layer = inlay.layer.as_ref().filter(|layer| !layer.allowed)?;
                (layer.request.owner.instance == instance)
                    .then(|| (inlay.id, inlay.surface.client()))
            })
            .collect::<Vec<_>>();
        for (id, client) in waiting {
            let Some(client) = client else {
                continue;
            };
            match self.desktop_tool_access(&client, DesktopTool::Overlay) {
                ToolAccess::Allowed => {
                    if let Some(layer) = self
                        .inlays
                        .iter_mut()
                        .find(|inlay| inlay.id == id)
                        .and_then(|inlay| inlay.layer.as_mut())
                    {
                        layer.allowed = true;
                    }
                    self.inlays_changed = true;
                    self.state_revision = self.state_revision.saturating_add(1);
                }
                ToolAccess::Waiting => {}
                ToolAccess::Refused => {
                    if let Some(InlayResource::Layer(surface)) = self
                        .inlays
                        .iter()
                        .find(|inlay| inlay.id == id)
                        .map(|inlay| inlay.resource.clone())
                    {
                        surface.send_close();
                    }
                    self.forget_inlay(id);
                }
            }
        }
    }

    pub(super) fn focused_layer_surface_target(&self) -> Option<WlSurface> {
        let id = self.focused_layer_surface?;
        self.inlays
            .iter()
            .find(|inlay| inlay.id == id && inlay.layer.is_some())
            .filter(|inlay| inlay.presented().is_some())
            .map(|inlay| inlay.surface.clone())
    }
}

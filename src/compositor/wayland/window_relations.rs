//! Live visual relationships, never launch or input-control authority.
use super::*;
use smithay::reexports::{
    wayland_protocols::xdg::shell::server::{xdg_popup, xdg_positioner, xdg_surface, xdg_wm_base},
    wayland_server::{backend::ObjectId, delegate_dispatch},
};
use smithay::wayland::shell::xdg::{
    XdgPositionerUserData, XdgShellSurfaceUserData, XdgSurfaceUserData, XdgWmBaseUserData,
};

// Invalid imports retain no token or lookup entry. Admission of live references
// is bounded separately from the exporting surfaces, including never-mapped roles.
pub(super) const MAX_IMPORTED_PARENTS: usize = 256;
pub(super) const MAX_CLIENT_IMPORTED_PARENTS: usize = 64;
pub(super) const MAX_FOREIGN_PARENT_BINDINGS: usize = 256;

#[derive(Debug)]
pub(super) struct ImportedParentData;

pub(super) struct ImportedParent {
    object: ZxdgImportedV2,
    export: ObjectId,
    parent: WlSurface,
}

#[derive(Clone)]
pub(super) struct ForeignParentBinding {
    child: WlSurface,
    parent: WlSurface,
    imported: ObjectId,
}

impl WaylandState {
    pub(super) fn live_toplevel(&self, surface: &WlSurface) -> Option<ToplevelSurface> {
        self.xdg_shell
            .toplevel_surfaces()
            .iter()
            .find(|top| top.alive() && top.wl_surface() == surface)
            .cloned()
    }

    fn mapped_parent(&self, surface: &WlSurface) -> bool {
        self.windows
            .iter()
            .any(|window| window.mapped && window.shell.alive() && window.draws(surface))
    }

    fn relationship_changed(&mut self) {
        self.windows_changed = true;
        self.state_revision = self.state_revision.saturating_add(1);
    }

    fn set_visual_parent(&mut self, child: &WlSurface, parent: Option<WlSurface>) {
        compositor::with_states(child, |states| {
            if let Some(role) = states.data_map.get::<XdgToplevelSurfaceData>() {
                role.lock().unwrap().parent = parent;
            }
        });
        if let Some(window) = self.windows.iter_mut().find(|window| window.draws(child)) {
            // Revoking an assignment ends its authority classification too.
            // Promotion sets it again below from the outgoing visual edges.
            window.parent_is_foreign = false;
        }
        self.relationship_changed();
    }

    pub(super) fn client_modal(&self, window: &WindowRecord) -> bool {
        let WindowShell::Xdg(top) = &window.shell else {
            return false;
        };
        if !top.alive() {
            return false;
        }
        compositor::with_states(top.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .is_some_and(|role| role.lock().unwrap().modal)
        })
    }

    /// Only ordinary, same-connection parentage can be an origin witness.
    /// A bearer handle establishes a visual link even within one connection;
    /// it is never proof that a person shared the additional window.
    pub(super) fn control_origin_parent(&self, window: &WindowRecord) -> Option<u64> {
        if let WindowShell::Xdg(top) = &window.shell {
            if window.parent_is_foreign {
                return None;
            }
            let parent = top.parent()?;
            if parent.client().map(|client| client.id())
                != top.wl_surface().client().map(|client| client.id())
            {
                return None;
            }
        }
        self.declared_parent(window)
    }

    fn remove_import_relationships(&mut self, imports: &[ObjectId]) {
        let removed = self
            .foreign_parent_bindings
            .iter()
            .filter(|edge| imports.contains(&edge.imported))
            .cloned()
            .collect::<Vec<_>>();
        self.foreign_parent_bindings
            .retain(|edge| !imports.contains(&edge.imported));
        for edge in removed {
            if self
                .live_toplevel(&edge.child)
                .is_some_and(|top| top.parent().as_ref() == Some(&edge.parent))
            {
                self.set_visual_parent(&edge.child, None);
            }
        }
    }

    pub(super) fn invalidate_imported_parents(&mut self, exports: &[ObjectId]) {
        let imports = self
            .imported_parents
            .iter()
            .filter(|import| exports.contains(&import.export))
            .map(|import| import.object.id())
            .collect::<Vec<_>>();
        self.remove_import_relationships(&imports);
        self.imported_parents.retain(|import| {
            if imports.contains(&import.object.id()) {
                if import.object.is_alive() {
                    import.object.destroyed();
                }
                false
            } else {
                true
            }
        });
    }

    /// Real unmap/destruction promotes children once; hiding is not unmapping.
    /// Imports remain live on unmap, but their prior assignment is not replayed.
    pub(super) fn unmapped_parent_surface(&mut self, surface: &WlSurface) {
        let mut ancestor = compositor::with_states(surface, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|role| role.lock().unwrap().parent.clone())
        })
        .filter(|parent| self.mapped_parent(parent));
        let parent_was_foreign = self
            .windows
            .iter()
            .find(|window| window.draws(surface))
            .is_some_and(|window| window.parent_is_foreign);
        let foreign_children = self
            .windows
            .iter()
            .filter(|window| window.parent_is_foreign)
            .filter_map(|window| window.surface())
            .collect::<Vec<_>>();
        let inherited = self
            .foreign_parent_bindings
            .iter()
            .find(|edge| edge.child == *surface)
            .cloned();
        let children = self
            .xdg_shell
            .toplevel_surfaces()
            .iter()
            .filter(|top| top.alive() && top.parent().as_ref() == Some(surface))
            .map(|top| top.wl_surface().clone())
            .collect::<Vec<_>>();
        self.foreign_parent_bindings
            .retain(|edge| edge.child != *surface && !children.contains(&edge.child));
        if let Some(inherited) = &inherited {
            if self
                .foreign_parent_bindings
                .len()
                .saturating_add(children.len())
                > MAX_FOREIGN_PARENT_BINDINGS
            {
                self.remove_import_relationships(std::slice::from_ref(&inherited.imported));
                self.imported_parents.retain(|import| {
                    if import.object.id() == inherited.imported {
                        import.object.destroyed();
                        false
                    } else {
                        true
                    }
                });
                ancestor = None;
            }
        }
        for child in children {
            if let (Some(parent), Some(inherited)) = (&ancestor, &inherited) {
                self.foreign_parent_bindings.push(ForeignParentBinding {
                    child: child.clone(),
                    parent: parent.clone(),
                    imported: inherited.imported.clone(),
                });
            }
            self.set_visual_parent(&child, ancestor.clone());
            if let Some(window) = self.windows.iter_mut().find(|window| window.draws(&child)) {
                window.parent_is_foreign =
                    ancestor.is_some() && (parent_was_foreign || foreign_children.contains(&child));
            }
        }
        if let Some(window) = self.windows.iter_mut().find(|window| window.draws(surface)) {
            window.parent_is_foreign = false;
        }
        // xdg unmap resets these hints. The ancillary object's lifetime does
        // not resurrect them, and requests after role destruction are inert.
        compositor::with_states(surface, |states| {
            if let Some(role) = states.data_map.get::<XdgToplevelSurfaceData>() {
                let mut role = role.lock().unwrap();
                role.parent = None;
                role.modal = false;
            }
        });
        self.relationship_changed();
    }
}

impl GlobalDispatch<ZxdgImporterV2, ()> for WaylandState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZxdgImporterV2>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<ZxdgImporterV2, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &ZxdgImporterV2,
        request: zxdg_importer_v2::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_importer_v2::Request::ImportToplevel { id, handle } = request {
            let object = init.init(id, ImportedParentData);
            let export = state
                .exported_parent_handles
                .iter()
                .find(|export| export.handle == handle)
                .filter(|export| {
                    export.object.is_alive() && state.live_toplevel(&export.surface).is_some()
                });
            let within_limit = state.imported_parents.len() < MAX_IMPORTED_PARENTS
                && state
                    .imported_parents
                    .iter()
                    .filter(|import| {
                        import
                            .object
                            .client()
                            .is_some_and(|owner| owner.id() == client.id())
                    })
                    .count()
                    < MAX_CLIENT_IMPORTED_PARENTS;
            if let Some(export) = export.filter(|_| within_limit) {
                state.imported_parents.push(ImportedParent {
                    object,
                    export: export.object.id(),
                    parent: export.surface.clone(),
                });
            } else {
                // The standard permits invalidation for various reasons. A
                // refused reference is inert, rather than a silently live one.
                object.destroyed();
            }
        }
    }
}

impl Dispatch<ZxdgImportedV2, ImportedParentData> for WaylandState {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &ZxdgImportedV2,
        request: zxdg_imported_v2::Request,
        _: &ImportedParentData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_imported_v2::Request::SetParentOf { surface: child } = request {
            let Some(parent) = state
                .imported_parents
                .iter()
                .find(|import| import.object.id() == resource.id())
                .map(|import| import.parent.clone())
            else {
                return;
            };
            if !is_toplevel_equivalent(&child)
                || state.live_toplevel(&child).is_none()
                || !is_valid_parent(&child, &parent)
            {
                resource.post_error(
                    zxdg_imported_v2::Error::InvalidSurface,
                    "invalid toplevel parent relationship",
                );
                return;
            }
            if state.foreign_parent_bindings.len() >= MAX_FOREIGN_PARENT_BINDINGS
                && !state
                    .foreign_parent_bindings
                    .iter()
                    .any(|edge| edge.child == child)
            {
                state.remove_import_relationships(&[resource.id()]);
                state
                    .imported_parents
                    .retain(|import| import.object.id() != resource.id());
                resource.destroyed();
                return;
            }
            state
                .foreign_parent_bindings
                .retain(|edge| edge.child != child);
            let parent = state.mapped_parent(&parent).then_some(parent);
            if let Some(parent) = &parent {
                state.foreign_parent_bindings.push(ForeignParentBinding {
                    child: child.clone(),
                    parent: parent.clone(),
                    imported: resource.id(),
                });
            }
            let has_parent = parent.is_some();
            state.set_visual_parent(&child, parent);
            if let Some(window) = state.windows.iter_mut().find(|window| window.draws(&child)) {
                window.parent_is_foreign = has_parent;
            }
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &ZxdgImportedV2, _: &ImportedParentData) {
        state.remove_import_relationships(&[resource.id()]);
        state
            .imported_parents
            .retain(|import| import.object.id() != resource.id());
    }
}

// Keep Smithay's shell implementation, observing ordinary assignments even
// when the surface-to-surface value did not change: assignment ownership did.
delegate_global_dispatch!(WaylandState: [xdg_wm_base::XdgWmBase: ()] => XdgShellState);
delegate_dispatch!(WaylandState: [xdg_wm_base::XdgWmBase: XdgWmBaseUserData] => XdgShellState);
delegate_dispatch!(WaylandState: [xdg_positioner::XdgPositioner: XdgPositionerUserData] => XdgShellState);
delegate_dispatch!(WaylandState: [xdg_popup::XdgPopup: XdgShellSurfaceUserData] => XdgShellState);
delegate_dispatch!(WaylandState: [xdg_surface::XdgSurface: XdgSurfaceUserData] => XdgShellState);

impl Dispatch<xdg_toplevel::XdgToplevel, XdgShellSurfaceUserData> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &xdg_toplevel::XdgToplevel,
        mut request: xdg_toplevel::Request,
        data: &XdgShellSurfaceUserData,
        handle: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let child = if let xdg_toplevel::Request::SetParent { parent } = &mut request {
            let child = state
                .xdg_shell
                .get_toplevel(resource)
                .map(|top| top.wl_surface().clone());
            if parent
                .as_ref()
                .and_then(|parent| state.xdg_shell.get_toplevel(parent))
                .is_some_and(|parent| !state.mapped_parent(parent.wl_surface()))
            {
                *parent = None;
            }
            child
        } else {
            None
        };
        <XdgShellState as Dispatch<xdg_toplevel::XdgToplevel, XdgShellSurfaceUserData, Self>>::request(state, client, resource, request, data, handle, init);
        if let Some(child) = child {
            state
                .foreign_parent_bindings
                .retain(|edge| edge.child != child);
            if let Some(window) = state.windows.iter_mut().find(|window| window.draws(&child)) {
                window.parent_is_foreign = false;
            }
            state.relationship_changed();
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &xdg_toplevel::XdgToplevel,
        data: &XdgShellSurfaceUserData,
    ) {
        <XdgShellState as Dispatch<xdg_toplevel::XdgToplevel, XdgShellSurfaceUserData, Self>>::destroyed(state, client, resource, data);
    }
}

smithay::delegate_xdg_dialog!(WaylandState);

impl XdgDialogHandler for WaylandState {
    fn modal_changed(&mut self, _: ToplevelSurface, _: bool) {
        self.relationship_changed();
    }
}

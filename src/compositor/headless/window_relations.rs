//! Protocol lifetimes over two real connections, with deterministic dispatch.
use super::probe::*;
use super::*;
use ::wayland_client::delegate_noop;
use smithay::reexports::wayland_protocols::xdg::{
    dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
    foreign::zv2::client::{
        zxdg_exported_v2::{self, ZxdgExportedV2},
        zxdg_exporter_v2::ZxdgExporterV2,
        zxdg_imported_v2::{self, ZxdgImportedV2},
        zxdg_importer_v2::ZxdgImporterV2,
    },
};

#[derive(Default)]
pub(super) struct ProbeRelations {
    handles: HashMap<usize, String>,
    destroyed: BTreeSet<usize>,
}

delegate_noop!(ProbeState: ignore ZxdgExporterV2);
delegate_noop!(ProbeState: ignore ZxdgImporterV2);
delegate_noop!(ProbeState: ignore XdgWmDialogV1);
delegate_noop!(ProbeState: ignore XdgDialogV1);

probe_dispatch!(ZxdgExportedV2, usize => |state, _, event, index| {
    if let zxdg_exported_v2::Event::Handle { handle } = event {
        assert!(state
            .window_relations
            .handles
            .insert(*index, handle)
            .is_none());
    }
});

probe_dispatch!(ZxdgImportedV2, usize => |state, _, event, index| {
    if let zxdg_imported_v2::Event::Destroyed = event {
        assert!(
            state.window_relations.destroyed.insert(*index),
            "revocation was reported twice"
        );
    }
});

impl Probe {
    pub(super) fn export_parent(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        index: usize,
    ) -> (ZxdgExportedV2, String) {
        let exporter: ZxdgExporterV2 = self.bind_global("zxdg_exporter_v2", 1);
        let export =
            exporter.export_toplevel(&self.state.windows[window].surface, &self.handle(), index);
        exporter.destroy();
        session.roundtrip(self);
        (export, self.state.window_relations.handles[&index].clone())
    }

    pub(super) fn import_parent(
        &mut self,
        session: &mut HeadlessSession,
        handle: &str,
        index: usize,
    ) -> ZxdgImportedV2 {
        let importer: ZxdgImporterV2 = self.bind_global("zxdg_importer_v2", 1);
        let import = importer.import_toplevel(handle.to_owned(), &self.handle(), index);
        importer.destroy();
        session.roundtrip(self);
        import
    }

    pub(super) fn parent_imported_window(
        &mut self,
        session: &mut HeadlessSession,
        imported: &ZxdgImportedV2,
        window: usize,
    ) {
        imported.set_parent_of(&self.state.windows[window].surface);
        session.roundtrip(self);
    }

    fn dialog(&mut self, session: &mut HeadlessSession, window: usize) -> XdgDialogV1 {
        let manager: XdgWmDialogV1 = self.bind_global("xdg_wm_dialog_v1", 1);
        let dialog =
            manager.get_xdg_dialog(&self.state.windows[window].toplevel, &self.handle(), ());
        manager.destroy();
        session.roundtrip(self);
        dialog
    }
}

fn start() -> HeadlessSession {
    HeadlessSession::start_default()
}

fn snapshot(session: &HeadlessSession, title: &str) -> DesktopWindow {
    session
        .runtime
        .wayland
        .desktop_snapshot()
        .windows
        .into_iter()
        .find(|window| window.title == title)
        .unwrap()
}

#[test]
fn duplicate_references_multiple_children_and_reassignment_have_independent_lifetimes() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut parent, root) =
        session.open_window_as(ProbeIdentity::new("mutator", 1), "Parent", (500, 400));
    let (old_export, old_handle) = parent.export_parent(&mut session, root, 0);
    let (export, handle) = parent.export_parent(&mut session, root, 1);
    assert_ne!(old_handle, handle);
    let (mut child, first) =
        session.open_window_as(ProbeIdentity::new("seedterm", 2), "First", (200, 120));
    let second = child.create_window(&mut session, "Second", (200, 120), None);
    let old = child.import_parent(&mut session, &old_handle, 0);
    let current = child.import_parent(&mut session, &handle, 1);
    child.parent_imported_window(&mut session, &old, first);
    child.parent_imported_window(&mut session, &current, first);
    child.parent_imported_window(&mut session, &current, second);
    let root_id = snapshot(&session, "Parent").id;
    for title in ["First", "Second"] {
        assert_eq!(snapshot(&session, title).parent, Some(root_id));
    }
    old_export.destroy();
    session.roundtrip(&mut parent);
    session.roundtrip(&mut child);
    assert!(child.state.window_relations.destroyed.contains(&0));
    assert!(!child.state.window_relations.destroyed.contains(&1));
    assert_eq!(snapshot(&session, "First").parent, Some(root_id));
    old.destroy();
    session.roundtrip(&mut child);
    let duplicate = child.import_parent(&mut session, &handle, 2);
    child.parent_imported_window(&mut session, &duplicate, first);
    current.destroy();
    session.roundtrip(&mut child);
    assert_eq!(snapshot(&session, "First").parent, Some(root_id));
    assert_eq!(snapshot(&session, "Second").parent, None);
    export.destroy();
    session.roundtrip(&mut parent);
    session.roundtrip(&mut child);
    assert!(child.state.window_relations.destroyed.contains(&2));
    assert_eq!(snapshot(&session, "First").parent, None);
    let invalid = child.import_parent(&mut session, "missing-handle", 3);
    assert!(child.state.window_relations.destroyed.contains(&3));
    child.parent_imported_window(&mut session, &invalid, first);
    assert_eq!(snapshot(&session, "First").parent, None);
}

#[test]
fn premapping_exports_unmap_promotion_and_remap_do_not_replay_parentage() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut owner, root) = session.open_window("Root", (500, 400));
    let middle = owner.create_unmapped_window(&mut session, "Middle", (300, 200), Some(root));
    let (export, handle) = owner.export_parent(&mut session, middle, 0);
    let (mut child, leaf) = session.open_window("Leaf", (150, 100));
    let imported = child.import_parent(&mut session, &handle, 0);
    child.parent_imported_window(&mut session, &imported, leaf);
    assert_eq!(
        snapshot(&session, "Leaf").parent,
        None,
        "unmapped parent acts as null"
    );
    owner.draw(&mut session, middle);
    assert_eq!(snapshot(&session, "Leaf").parent, None);
    child.parent_imported_window(&mut session, &imported, leaf);
    assert_eq!(
        snapshot(&session, "Leaf").parent,
        Some(snapshot(&session, "Middle").id)
    );
    owner.state.windows[middle].surface.attach(None, 0, 0);
    owner.state.windows[middle].surface.commit();
    session.roundtrip(&mut owner);
    assert_eq!(
        snapshot(&session, "Leaf").parent,
        Some(snapshot(&session, "Root").id)
    );
    assert_eq!(snapshot(&session, "Middle").parent, None);
    assert!(!child.state.window_relations.destroyed.contains(&0));
    owner.state.windows[middle].surface.commit();
    session.roundtrip(&mut owner);
    owner.draw(&mut session, middle);
    assert_eq!(
        snapshot(&session, "Leaf").parent,
        Some(snapshot(&session, "Root").id)
    );
    export.destroy();
    session.roundtrip(&mut owner);
    session.roundtrip(&mut child);
    assert!(child.state.window_relations.destroyed.contains(&0));
    assert_eq!(
        snapshot(&session, "Leaf").parent,
        Some(snapshot(&session, "Root").id)
    );
}

#[test]
fn foreign_parent_before_first_map_is_not_a_control_origin_or_launch_identity() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut owner, root) =
        session.open_window_as(ProbeIdentity::new("mutator", 1), "Owner", (500, 400));
    let (_, handle) = owner.export_parent(&mut session, root, 0);
    let mut helper = session.connect_as(ProbeIdentity::new("seedterm", 2));
    let leaf = helper.create_unmapped_window(&mut session, "Helper", (200, 100), None);
    let identity = snapshot(&session, "Helper");
    let import = helper.import_parent(&mut session, &handle, 0);
    helper.parent_imported_window(&mut session, &import, leaf);
    helper.draw(&mut session, leaf);
    let after = snapshot(&session, "Helper");
    assert_eq!(after.parent, Some(snapshot(&session, "Owner").id));
    assert_eq!(after.application_instance, identity.application_instance);
    assert_eq!(after.application_id, identity.application_id);
    assert_eq!(after.client_connection, identity.client_connection);
    assert_eq!(after.launch_context, identity.launch_context);
    let record = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == after.id)
        .unwrap();
    assert_eq!(record.origin_parent, Some(None));
    let local = owner.create_unmapped_window(&mut session, "Local imported", (200, 100), None);
    let import = owner.import_parent(&mut session, &handle, 1);
    owner.parent_imported_window(&mut session, &import, local);
    owner.draw(&mut session, local);
    let id = snapshot(&session, "Local imported").id;
    assert_eq!(
        session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|window| window.id == id)
            .unwrap()
            .origin_parent,
        Some(None)
    );
}

#[test]
fn ordinary_same_parent_assignment_supersedes_import_and_parent_destruction_revokes() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, root) = session.open_window("Root", (500, 400));
    let leaf = client.create_window(&mut session, "Leaf", (200, 100), None);
    let (_, handle) = client.export_parent(&mut session, root, 0);
    let imported = client.import_parent(&mut session, &handle, 0);
    client.parent_imported_window(&mut session, &imported, leaf);
    client.state.windows[leaf]
        .toplevel
        .set_parent(Some(&client.state.windows[root].toplevel));
    session.roundtrip(&mut client);
    imported.destroy();
    session.roundtrip(&mut client);
    assert_eq!(
        snapshot(&session, "Leaf").parent,
        Some(snapshot(&session, "Root").id)
    );
    let imported = client.import_parent(&mut session, &handle, 1);
    client.parent_imported_window(&mut session, &imported, leaf);
    client.state.windows[root].toplevel.destroy();
    session.roundtrip(&mut client);
    assert!(client.state.window_relations.destroyed.contains(&1));
    assert_eq!(snapshot(&session, "Leaf").parent, None);
}

#[test]
fn dialog_hints_are_immediate_idempotent_unparented_and_never_desktop_modal() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, root) = session.open_window("Root", (500, 400));
    let leaf = client.create_unmapped_window(&mut session, "Dialog", (200, 100), Some(root));
    let dialog = client.dialog(&mut session, leaf);
    dialog.set_modal();
    session.roundtrip(&mut client);
    assert!(snapshot(&session, "Dialog").client_modal);
    let revision = session.runtime.wayland.state_revision;
    dialog.set_modal();
    session.roundtrip(&mut client);
    assert_eq!(session.runtime.wayland.state_revision, revision);
    client.draw(&mut session, leaf);
    // A regional shell indicator may draw over popups without owning input.
    // The dialog hint must leave ordinary pointer and keyboard delivery live.
    let leaf_id = session.window_id("Dialog");
    client.forget_events(&mut session);
    session.click_window(leaf_id);
    session.tap(keys::L);
    session.roundtrip(&mut client);
    assert_eq!(session.runtime.wayland.focused_window, Some(leaf_id));
    assert_eq!(client.keys(), [(keys::L, true), (keys::L, false)]);
    assert!(client.state.surface_events.iter().any(|event| matches!(
        event,
        ProbeSurfaceEvent::Button {
            surface: Some(ProbeSurface::Window(window)),
            button: PRIMARY_BUTTON,
            pressed: true,
            ..
        } if *window == leaf
    )));
    client.state.windows[leaf].toplevel.set_parent(None);
    session.roundtrip(&mut client);
    assert!(snapshot(&session, "Dialog").client_modal);
    assert_eq!(snapshot(&session, "Dialog").parent, None);
    dialog.unset_modal();
    session.roundtrip(&mut client);
    assert!(!snapshot(&session, "Dialog").client_modal);
    dialog.set_modal();
    dialog.destroy();
    session.roundtrip(&mut client);
    assert!(!snapshot(&session, "Dialog").client_modal);
    let replacement = client.dialog(&mut session, leaf);
    replacement.set_modal();
    session.roundtrip(&mut client);
    assert!(snapshot(&session, "Dialog").client_modal);
}

#[test]
fn invalid_surface_cycle_and_duplicate_dialog_are_specific_protocol_errors() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, root) = session.open_window("Root", (400, 300));
    let (_, handle) = client.export_parent(&mut session, root, 0);
    let mut invalid = session.connect();
    let import = invalid.import_parent(&mut session, &handle, 0);
    import.set_parent_of(&invalid.create_surface());
    let error = session.protocol_refusal(&mut invalid);
    assert_eq!(error.object_interface, "zxdg_imported_v2");
    assert_eq!(error.code, 0);
    let leaf = client.create_window(&mut session, "Leaf", (200, 100), Some(root));
    let (_, handle) = client.export_parent(&mut session, leaf, 1);
    let import = client.import_parent(&mut session, &handle, 1);
    import.set_parent_of(&client.state.windows[root].surface);
    let error = session.protocol_refusal(&mut client);
    assert_eq!(error.object_interface, "zxdg_imported_v2");
    assert_eq!(error.code, 0);
    let (mut dialog_client, root) = session.open_window("Dialog owner", (300, 200));
    let _first = dialog_client.dialog(&mut session, root);
    let manager: XdgWmDialogV1 = dialog_client.bind_global("xdg_wm_dialog_v1", 1);
    let _duplicate = manager.get_xdg_dialog(
        &dialog_client.state.windows[root].toplevel,
        &dialog_client.handle(),
        (),
    );
    let error = session.protocol_refusal(&mut dialog_client);
    assert_eq!(error.object_interface, "xdg_wm_dialog_v1");
    assert_eq!(error.code, 0);
    let mut exporter_client = session.connect();
    let exporter: ZxdgExporterV2 = exporter_client.bind_global("zxdg_exporter_v2", 1);
    let _invalid = exporter.export_toplevel(
        &exporter_client.create_surface(),
        &exporter_client.handle(),
        0usize,
    );
    let error = session.protocol_refusal(&mut exporter_client);
    assert_eq!(error.object_interface, "zxdg_exporter_v2");
    assert_eq!(error.code, 0);
}

#[test]
fn invalidated_roles_and_client_loss_revoke_imports_and_live_references_are_bounded() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut owner, root) = session.open_window("Owner", (300, 200));
    let (_, handle) = owner.export_parent(&mut session, root, 0);
    let mut client = session.connect();
    let mut imports = Vec::new();
    for index in 0..=super::super::wayland_window_relations::MAX_CLIENT_IMPORTED_PARENTS {
        imports.push(client.import_parent(&mut session, &handle, index));
    }
    assert_eq!(client.state.window_relations.destroyed.len(), 1);
    assert!(client.state.window_relations.destroyed.contains(&64));
    assert_eq!(session.runtime.wayland.imported_parents.len(), 64);
    imports[0].destroy();
    session.roundtrip(&mut client);
    let _replacement = client.import_parent(&mut session, &handle, 65);
    assert!(!client.state.window_relations.destroyed.contains(&65));
    drop(owner);
    session.roundtrip(&mut client);
    assert!(session.runtime.wayland.imported_parents.is_empty());
    assert!(session.runtime.wayland.exported_parent_handles.is_empty());
    assert!(client.state.window_relations.destroyed.contains(&65));
}

#[test]
fn old_dialog_is_inert_after_role_replacement_and_cannot_clear_the_new_dialog() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, window) = session.open_window("Old", (300, 200));
    let dialog = client.dialog(&mut session, window);
    client.state.windows[window].surface.attach(None, 0, 0);
    client.state.windows[window].surface.commit();
    session.roundtrip(&mut client);
    client.state.windows[window].toplevel.destroy();
    session.roundtrip(&mut client);
    let replacement = client.state.windows[window]
        ._xdg
        .get_toplevel(&client.handle(), window);
    replacement.set_title("Replacement".to_owned());
    client.state.windows[window].toplevel = replacement;
    client.state.windows[window].surface.commit();
    session.roundtrip(&mut client);
    let current = client.dialog(&mut session, window);
    dialog.set_modal();
    session.roundtrip(&mut client);
    assert!(!snapshot(&session, "Replacement").client_modal);
    current.set_modal();
    session.roundtrip(&mut client);
    dialog.destroy();
    session.roundtrip(&mut client);
    assert!(snapshot(&session, "Replacement").client_modal);
    current.destroy();
    session.roundtrip(&mut client);
    assert!(!snapshot(&session, "Replacement").client_modal);
}

#[test]
fn successful_and_rejected_reload_preserve_live_relationships_hints_and_clients() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut owner, root) =
        session.open_window_as(ProbeIdentity::new("mutator", 1), "Owner", (400, 300));
    let (export, handle) = owner.export_parent(&mut session, root, 0);
    let mut client = session.connect_as(ProbeIdentity::new("seedterm", 2));
    let child = client.create_unmapped_window(&mut session, "Dialog", (200, 100), None);
    let import = client.import_parent(&mut session, &handle, 0);
    client.parent_imported_window(&mut session, &import, child);
    let dialog = client.dialog(&mut session, child);
    dialog.set_modal();
    client.draw(&mut session, child);
    let before = session.runtime.wayland.desktop_snapshot().windows;
    let candidate = session.stage_generation(super::generations::Bundle {
        desktop: "window relations",
        applications: "first",
    });
    session.select_canonical(&candidate);
    let generation = session.generation_process_id();
    session.press_reload();
    assert_ne!(session.generation_process_id(), generation);
    assert_eq!(session.runtime.wayland.desktop_snapshot().windows, before);
    let generation = session.generation_process_id();
    let candidate = session.stage_program_as_generation("/bin/false");
    session.select_canonical(&candidate);
    session.press_reload();
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(session.runtime.wayland.desktop_snapshot().windows, before);
    assert_eq!(client.state.window_relations.destroyed.len(), 0);
    dialog.unset_modal();
    session.roundtrip(&mut client);
    assert!(!snapshot(&session, "Dialog").client_modal);
    export.destroy();
    session.roundtrip(&mut owner);
    session.roundtrip(&mut client);
    assert_eq!(snapshot(&session, "Dialog").parent, None);
    assert!(client.state.window_relations.destroyed.contains(&0));
}

#[test]
fn promoted_import_before_first_map_cannot_become_an_ordinary_control_origin() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, root) = session.open_window("Root", (400, 300));
    let middle = client.create_window(&mut session, "Middle", (300, 200), Some(root));
    let (export, handle) = client.export_parent(&mut session, middle, 0);
    let child = client.create_unmapped_window(&mut session, "Leaf", (200, 100), None);
    let imported = client.import_parent(&mut session, &handle, 0);
    client.parent_imported_window(&mut session, &imported, child);
    client.state.windows[middle].surface.attach(None, 0, 0);
    client.state.windows[middle].surface.commit();
    session.roundtrip(&mut client);
    export.destroy();
    session.roundtrip(&mut client);
    assert_eq!(
        snapshot(&session, "Leaf").parent,
        Some(snapshot(&session, "Root").id)
    );
    client.draw(&mut session, child);
    let id = snapshot(&session, "Leaf").id;
    let record = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == id)
        .unwrap();
    assert_eq!(record.origin_parent, Some(None));
}

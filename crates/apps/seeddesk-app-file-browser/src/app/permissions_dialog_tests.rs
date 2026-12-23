use super::*;
use crate::file_permissions::Selection;
use crate::inspect;
use crate::test_helpers::{control_node, fixture_app, leaf_at, outcome, shift, Directory};
use crate::worker::Event;
use seeddesk_app_ui::inventory::{Inventory, Node};
use std::os::unix::fs::PermissionsExt;

struct Fixture {
    _root: Directory,
    path: PathBuf,
    app: App,
    now: std::time::Instant,
}

impl Fixture {
    #[track_caller]
    fn new() -> Self {
        let root = Directory::new("permission-dialog");
        let path = root.join("file");
        root.write("file", b"contents");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o1640)).unwrap();
        let mut app = fixture_app(&root.path);
        app.resized(1100, 1000);
        let now = std::time::Instant::now();
        app.set_control_clock_for_test(now);
        app.select(0);
        app.begin_properties();
        Self {
            _root: root,
            path,
            app,
            now,
        }
    }

    fn read(&mut self) {
        let view = self.app.file_permissions().unwrap();
        let identity = view.identity;
        let asked = self
            .app
            .take_requests()
            .into_iter()
            .filter(|request| matches!(request, crate::app::Request::InspectProperties(_)));
        for event in crate::test_helpers::run_worker_requests(asked) {
            self.app.worker_event(event);
        }
        self.app.worker_event(Event::FilePermissionsInspected {
            inspection: identity,
            path: self.path.clone(),
            result: Selection::inspect(&self.path),
        });
    }

    fn settle_controls(&mut self) {
        self.now += std::time::Duration::from_millis(501);
        self.app.set_control_clock_for_test(self.now);
    }

    #[track_caller]
    fn node<'a>(&self, inventory: &'a Inventory, suffix: &str) -> &'a Node {
        let id = format!(
            "dialog-{}-{suffix}",
            self.app.dialog.as_ref().unwrap().identity()
        );
        control_node(inventory, &id)
    }

    fn deliver_applied(
        &mut self,
        operation_id: u64,
        inspection: u64,
        result: Result<Selection, String>,
    ) {
        let failed = result.is_err();
        self.app.file_operation_event(
            operation_id,
            Event::FilePermissionsApplied { inspection, result },
        );
        // The terminal event retires the owned operation, as the worker does.
        self.app
            .file_operation_event(operation_id, Event::Done(outcome("", failed)));
    }
}

#[test]
fn permission_inventory_reads_all_nine_actual_boxes_and_guarded_keyboard_draft() {
    let mut f = Fixture::new();
    let before = inspect::inventory(&f.app, 128);
    assert!(before.nodes_complete);
    fn checkboxes(inv: &Inventory) -> Vec<&seeddesk_app_ui::inventory::Node> {
        inv.nodes
            .iter()
            .filter(|node| node.role == "checkbox")
            .collect()
    }
    assert_eq!(checkboxes(&before).len(), 9);
    assert!(checkboxes(&before)
        .into_iter()
        .all(|node| !node.interaction.enabled && node.interaction.checked == Some(false)));
    assert!(!f.node(&before, "apply").interaction.enabled);
    f.read();
    let guarded = inspect::inventory(&f.app, 128);
    assert!(checkboxes(&guarded)
        .into_iter()
        .all(|node| !node.interaction.enabled));
    // The keyboard changes the authoritative draft even during the pointer guard.
    assert!(f.app.press_key(Key::Right));
    assert!(f.app.press_key(Key::Space));
    assert_eq!(f.app.file_permissions().unwrap().draft_mode, Some(0o440));
    assert!(
        f.app.take_requests().is_empty(),
        "editing never submits an apply"
    );
    f.settle_controls();
    let ready = inspect::inventory(&f.app, 128);
    let grid = layout::compute(&f.app).dialog.unwrap().permissions.unwrap();
    for (area, bit) in grid.cells {
        let node = f.node(&ready, &format!("permission-{bit:03o}"));
        assert_eq!(node.interaction.checked, Some(0o440 & bit != 0));
        assert_eq!(node.interaction.focused, Some(bit == 0o200));
        assert!(node.interaction.enabled && node.interaction.supports_press);
        assert!(seeddesk_app_ui::inventory_is_rect!(node, area));
        assert_eq!(leaf_at(&f.app, area).role, "checkbox");
        assert!(node
            .sources
            .iter()
            .any(|source| source.file.ends_with("paint.rs")));
    }
    assert!(f.node(&ready, "apply").interaction.enabled);
    let words = f.app.permission_presentation();
    assert_eq!(f.node(&ready, "draft").label, words.draft);
    for (index, fact) in words.facts.iter().enumerate() {
        assert_eq!(&f.node(&ready, &format!("fact-{index}")).label, fact);
    }
    assert!(f.app.press_key_mod(Key::Tab, shift()));
    let moved = inspect::inventory(&f.app, 128);
    assert_eq!(
        f.node(&moved, "permission-400").interaction.focused,
        Some(true)
    );
    assert_eq!(
        f.node(&ready, "permission-400").control_id,
        f.node(&moved, "permission-400").control_id
    );
}

#[test]
fn permission_inventory_tracks_apply_success_refusal_and_complete_modal_scope() {
    let mut f = Fixture::new();
    f.read();
    f.settle_controls();
    assert!(f.app.press_key(Key::Space));
    let before = inspect::inventory(&f.app, 128);
    let saved = f.node(&before, "permission-400").control_id.clone();
    assert!(f.app.press_key(Key::Enter));
    let applying = inspect::inventory(&f.app, 128);
    assert_eq!(
        f.app.file_permissions().unwrap().phase,
        PermissionPhase::Applying
    );
    assert!(applying
        .nodes
        .iter()
        .filter(|node| node.role == "checkbox" || node.role == "button")
        .all(|node| !node.interaction.enabled));
    assert_eq!(f.node(&applying, "permission-400").control_id, saved);
    let operation = f.app.take_file_op();
    let inspection = f.app.file_permissions().unwrap().identity;
    f.deliver_applied(
        operation.identity,
        inspection,
        Err("The selected file changed; refresh it.".into()),
    );
    f.settle_controls();
    let refused = inspect::inventory(&f.app, 128);
    assert_eq!(f.app.file_permissions().unwrap().draft_mode, Some(0o240));
    assert_eq!(
        f.node(&refused, "complaint").label,
        "The selected file changed; refresh it."
    );
    assert!(f.node(&refused, "apply").interaction.enabled);
    assert_eq!(f.node(&refused, "permission-400").control_id, saved);
    assert!(f.app.press_key(Key::Enter));
    let operation = f.app.take_file_op();
    std::fs::set_permissions(&f.path, std::fs::Permissions::from_mode(0o1240)).unwrap();
    f.deliver_applied(operation.identity, inspection, Selection::inspect(&f.path));
    f.settle_controls();
    let applied = inspect::inventory(&f.app, 128);
    assert!(f.app.file_permissions().unwrap().applied);
    assert!(!f.node(&applied, "apply").interaction.enabled);
    assert_eq!(f.node(&applied, "permission-400").control_id, saved);
    assert!(applied.nodes.iter().any(|node| node.role == "status"
        && f.app
            .permission_presentation()
            .note
            .as_ref()
            .is_some_and(|note| note.contains(&node.label))));
    let layout_before = layout::compute(&f.app);
    let limited = inspect::inventory(&f.app, 1);
    assert!(!limited.nodes_complete);
    assert!(
        matches!(limited.nodes[0].value.as_ref(), Some(seeddesk_app_ui::inventory::Value::Scope {
        complete: true, modal: Some(modal), ..
    }) if modal.identity == format!("dialog-{}", f.app.dialog.as_ref().unwrap().identity()))
    );
    assert_eq!(
        layout::compute(&f.app),
        layout_before,
        "observation never changes the UI"
    );
    assert!(f.app.press_key(Key::Escape));
    assert!(!inspect::inventory(&f.app, 128)
        .nodes
        .iter()
        .any(|node| node.control_id == saved));
    f.app.begin_properties();
    assert!(!inspect::inventory(&f.app, 128)
        .nodes
        .iter()
        .any(|node| node.control_id == saved));
}

#[test]
fn unreadable_permissions_publish_the_actual_read_failure_and_refresh_state() {
    let mut f = Fixture::new();
    let inspection = f.app.file_permissions().unwrap().identity;
    f.app.take_requests();
    f.app.worker_event(Event::FilePermissionsInspected {
        inspection,
        path: f.path.clone(),
        result: Err("The file could not be read.".into()),
    });
    f.settle_controls();
    let observed = inspect::inventory(&f.app, 128);
    assert!(observed.nodes_complete);
    assert_eq!(
        f.node(&observed, "complaint").label,
        "The file could not be read."
    );
    assert!(!f.node(&observed, "apply").interaction.enabled);
    assert!(f.node(&observed, "refresh").interaction.enabled);
    assert!(observed
        .nodes
        .iter()
        .filter(|node| node.role == "checkbox")
        .all(|node| !node.interaction.enabled && node.interaction.focused == Some(false)));
    for (index, fact) in f.app.permission_presentation().facts.iter().enumerate() {
        assert_eq!(&f.node(&observed, &format!("fact-{index}")).label, fact);
    }
    assert!(f.app.press_key(Key::F5));
    assert_eq!(
        f.app.file_permissions().unwrap().phase,
        PermissionPhase::Inspecting
    );
    assert_ne!(f.app.file_permissions().unwrap().identity, inspection);
    assert!(!f
        .app
        .permissions_inspected(inspection, f.path.clone(), Selection::inspect(&f.path)));
    let reading = inspect::inventory(&f.app, 128);
    assert!(!reading
        .nodes
        .iter()
        .any(|node| node.label == "The file could not be read."));
}

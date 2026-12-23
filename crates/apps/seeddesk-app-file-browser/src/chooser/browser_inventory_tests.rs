use super::{Chooser, Purpose};
use crate::{
    app::{App, Focus},
    files::Kind,
    geom::Rect,
    test_helpers::{control_node as control, entry_of, raw_app},
    widget::{Hierarchy, WidgetInspectionPayload},
};
use seeddesk_app_ui::inventory::{
    ContentState, Inventory, ModalState, TextSelection, Value, WorkSnapshot, WorkState,
};
use std::path::PathBuf;

const WINDOW: Rect = Rect::new(0, 0, 1000, 720);
const DIRECTORY: &str = "/account-control-fixture/pictures";
const TYPED_PATH: &str = "/typed/é界";

#[track_caller]
fn browser() -> App {
    let directory = PathBuf::from(DIRECTORY);
    let mut app = raw_app(&directory, &directory);
    app.set_control_clock_for_test(std::time::Instant::now());
    app
}

#[track_caller]
fn finish_listing(app: &mut App) {
    let request = app.listing_identity().unwrap();
    // No worker, disk lookup or background reply participates in the test.
    let entry = entry_of(app.directory.join("portrait.png"), Kind::File, 12);
    app.directory_listed(request, app.directory.clone(), Ok(vec![entry]));
    assert_eq!(app.location_state(), ContentState::Ready);
}

fn edit_path(app: &mut App) {
    app.focus = Focus::Path;
    app.path.set(TYPED_PATH);
    app.path.place_caret(7, true);
    app.filter.set("portrait");
}

fn assert_browser_values(answer: &Inventory, state: ContentState) {
    assert!(answer.is_available() && answer.nodes_complete);
    let path = control(answer, "browser-path");
    assert_eq!(path.role, "text-field");
    assert_eq!(
        path.value,
        Some(Value::text(
            TYPED_PATH,
            Some(TextSelection {
                anchor: TYPED_PATH.len(),
                cursor: 7,
            }),
        ))
    );
    assert_eq!(
        control(answer, "browser-filter").value,
        Some(Value::text(
            "portrait",
            Some(TextSelection {
                anchor: 8,
                cursor: 8
            }),
        ))
    );
    let location = control(answer, "browser-location");
    assert_eq!(location.role, "list");
    assert_eq!(location.value, Some(Value::location(DIRECTORY, state)));
}

// This is the ordinary host point adapter: only its outer window is supplied
// by the fixture; every chooser/browser control comes from the real provider.
fn payload(chooser: &Chooser, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    let mut hierarchy = Hierarchy::new();
    hierarchy.push_rect("Account picture chooser", "window", false, WINDOW, &[]);
    super::inspect::nodes(chooser, &mut hierarchy, x, y);
    hierarchy.finish(x, y)
}

fn chooser(fills_window: bool) -> Chooser {
    let mut app = browser();
    finish_listing(&mut app);
    edit_path(&mut app);
    let mut chooser = Chooser::in_window(app, Purpose::Open);
    if fills_window {
        chooser.fill_the_window();
    }
    chooser.lay_out(WINDOW);
    chooser
}

#[test]
fn chooser_inventory_collects_the_actual_path_filter_and_browser_location() {
    for fills_window in [false, true] {
        let mut chooser = chooser(fills_window);
        let answer = super::inspect::inventory(&chooser, 128, |x, y| payload(&chooser, x, y));
        assert_browser_values(&answer, ContentState::Ready);
        let root = answer
            .nodes
            .iter()
            .position(|node| node.parent.is_none())
            .unwrap();
        assert_eq!(answer.nodes[root].label, "Account picture chooser");
        assert_eq!(answer.nodes[root].role, "window");
        let panel = control(&answer, "file-chooser-panel");
        assert_eq!(panel.role, "dialog");
        assert_eq!(panel.parent, Some(root));
        let path = control(&answer, "browser-path");
        let layout = crate::layout::compute(&chooser.browser);
        assert!(seeddesk_app_ui::inventory_is_rect!(
            path,
            layout.toolbar.path
        ));
        let location = control(&answer, "browser-location");
        assert!(seeddesk_app_ui::inventory_is_rect!(
            location,
            layout.list.area
        ));
        let old_label = panel.label.clone();
        chooser.browser.directory = PathBuf::from("/account-control-fixture/another-folder");
        chooser.lay_out(WINDOW);
        let changed = super::inspect::inventory(&chooser, 128, |x, y| payload(&chooser, x, y));
        let changed_panel = control(&changed, "file-chooser-panel");
        assert_ne!(changed_panel.label, old_label);
        assert_eq!(changed_panel.parent, Some(root));
        assert_eq!(changed_panel.sources, panel.sources);
        assert_eq!(control(&changed, "browser-path").parent, path.parent);
        assert_eq!(
            control(&changed, "browser-location").parent,
            location.parent
        );
    }
}

#[test]
fn attaching_browser_facets_preserves_the_collected_host_root_modal_and_work() {
    for fills_window in [false, true] {
        let chooser = chooser(fills_window);
        // The window host may collect chrome with the chooser before attaching
        // browser facets, as well as using the chooser's convenience wrapper.
        let mut answer = seeddesk_app_ui::inventory::collect(
            crate::widget::build_id(),
            128,
            super::inspect::inventory_points(&chooser),
            |x, y| payload(&chooser, x, y),
            super::inspect::INVENTORY_LEAF_ROLES,
            |node| super::inspect::inventory_interaction(&chooser, node),
        );
        let root = answer
            .nodes
            .iter()
            .position(|node| node.parent.is_none())
            .unwrap();
        answer.nodes[root].control_id = Some("account-picture-window".to_owned());
        answer.nodes[root].value = Some(Value::scope(
            Some(ModalState {
                identity: "account-picture-question".to_owned(),
                title: chooser.heading().to_owned(),
            }),
            Some(WorkSnapshot {
                identity: "7".to_owned(),
                state: WorkState::NeedsInput,
            }),
        ));
        let before = answer.nodes.clone();
        let total = answer.nodes_total;
        super::inspect::attach_panel_inventory(&chooser, &mut answer);
        crate::inspect::attach_browser_inventory(&chooser.browser, &mut answer);
        assert_browser_values(&answer, ContentState::Ready);
        assert_eq!(
            serde_json::to_value(&answer.nodes[root]).unwrap(),
            serde_json::to_value(&before[root]).unwrap()
        );
        assert_eq!(answer.nodes_total, total);
        assert_eq!(answer.nodes.len(), before.len());
        for (after, before) in answer.nodes.iter().zip(&before) {
            assert_eq!(after.parent, before.parent);
            assert_eq!(after.region, before.region);
            assert_eq!(after.interaction, before.interaction);
        }
        let attached = serde_json::to_value(&answer).unwrap();
        super::inspect::attach_panel_inventory(&chooser, &mut answer);
        crate::inspect::attach_browser_inventory(&chooser.browser, &mut answer);
        assert_eq!(
            serde_json::to_value(&answer).unwrap(),
            attached,
            "reattachment retains host and browser facts"
        );
    }
}

#[test]
fn explorer_inventory_distinguishes_the_typed_path_from_listing_outcomes() {
    let mut app = browser();
    app.resized(WINDOW.width, WINDOW.height);
    edit_path(&mut app);
    let pending = crate::inspect::inventory(&app, 128);
    assert_browser_values(&pending, ContentState::Pending);
    assert!(control(&pending, "file-explorer-window").parent.is_none());
    finish_listing(&mut app);
    assert_browser_values(&crate::inspect::inventory(&app, 128), ContentState::Ready);
    app.reload();
    assert_browser_values(&crate::inspect::inventory(&app, 128), ContentState::Pending);
    let request = app.listing_identity().unwrap();
    app.directory_listed(
        request,
        app.directory.clone(),
        Err("injected listing failure".to_owned()),
    );
    assert_browser_values(&crate::inspect::inventory(&app, 128), ContentState::Failed);
}

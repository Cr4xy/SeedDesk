//! **Point at...** and the bounded inventory: the window, and inside it the
//! picture or the sentence standing in for it. Nothing here is a control.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::widget::{Hierarchy, WidgetInspectionPayload};
use seeddesk_app_ui::inventory::Inventory;

use crate::view;
use crate::CameraWindow;

pub const WINDOW_DRAW: seeddesk_app_drawing::widget::WidgetSource =
    seeddesk_app_drawing::widget_source!(Draw);

/// The levels under one point of a `size` window, outermost first.
pub fn payload(
    camera: &CameraWindow,
    (width, height): (i32, i32),
    x: f64,
    y: f64,
) -> Option<WidgetInspectionPayload> {
    let window = Rect::new(0, 0, width, height);
    if !x.is_finite() || !y.is_finite() || !window.holds(x, y) {
        return None;
    }
    let mut hierarchy = Hierarchy::new();
    hierarchy.push_rect(crate::TITLE, "window", false, window, &[WINDOW_DRAW]);
    match camera.state.words() {
        None => hierarchy.push_rect(
            "the camera's picture",
            "image",
            false,
            window,
            &[view::PICTURE_DRAW],
        ),
        Some(words) => {
            let (_, placed) = view::message_layout(&camera.text, words, window);
            if placed.holds(x, y) {
                hierarchy.push_rect(words, "text", false, placed, &[view::MESSAGE_DRAW]);
            }
        }
    }
    hierarchy.finish(x, y)
}

pub fn inventory(camera: &CameraWindow, (width, height): (i32, i32), max_nodes: u32) -> Inventory {
    use seeddesk_app_ui::inventory_probe as probe;
    let window = Rect::new(0, 0, width, height);
    let mut points = Vec::new();
    probe!(&mut points, window, window);
    if let Some(words) = camera.state.words() {
        probe!(
            &mut points,
            window,
            view::message_layout(&camera.text, words, window).1
        );
    }
    seeddesk_app_ui::inventory::collect(
        seeddesk_app_drawing::widget::build_id(),
        max_nodes,
        points,
        |x, y| payload(camera, (width, height), x, y),
        &[],
        |node| node.interaction(),
    )
}

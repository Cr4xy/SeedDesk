//! What the tree asks the app while it lays out, paints and describes: the
//! state only the app knows, and the places the app draws itself.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget::Hierarchy;
use seeddesk_app_widgets::date_picker;
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::split_pane::Split;
use seeddesk_ui::ButtonState;

/// The app behind a [`crate::Tree`]. Every method has a default, so an app
/// answers only what its tree holds.
pub trait Host<K> {
    /// ButtonState for buttons, checks, switches, and picker buttons; delegate to Controls::state
    /// or ButtonInteraction.
    fn state(&self, _key: &K) -> ButtonState {
        ButtonState::Idle
    }

    fn focused(&self, _key: &K) -> bool {
        false
    }

    fn checked(&self, _key: &K) -> bool {
        false
    }

    fn field(&self, _key: &K) -> Option<&Field> {
        None
    }

    fn picker_open(&self, _key: &K) -> bool {
        false
    }

    fn picker_words(&self, _key: &K) -> date_picker::Words {
        date_picker::Words::english()
    }

    /// Whether a scroll's scrollbar is lit: pointed at or held.
    fn lit(&self, _key: &K) -> bool {
        false
    }

    /// Lay a split's divider out in `area`, through the app's
    /// [`seeddesk_app_widgets::split_pane::SplitPane`].
    fn split(&self, _key: &K, _area: Rect) -> Option<Split> {
        None
    }

    /// Draw a split's divider, over both panes.
    fn paint_split(&self, _canvas: &mut Canvas, _key: &K, _split: &Split) {}

    fn inspect_split(&self, _nodes: &mut Hierarchy, _key: &K, _split: &Split, _x: f64, _y: f64) {}

    /// Draw whatever stands in a custom place, given the room it was placed
    /// in. The canvas is clipped to what of it is shown.
    fn paint_custom(&self, _canvas: &mut Canvas, _text: &Text, _key: Option<&K>, _area: Rect) {}

    /// Describe what stands in a custom place under one point, below the
    /// node the tree already reported for it.
    fn inspect_custom(
        &self,
        _nodes: &mut Hierarchy,
        _key: Option<&K>,
        _area: Rect,
        _x: f64,
        _y: f64,
    ) {
    }

    fn probe_custom(&self, _points: &mut Vec<(f64, f64)>, _key: Option<&K>, _area: Rect) {}
}

impl<K> Host<K> for () {}

//! Shared test helpers across Settings crates and pages.
//!
//! Only compiled in tests or when the `test-support` feature is enabled.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::source_location::in_shared_crate;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget::{
    WidgetInspectionPayload, WidgetInventoryNode, WidgetInventoryPayload, WidgetRegion,
    WidgetSource, SCENE_UNITS_PER_PIXEL,
};
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_app_services::regional;
use seeddesk_app_ui::inventory::{Inventory, Node, TextSelection, Value};
use seeddesk_app_widgets::commands::{Command, Table};
use seeddesk_control_ui::{form, paint, Action, DropdownRow, Model, Row, RowKind, View};
use seeddesk_locale::{Language, Preferences, Region};
use seeddesk_ui::appearance::{self, Snapshot};
use seeddesk_ui::TextFieldModifiers;
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

pub const PLAIN: TextFieldModifiers = TextFieldModifiers {
    shift: false,
    control: false,
    alt: false,
    logo: false,
};

pub const CTRL: TextFieldModifiers = TextFieldModifiers {
    shift: false,
    control: true,
    alt: false,
    logo: false,
};

pub const SHIFT: TextFieldModifiers = TextFieldModifiers {
    shift: true,
    control: false,
    alt: false,
    logo: false,
};

pub fn left_press(time: u32) -> PointerEventKind {
    PointerEventKind::Press {
        time,
        button: BTN_LEFT,
        serial: 0,
    }
}

pub fn left_release(time: u32) -> PointerEventKind {
    PointerEventKind::Release {
        time,
        button: BTN_LEFT,
        serial: 0,
    }
}

pub fn pointer_motion(time: u32) -> PointerEventKind {
    PointerEventKind::Motion { time }
}

pub fn rect_centre(area: Rect) -> (f64, f64) {
    (f64::from(area.centre_x()), f64::from(area.centre_y()))
}

/// RAII guard restoring thread-local `seeddesk_ui::appearance` state on drop,
/// including across panics.
pub struct AppearanceGuard(Snapshot);

impl AppearanceGuard {
    #[must_use]
    pub fn capture() -> Self {
        Self(appearance::current())
    }

    /// Adopt `Snapshot::default()` now and restore `Snapshot::default()` on drop.
    #[must_use]
    pub fn reset_to_default() -> Self {
        appearance::adopt(Snapshot::default());
        Self(Snapshot::default())
    }

    #[must_use]
    pub fn adopt(snapshot: Snapshot) -> Self {
        let previous = appearance::current();
        appearance::adopt(snapshot);
        Self(previous)
    }
}

impl Drop for AppearanceGuard {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

/// Install a frozen monotonic clock at the current behaviour instant.
/// Intended for isolated child test processes.
#[track_caller]
pub fn install_frozen_clock() {
    static TIME: OnceLock<Instant> = OnceLock::new();
    fn now() -> Instant {
        *TIME.get().expect("frozen clock initialized")
    }
    TIME.set(seeddesk_ui::clock::behaviour())
        .expect("install_frozen_clock runs once per isolated test process");
    seeddesk_ui::clock::install(seeddesk_ui::clock::Source {
        behaviour: now,
        measurement: now,
        measurement_wall: || SystemTime::UNIX_EPOCH,
    });
}

pub fn with_language<R>(language: Language, body: impl FnOnce() -> R) -> R {
    regional::with_preferences(
        &Preferences {
            language,
            ..Default::default()
        },
        body,
    )
}

/// German language with United States region preferences used by localization tests.
/// Pairing German with US region ensures region settings never override interface language.
pub fn german_us() -> Preferences {
    Preferences {
        language: Language::German,
        region: Some(Region::UnitedStates),
        ..Default::default()
    }
}

#[track_caller]
pub fn command_by_name<'a, A>(table: &'a Table<A>, name: &str) -> &'a Command<A> {
    table
        .commands
        .iter()
        .find(|command| command.name == name)
        .unwrap_or_else(|| panic!("no command named {name:?}"))
}

/// An off-screen `ARGB8888` pixel buffer rendered via `Canvas` for painting tests.
pub struct Frame {
    pub bytes: Vec<u8>,
    pub width: i32,
    pub height: i32,
    pub scale: i32,
}

impl Frame {
    pub fn render(width: i32, height: i32, scale: i32, draw: impl FnOnce(&mut Canvas<'_>)) -> Self {
        let mut frame = Self {
            bytes: vec![0; (width * height * 4) as usize],
            width,
            height,
            scale,
        };
        frame.repaint(draw);
        frame
    }

    pub fn repaint(&mut self, draw: impl FnOnce(&mut Canvas<'_>)) {
        let mut canvas = Canvas::new(&mut self.bytes, self.width, self.height, self.scale);
        draw(&mut canvas);
    }

    pub fn keep(&self, retain: impl FnOnce(&[u8], i32, i32, i32)) -> &Self {
        retain(&self.bytes, self.width, self.height, self.scale);
        self
    }

    #[must_use]
    pub fn with_keep(self, retain: impl FnOnce(&[u8], i32, i32, i32)) -> Self {
        retain(&self.bytes, self.width, self.height, self.scale);
        self
    }

    #[track_caller]
    pub fn pixel(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return 0;
        }
        let offset = ((y * self.width + x) * 4) as usize;
        u32::from_le_bytes(
            self.bytes[offset..offset + 4]
                .try_into()
                .expect("four bytes per pixel"),
        )
    }

    pub fn holds(&self, area: Rect, colour: u32) -> bool {
        (area.y..area.bottom()).any(|y| (area.x..area.right()).any(|x| self.pixel(x, y) == colour))
    }

    pub fn count(&self, area: Rect, colour: u32) -> i32 {
        let mut total = 0;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                total += i32::from(self.pixel(x, y) == colour);
            }
        }
        total
    }

    pub fn inked(&self, area: Rect, ground: u32) -> i32 {
        area.height * area.width - self.count(area, ground)
    }

    pub fn anything_in(&self, area: Rect, background: u32) -> bool {
        (area.y..area.bottom())
            .any(|y| (area.x..area.right()).any(|x| self.pixel(x, y) != background))
    }

    #[track_caller]
    pub fn assert_opaque(&self) {
        assert!(
            self.bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 0xff),
            "every rendered pixel must be opaque"
        );
    }
}

type PendingCalls<J, R> = Vec<(J, mpsc::SyncSender<R>)>;

/// Captures background work submissions `(J, SyncSender<R>)` on a single-threaded test lane.
pub struct ControlledLane<J, R> {
    calls: Rc<RefCell<PendingCalls<J, R>>>,
}

impl<J, R> Clone for ControlledLane<J, R> {
    fn clone(&self) -> Self {
        Self {
            calls: Rc::clone(&self.calls),
        }
    }
}

impl<J, R> Default for ControlledLane<J, R> {
    fn default() -> Self {
        Self::new()
    }
}

impl<J, R> ControlledLane<J, R> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            calls: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub fn starter(&self) -> Box<dyn Fn(J) -> mpsc::Receiver<R>>
    where
        J: 'static,
        R: 'static,
    {
        let calls = Rc::clone(&self.calls);
        Box::new(move |job| {
            let (send, receive) = mpsc::sync_channel(1);
            calls.borrow_mut().push((job, send));
            receive
        })
    }

    pub fn len(&self) -> usize {
        self.calls.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.calls.borrow().is_empty()
    }

    pub fn with_calls<T>(&self, f: impl FnOnce(&[(J, mpsc::SyncSender<R>)]) -> T) -> T {
        f(&self.calls.borrow())
    }

    #[track_caller]
    pub fn reply(&self, index: usize, value: R) {
        self.calls.borrow()[index]
            .1
            .send(value)
            .expect("receiver still open for controlled reply");
    }

    #[track_caller]
    pub fn reply_last(&self, value: R) {
        self.calls
            .borrow()
            .last()
            .expect("at least one controlled call")
            .1
            .send(value)
            .expect("receiver still open for controlled reply");
    }

    #[track_caller]
    pub fn pop_first(&self) -> (J, mpsc::SyncSender<R>) {
        let mut calls = self.calls.borrow_mut();
        assert!(!calls.is_empty(), "expected a recorded controlled call");
        calls.remove(0)
    }

    /// Drop recorded senders (simulating worker disconnect).
    pub fn clear(&self) {
        self.calls.borrow_mut().clear();
    }
}

pub mod inspect {
    use super::*;

    /// Verify inventory meets compositor rules (bounded unique control IDs; text only on
    /// contract-allowed controls); one broken node makes the compositor reject the whole window.
    #[track_caller]
    pub fn validate_inventory(inventory: &serde_json::Value) {
        let mut identities = std::collections::BTreeSet::new();
        for node in inventory["nodes"].as_array().unwrap() {
            let role = node["role"].as_str().unwrap();
            let id = node["control_id"].as_str();
            if let Some(id) = id {
                seeddesk_ui::inventory_identity::validate(id, &mut identities)
                    .unwrap_or_else(|error| panic!("{role} {id:?}: {error}"));
            }
            if let Some(value) = node.get("value") {
                if let Value::Text {
                    text,
                    complete,
                    selection,
                } = serde_json::from_value(value.clone()).unwrap()
                {
                    seeddesk_ui::inventory_text::validate(
                        role,
                        id.is_some(),
                        &text,
                        complete,
                        selection.map(|selection| (selection.anchor, selection.cursor)),
                    )
                    .unwrap_or_else(|error| panic!("{role} {id:?}: {error}"));
                }
            }
        }
    }

    /// Grid-scan `(0..width).step_by(step_x)` x `(0..height).step_by(step_y)` and assert that
    /// every answered node holds the queried point (and optionally verifies root role and
    /// non-empty label/role/sources). Returns the number of answered grid points.
    #[track_caller]
    #[allow(clippy::too_many_arguments)]
    pub fn assert_points_hold_themselves(
        width: i32,
        height: i32,
        step_x: usize,
        step_y: usize,
        expected_root_role: Option<&str>,
        check_fields: bool,
        min_answered: usize,
        mut query: impl FnMut(f64, f64) -> Option<WidgetInspectionPayload>,
    ) -> usize {
        let mut answered = 0;
        for y in (0..height).step_by(step_y) {
            for x in (0..width).step_by(step_x) {
                let (at_x, at_y) = (f64::from(x), f64::from(y));
                let Some(answer) = query(at_x, at_y) else {
                    continue;
                };
                answered += 1;
                if let Some(root_role) = expected_root_role {
                    assert_eq!(
                        answer.nodes[0].role, root_role,
                        "root role mismatch at ({x}, {y})"
                    );
                }
                for node in &answer.nodes {
                    if check_fields {
                        assert!(!node.label.is_empty(), "empty label at ({x}, {y})");
                        assert!(!node.role.is_empty(), "empty role at ({x}, {y})");
                        assert!(
                            !node.sources.is_empty(),
                            "{:?} at ({x}, {y}) has no source",
                            node.label
                        );
                    }
                    assert!(
                        node.region.contains(at_x, at_y),
                        "{:?} at ({x}, {y}) does not hold the point",
                        node.label
                    );
                }
            }
        }
        assert!(
            answered >= min_answered,
            "expected at least {min_answered} answered points, got {answered}"
        );
        answered
    }

    /// Verify every source in `sources` stays inside `page_prefix` (or a shared app crate when
    /// `allow_shared` is true) and never names an `inspect.rs` description file.
    #[track_caller]
    pub fn assert_sources_valid<'a>(
        sources: impl IntoIterator<Item = &'a WidgetSource>,
        page_prefix: &str,
        allow_shared: bool,
        context: &str,
    ) -> usize {
        let mut seen = 0;
        for source in sources {
            seen += 1;
            let path = source.path();
            assert!(
                path.starts_with(page_prefix) || (allow_shared && in_shared_crate(&path)),
                "{context}: {path} is outside {page_prefix}"
            );
            assert!(
                !path.ends_with("/inspect.rs"),
                "{context}: {path} points back at its own inspect description as {:?}",
                source.purpose
            );
        }
        seen
    }

    /// Grid-scan `(0..width).step_by(step_x)` x `(0..height).step_by(step_y)` and assert every
    /// reported source stays inside `page_prefix` (or shared crates) and never names `inspect.rs`.
    #[track_caller]
    #[allow(clippy::too_many_arguments)]
    pub fn assert_grid_sources_valid(
        width: i32,
        height: i32,
        step_x: usize,
        step_y: usize,
        page_prefix: &str,
        allow_shared: bool,
        require_non_empty_nodes: bool,
        min_answers: usize,
        mut query: impl FnMut(f64, f64) -> Option<WidgetInspectionPayload>,
    ) -> usize {
        let mut answers = 0;
        for y in (0..height).step_by(step_y) {
            for x in (0..width).step_by(step_x) {
                let Some(answer) = query(f64::from(x), f64::from(y)) else {
                    continue;
                };
                answers += 1;
                for node in &answer.nodes {
                    if require_non_empty_nodes {
                        assert!(!node.label.is_empty(), "empty label at ({x}, {y})");
                        assert!(
                            !node.sources.is_empty(),
                            "{:?} at ({x}, {y}) has no source",
                            node.label
                        );
                    }
                    assert_sources_valid(
                        &node.sources,
                        page_prefix,
                        allow_shared,
                        &format!("{:?} at ({x}, {y})", node.label),
                    );
                }
            }
        }
        assert!(
            answers >= min_answers,
            "expected at least {min_answers} answered points, got {answers}"
        );
        answers
    }

    /// Verify out-of-bounds and non-finite coordinates return `None`.
    #[track_caller]
    pub fn assert_outside_unanswered(
        width: i32,
        height: i32,
        mut query: impl FnMut(f64, f64) -> Option<WidgetInspectionPayload>,
    ) {
        for (x, y) in [
            (-1.0, 10.0),
            (10.0, -1.0),
            (f64::from(width), 10.0),
            (10.0, f64::from(height)),
            (f64::from(width) + 1.0, 10.0),
            (10.0, f64::from(height) + 1.0),
            (f64::NAN, 10.0),
            (10.0, f64::NAN),
            (f64::INFINITY, 10.0),
            (10.0, f64::INFINITY),
        ] {
            assert!(
                query(x, y).is_none(),
                "outside point ({x}, {y}) should return None"
            );
        }
    }

    /// Verify bounded inventory truncation preserves `nodes_total`, clears `nodes_complete`,
    /// and maintains the parent-before-child forest invariant.
    #[track_caller]
    pub fn assert_bounded_inventory_truncates(
        complete: &WidgetInventoryPayload,
        cut: &WidgetInventoryPayload,
        limit: usize,
    ) {
        assert_eq!(cut.nodes.len(), limit);
        assert!(!cut.nodes_complete);
        assert_eq!(cut.nodes_total, complete.nodes_total);
        for (index, node) in cut.nodes.iter().enumerate() {
            assert!(
                node.parent.is_none_or(|parent| parent < index),
                "node {index} ({:?}) names parent {:?} out of forest order",
                node.label,
                node.parent
            );
        }
    }

    /// Assert a single-span region matches `area` scaled by `SCENE_UNITS_PER_PIXEL`.
    #[track_caller]
    pub fn assert_region_rect(region: &WidgetRegion, area: Rect) {
        assert_eq!(region.spans.len(), 1);
        let span = region.spans[0];
        assert_eq!(span.rectangle.x, area.x * SCENE_UNITS_PER_PIXEL);
        assert_eq!(span.rectangle.y, area.y * SCENE_UNITS_PER_PIXEL);
        assert_eq!(span.rectangle.width, area.width * SCENE_UNITS_PER_PIXEL);
        assert_eq!(span.rectangle.height, area.height * SCENE_UNITS_PER_PIXEL);
        assert_eq!(span.coverage, u8::MAX);
    }

    #[track_caller]
    pub fn inventory_by_id<'a>(inventory: &'a Inventory, identity: &str) -> &'a Node {
        assert!(inventory.nodes_complete, "inventory was truncated");
        let mut matches = inventory
            .nodes
            .iter()
            .filter(|node| node.control_id.as_deref() == Some(identity));
        let found = matches
            .next()
            .unwrap_or_else(|| panic!("{identity} is observed"));
        assert!(matches.next().is_none(), "{identity} is unique");
        found
    }

    #[track_caller]
    pub fn assert_node_text_value(node: &Node, text: &str, anchor: usize, cursor: usize) {
        assert_eq!(
            node.value,
            Some(Value::text(text, Some(TextSelection { anchor, cursor })))
        );
    }

    /// Find the first node matching `(role, label)` in a `WidgetInventoryPayload`.
    /// Matching by both role and label disambiguates headings and rows that truthfully share labels.
    #[track_caller]
    pub fn widget_node<'a>(
        inventory: &'a WidgetInventoryPayload,
        role: &str,
        label: &str,
    ) -> &'a WidgetInventoryNode {
        inventory
            .nodes
            .iter()
            .find(|node| node.role == role && node.label == label)
            .unwrap_or_else(|| panic!("no {role} called {label:?} in inventory"))
    }
}

pub mod form_helpers {
    use super::*;

    pub fn row<'a>(view: &'a View, id: &str) -> Option<&'a Row> {
        view.rows.iter().find(|row| row.id == id)
    }

    #[track_caller]
    pub fn require_row<'a>(view: &'a View, id: &str) -> &'a Row {
        row(view, id).unwrap_or_else(|| panic!("missing row {id:?}"))
    }

    #[track_caller]
    pub fn row_label<'a>(view: &'a View, id: &str) -> &'a str {
        &require_row(view, id).label
    }

    pub fn press(model: &mut impl Model, id: &str) {
        model.action(Action::Activate {
            id: id.to_owned(),
            fields: BTreeMap::new(),
        });
    }

    pub fn press_with(model: &mut impl Model, id: &str, fields: &[(&str, &str)]) {
        model.action(Action::Activate {
            id: id.to_owned(),
            fields: fields
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        });
    }

    pub fn edit(model: &mut impl Model, id: &str, value: &str) {
        model.action(Action::Edit {
            id: id.to_owned(),
            value: value.to_owned(),
        });
    }

    #[track_caller]
    pub fn dropdown<'a>(view: &'a View, id: &str) -> &'a DropdownRow {
        match &require_row(view, id).kind {
            RowKind::Dropdown(dropdown) => dropdown,
            other => panic!("row {id:?} is not a dropdown: {other:?}"),
        }
    }

    #[track_caller]
    pub fn dropdown_labels(view: &View, id: &str) -> Vec<String> {
        dropdown(view, id)
            .options
            .iter()
            .map(|option| option.label.clone())
            .collect()
    }

    pub struct FrozenView(pub View);

    impl Model for FrozenView {
        fn view(&self) -> View {
            self.0.clone()
        }
        fn action(&mut self, _: Action) {}
        fn refresh(&mut self) {}
    }

    #[track_caller]
    pub fn render_form(
        title: &str,
        model: Box<dyn Model>,
        width: i32,
        height: i32,
    ) -> (form::App, Frame) {
        let mut app = form::App::new(
            Text::new().expect("compiled-in font"),
            title,
            model,
            Box::new(|| {}),
            crate::form::STYLE,
        );
        app.resized(width, height);
        let frame = Frame::render(app.width, app.height, 1, |canvas| {
            paint::frame(canvas, &app);
        });
        (app, frame)
    }
}

pub mod relay {
    use super::*;
    use serde_json::Value as JsonValue;

    pub type BoxedRelay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

    pub type Calls = Arc<Mutex<Vec<JsonValue>>>;

    pub fn static_reply(bytes: impl Into<Vec<u8>>) -> BoxedRelay {
        let bytes = bytes.into();
        Box::new(move |_| Ok(bytes.clone()))
    }

    pub fn unreachable_reply(reason: impl Into<String>) -> BoxedRelay {
        let reason = reason.into();
        Box::new(move |_| Err(NoAnswer::Unreachable(reason.clone())))
    }

    pub fn first_then_still_working(
        first_reply: impl Into<Vec<u8>>,
        still_working_reason: impl Into<String>,
    ) -> BoxedRelay {
        let first_reply = first_reply.into();
        let reason = still_working_reason.into();
        let called = Arc::new(Mutex::new(false));
        Box::new(move |_| {
            let mut first = called.lock().unwrap();
            if !*first {
                *first = true;
                Ok(first_reply.clone())
            } else {
                Err(NoAnswer::StillWorking(reason.clone()))
            }
        })
    }

    pub fn queued(replies: impl Into<VecDeque<Result<Vec<u8>, NoAnswer>>>) -> (BoxedRelay, Calls) {
        let queue = Arc::new(Mutex::new(replies.into()));
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let relay: BoxedRelay = Box::new(move |body| {
            let request: JsonValue = serde_json::from_slice(body).expect("JSON request");
            recorded.lock().unwrap().push(request);
            queue
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected extra desktop request")
        });
        (relay, calls)
    }

    pub fn recording(
        mut handler: impl FnMut(&JsonValue) -> Result<Vec<u8>, NoAnswer> + Send + 'static,
    ) -> (BoxedRelay, Calls) {
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let relay: BoxedRelay = Box::new(move |body| {
            let request: JsonValue = serde_json::from_slice(body).expect("JSON request");
            let reply = handler(&request);
            recorded.lock().unwrap().push(request);
            reply
        });
        (relay, calls)
    }
}

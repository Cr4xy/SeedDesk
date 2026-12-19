//! Shared test doubles and window harness for `seeddesk-app-window` unit tests.

use std::ops::{Deref, DerefMut};
use std::time::Duration;

use seeddesk_app_ui::stall::SeedDeskComponent;
use seeddesk_ui::accessibility as engine;

use crate::about::Info;
use crate::field::Field;
use crate::field_input::{Host, Metrics, View};
use crate::geom::Rect;
use crate::shell::test::TestWindow;
use crate::shell::{
    Application, Desk, DragEnd, Frame, Key, PointerEvent, PointerEventKind, PressId,
    TabletToolEvent, TabletToolEventKind, Target, Touch, Window, WindowId, BTN_LEFT,
};

#[derive(Clone, Copy)]
pub struct Mono(pub i32);

pub const MONO_8: Mono = Mono(8);
pub const MONO_10: Mono = Mono(10);

impl Metrics for Mono {
    fn measure(&self, text: &str, _: f32) -> i32 {
        i32::try_from(text.chars().count()).unwrap_or(i32::MAX) * self.0
    }
}

pub struct FieldSlot<'a> {
    pub field: Option<&'a mut Field>,
    pub text: &'a dyn Metrics,
    pub area: Rect,
    pub size: f32,
}

impl<'a> FieldSlot<'a> {
    pub fn some(field: &'a mut Field, text: &'a dyn Metrics, area: Rect, size: f32) -> Self {
        Self::when(true, field, text, area, size)
    }

    pub fn when(
        active: bool,
        field: &'a mut Field,
        text: &'a dyn Metrics,
        area: Rect,
        size: f32,
    ) -> Self {
        Self {
            field: active.then_some(field),
            text,
            area,
            size,
        }
    }
}

impl Host for FieldSlot<'_> {
    fn text_field(&self) -> Option<View<'_>> {
        self.field.as_deref().map(|field| View {
            field,
            text: self.text,
            area: self.area,
            size: self.size,
        })
    }

    fn text_field_mut(&mut self) -> Option<&mut Field> {
        self.field.as_deref_mut()
    }
}

pub struct SingleField {
    pub field: Field,
    pub active: bool,
    pub area: Rect,
    pub size: f32,
    pub text: &'static dyn Metrics,
    pub focus_on_click: bool,
    pub content_changes: usize,
    pub model: String,
}

impl Default for SingleField {
    fn default() -> Self {
        Self::new(Rect::new(0, 0, 0, 0), 12.0, &MONO_8)
    }
}

impl SingleField {
    pub fn new(area: Rect, size: f32, text: &'static dyn Metrics) -> Self {
        Self {
            field: Field::new(""),
            active: false,
            area,
            size,
            text,
            focus_on_click: false,
            content_changes: 0,
            model: String::new(),
        }
    }

    pub fn with_text(mut self, initial: &str) -> Self {
        self.field = Field::new(initial);
        self.model = initial.to_owned();
        self
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub fn focusable(mut self) -> Self {
        self.focus_on_click = true;
        self
    }
}

impl Deref for SingleField {
    type Target = Field;
    fn deref(&self) -> &Field {
        &self.field
    }
}

impl DerefMut for SingleField {
    fn deref_mut(&mut self) -> &mut Field {
        &mut self.field
    }
}

impl Host for SingleField {
    fn text_field(&self) -> Option<View<'_>> {
        self.active.then_some(View {
            field: &self.field,
            text: self.text,
            area: self.area,
            size: self.size,
        })
    }

    fn text_field_mut(&mut self) -> Option<&mut Field> {
        self.active.then_some(&mut self.field)
    }

    fn text_field_changed(&mut self) {
        self.model = self.field.text().to_owned();
        self.content_changes += 1;
    }

    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if !self.focus_on_click {
            return false;
        }
        self.active = self.area.holds(x, y);
        self.active
    }
}

pub enum TestHost<'a> {
    None,
    Slot(FieldSlot<'a>),
    Single(&'a mut SingleField),
}

impl Host for TestHost<'_> {
    fn text_field(&self) -> Option<View<'_>> {
        match self {
            Self::None => None,
            Self::Slot(slot) => slot.text_field(),
            Self::Single(field) => field.text_field(),
        }
    }

    fn text_field_mut(&mut self) -> Option<&mut Field> {
        match self {
            Self::None => None,
            Self::Slot(slot) => slot.text_field_mut(),
            Self::Single(field) => field.text_field_mut(),
        }
    }

    fn text_field_changed(&mut self) {
        if let Self::Single(field) = self {
            field.text_field_changed();
        }
    }

    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        match self {
            Self::None | Self::Slot(_) => false,
            Self::Single(field) => field.focus_text_field_at(x, y),
        }
    }
}

macro_rules! hook_setters {
    ($($method:ident($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        $(
            pub fn $method(mut self, f: impl FnMut($($arg),*) $(-> $ret)? + 'static) -> Self {
                self.$method = Some(Box::new(f));
                self
            }
        )*
    };
}

/// Configurable `Application` double that delegates to `S` and optional hooks.
#[allow(clippy::type_complexity)]
pub struct TestApp<S: 'static = ()> {
    pub state: S,
    about: Option<Info>,
    on_fields: Option<Box<dyn for<'a> FnMut(&'a mut S, WindowId) -> TestHost<'a>>>,
    on_paint: Option<Box<dyn FnMut(&mut S, WindowId, &mut Frame<'_>)>>,
    on_present: Option<Box<dyn FnMut(&mut S, WindowId, &mut Target<'_, Self>)>>,
    on_key: Option<Box<dyn FnMut(&mut S, &mut Desk<Self>, WindowId, &Key<'_>) -> bool>>,
    on_pointer: Option<Box<dyn FnMut(&mut S, &mut Desk<Self>, WindowId, &PointerEvent) -> bool>>,
    on_touch: Option<Box<dyn FnMut(&mut S, &mut Desk<Self>, WindowId, Touch) -> bool>>,
    on_tablet_tool:
        Option<Box<dyn FnMut(&mut S, &mut Desk<Self>, WindowId, TabletToolEvent) -> bool>>,
    on_field_changed: Option<Box<dyn FnMut(&mut S, &mut Desk<Self>, WindowId)>>,
    on_close_requested: Option<Box<dyn FnMut(&mut S, &mut Desk<Self>, WindowId)>>,
    on_window_closed: Option<Box<dyn FnMut(&mut S, &mut Desk<Self>, WindowId)>>,
    on_closing: Option<Box<dyn FnMut(&mut S, &mut Desk<Self>)>>,
    on_drag_ended: Option<Box<dyn FnMut(&mut S, &mut Desk<Self>, DragEnd)>>,
    on_press_origin: Option<Box<dyn FnMut(&mut S, &mut Desk<Self>, WindowId, PressId, bool)>>,
    on_inventory:
        Option<Box<dyn FnMut(&mut S, &Desk<Self>, WindowId, u32) -> Option<serde_json::Value>>>,
    on_inspect: Option<
        Box<dyn FnMut(&mut S, &Desk<Self>, WindowId, f64, f64) -> Option<serde_json::Value>>,
    >,
}

impl<S: 'static> TestApp<S> {
    pub fn new(state: S) -> Self {
        Self {
            state,
            about: None,
            on_fields: None,
            on_paint: None,
            on_present: None,
            on_key: None,
            on_pointer: None,
            on_touch: None,
            on_tablet_tool: None,
            on_field_changed: None,
            on_close_requested: None,
            on_window_closed: None,
            on_closing: None,
            on_drag_ended: None,
            on_press_origin: None,
            on_inventory: None,
            on_inspect: None,
        }
    }

    pub fn with_about(mut self, info: Info) -> Self {
        self.about = Some(info);
        self
    }

    pub fn on_fields(
        mut self,
        f: impl for<'a> FnMut(&'a mut S, WindowId) -> TestHost<'a> + 'static,
    ) -> Self {
        self.on_fields = Some(Box::new(f));
        self
    }

    hook_setters! {
        on_paint(&mut S, WindowId, &mut Frame<'_>);
        on_present(&mut S, WindowId, &mut Target<'_, Self>);
        on_key(&mut S, &mut Desk<Self>, WindowId, &Key<'_>) -> bool;
        on_pointer(&mut S, &mut Desk<Self>, WindowId, &PointerEvent) -> bool;
        on_touch(&mut S, &mut Desk<Self>, WindowId, Touch) -> bool;
        on_tablet_tool(&mut S, &mut Desk<Self>, WindowId, TabletToolEvent) -> bool;
        on_field_changed(&mut S, &mut Desk<Self>, WindowId);
        on_close_requested(&mut S, &mut Desk<Self>, WindowId);
        on_window_closed(&mut S, &mut Desk<Self>, WindowId);
        on_closing(&mut S, &mut Desk<Self>);
        on_drag_ended(&mut S, &mut Desk<Self>, DragEnd);
        on_press_origin(&mut S, &mut Desk<Self>, WindowId, PressId, bool);
        on_inventory(&mut S, &Desk<Self>, WindowId, u32) -> Option<serde_json::Value>;
        on_inspect(&mut S, &Desk<Self>, WindowId, f64, f64) -> Option<serde_json::Value>;
    }
}

impl<S: 'static> Deref for TestApp<S> {
    type Target = S;
    fn deref(&self) -> &S {
        &self.state
    }
}

impl<S: 'static> DerefMut for TestApp<S> {
    fn deref_mut(&mut self) -> &mut S {
        &mut self.state
    }
}

impl<S: 'static> Application for TestApp<S> {
    type Fields<'a> = TestHost<'a>;
    fn about(&self) -> Option<Info> {
        self.about
    }
    fn fields(&mut self, w: WindowId) -> TestHost<'_> {
        self.on_fields
            .as_mut()
            .map_or(TestHost::None, |f| f(&mut self.state, w))
    }
    fn paint(&mut self, w: WindowId, frame: &mut Frame<'_>) {
        if let Some(f) = &mut self.on_paint {
            f(&mut self.state, w, frame);
        }
    }
    fn present(&mut self, w: WindowId, target: &mut Target<'_, Self>) {
        if let Some(mut f) = self.on_present.take() {
            f(&mut self.state, w, target);
            self.on_present = Some(f);
        } else {
            target.paint(|frame| self.paint(w, frame));
        }
    }
    fn key(&mut self, d: &mut Desk<Self>, w: WindowId, k: &Key<'_>) -> bool {
        self.on_key
            .as_mut()
            .is_some_and(|f| f(&mut self.state, d, w, k))
    }
    fn pointer(&mut self, d: &mut Desk<Self>, w: WindowId, e: &PointerEvent) -> bool {
        self.on_pointer
            .as_mut()
            .is_some_and(|f| f(&mut self.state, d, w, e))
    }
    fn touch(&mut self, d: &mut Desk<Self>, w: WindowId, e: Touch) -> bool {
        self.on_touch
            .as_mut()
            .is_some_and(|f| f(&mut self.state, d, w, e))
    }
    fn tablet_tool(&mut self, d: &mut Desk<Self>, w: WindowId, e: TabletToolEvent) -> bool {
        self.on_tablet_tool
            .as_mut()
            .is_some_and(|f| f(&mut self.state, d, w, e))
    }
    fn field_changed(&mut self, d: &mut Desk<Self>, w: WindowId) {
        if let Some(f) = &mut self.on_field_changed {
            f(&mut self.state, d, w);
        }
    }
    fn close_requested(&mut self, d: &mut Desk<Self>, w: WindowId) {
        if let Some(f) = &mut self.on_close_requested {
            f(&mut self.state, d, w);
        } else {
            d.close(w);
        }
    }
    fn window_closed(&mut self, d: &mut Desk<Self>, w: WindowId) {
        if let Some(f) = &mut self.on_window_closed {
            f(&mut self.state, d, w);
        }
    }
    fn closing(&mut self, d: &mut Desk<Self>) {
        if let Some(f) = &mut self.on_closing {
            f(&mut self.state, d);
        }
    }
    fn drag_ended(&mut self, d: &mut Desk<Self>, end: DragEnd) {
        if let Some(f) = &mut self.on_drag_ended {
            f(&mut self.state, d, end);
        }
    }
    fn press_origin(&mut self, d: &mut Desk<Self>, w: WindowId, p: PressId, persons: bool) {
        if let Some(f) = &mut self.on_press_origin {
            f(&mut self.state, d, w, p, persons);
        }
    }
    fn inventory(
        &mut self,
        d: &Desk<Self>,
        w: WindowId,
        max: u32,
    ) -> impl seeddesk_app_ui::inventory::InventoryAnswer {
        self.on_inventory
            .as_mut()
            .and_then(|f| f(&mut self.state, d, w, max))
    }
    fn inspect(
        &mut self,
        d: &Desk<Self>,
        w: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        self.on_inspect
            .as_mut()
            .and_then(|f| f(&mut self.state, d, w, x, y))
    }
}

#[track_caller]
pub fn open_app<A: Application>(id: &str, window: Window, app: A) -> TestWindow<A> {
    open_with(id, window, |_, _| app)
}

#[track_caller]
pub fn open_with<A: Application>(
    id: &str,
    window: Window,
    make: impl FnOnce(&mut Desk<A>, WindowId) -> A,
) -> TestWindow<A> {
    let component = SeedDeskComponent::from_id(id).expect("valid test component id");
    TestWindow::open(component, window, make)
}

#[track_caller]
pub fn forward_tablet_as_pointer<A: Application>(
    desk: &mut Desk<A>,
    window: WindowId,
    event: &TabletToolEvent,
    include_up: bool,
) {
    let kind = match event.kind {
        TabletToolEventKind::Down { serial } => Some(PointerEventKind::Press {
            serial,
            time: event.time,
            button: BTN_LEFT,
        }),
        TabletToolEventKind::Motion => Some(PointerEventKind::Motion { time: event.time }),
        TabletToolEventKind::Up if include_up => Some(PointerEventKind::Release {
            serial: 0,
            time: event.time,
            button: BTN_LEFT,
        }),
        TabletToolEventKind::Cancel => Some(PointerEventKind::Leave { serial: 0 }),
        _ => None,
    };
    if let Some(kind) = kind {
        let position = event.sample.position.unwrap_or_default();
        desk.forward_pointer(window, PointerEvent { position, kind });
    }
}

pub struct NeverBus;

impl engine::Bus for NeverBus {
    fn unique_name(&self) -> &str {
        unreachable!()
    }
    fn send(&mut self, _: engine::Message) -> std::io::Result<u32> {
        unreachable!()
    }
    fn wait_for_message(&mut self, _: Duration) -> std::io::Result<Option<engine::Message>> {
        unreachable!()
    }
}

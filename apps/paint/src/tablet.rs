//! Source pen samples draw a variable-width stroke over one undo snapshot.
use super::{App, Target};
use crate::{
    geom::Rect,
    image::{Coverage, Image, Paint, TRANSPARENT},
    tool::{Settings, Tool},
    view::Placement,
};
use seeddesk_app_ui::contact::ToolPointers;
use seeddesk_app_window::shell::{
    TabletToolEvent, TabletToolEventKind as Kind, TabletToolId, TabletToolType, BTN_RIGHT,
};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Input {
    pub(super) active: Option<(TabletToolId, Stroke)>,
    controls: ToolPointers<()>,
    secondary: BTreeSet<(TabletToolId, u32)>,
    last: Option<TabletToolEvent>,
    pointers: Vec<seeddesk_app_window::shell::PointerEvent>,
}
/// One base and one coverage mask, just as a mouse stroke keeps. Segments
/// visit only their own bounding box; sample history is not copied or replayed.
pub(super) struct Stroke {
    base: Image,
    mask: Coverage,
    settings: Settings,
    erase: bool,
    placement: Placement,
    last: ((f64, f64), f64),
    announced: bool,
    sampled: bool,
}
impl Stroke {
    fn new(
        image: &Image,
        settings: Settings,
        erase: bool,
        placement: Placement,
        point: (f64, f64),
        pressure: f64,
    ) -> Result<Self, crate::messages::Notice> {
        Ok(Self {
            base: image.clone(),
            mask: Coverage::over(image.bounds())?,
            settings,
            erase,
            placement,
            last: (point, pressure),
            announced: false,
            sampled: false,
        })
    }
    /// Draws the pen segment to point and returns its dirty rect. On OOM, retains the partial
    /// stroke drawn up to the prior sample and ends the stroke.
    fn sample(
        &mut self,
        image: &mut Image,
        point: (f64, f64),
        pressure: f64,
    ) -> Result<Rect, crate::messages::Notice> {
        if self.sampled && self.last == (point, pressure) {
            return Ok(Rect::default());
        }
        self.sampled = true;
        let radius = f64::from(self.settings.size.max(1)) / 2.;
        let softness = self.settings.edge.feather(1.);
        let area = self.mask.lay_pressure(
            self.last.0,
            point,
            (radius * self.last.1, radius * pressure),
            softness,
        );
        self.last = (point, pressure);
        let (colour, paint) = if self.erase {
            (TRANSPARENT, Paint::Replace)
        } else if self.settings.edge == crate::tool::Edge::Highlight {
            (self.settings.ink(), Paint::Highlight)
        } else {
            (self.settings.ink(), Paint::Over)
        };
        image.compose(&self.base, area, &[&self.mask], colour, paint)?;
        Ok(area)
    }
    fn window_damage(&self, area: Rect) -> Rect {
        let left = self
            .placement
            .window_point(f64::from(area.x), f64::from(area.y));
        let right = self
            .placement
            .window_point(f64::from(area.right()), f64::from(area.bottom()));
        Rect::new(
            left.0.floor() as i32 - 1,
            left.1.floor() as i32 - 1,
            (right.0 - left.0).ceil() as i32 + 3,
            (right.1 - left.1).ceil() as i32 + 3,
        )
    }
}
fn pressure(event: TabletToolEvent) -> f64 {
    event
        .sample
        .pressure
        .filter(|v| v.is_finite())
        .unwrap_or(1.)
        .clamp(0., 1.)
}
impl App {
    /// The last source sample is available to presentation without changing
    /// the shape-rotation setting named Tilt.
    #[allow(dead_code)]
    pub fn tablet_sample(&self) -> Option<TabletToolEvent> {
        self.pen.last
    }

    pub fn tablet_controls_own(&self, tool: TabletToolId) -> bool {
        self.pen.controls.owns(tool.0 as i32)
            || self
                .pen
                .active
                .as_ref()
                .is_some_and(|(owner, _)| *owner == tool)
    }
    fn pen_pressure_at(&self, event: TabletToolEvent) -> bool {
        (event.tool_type == TabletToolType::Eraser
            || matches!(self.tool, Tool::Brush | Tool::Eraser))
            && event
                .sample
                .position
                .is_some_and(|at| self.target_at(at.0, at.1) == Some(Target::Picture))
            && self.floating.is_none()
            && self.polygon.is_none()
            && self.lettering.is_none()
            && self.dialog.is_none()
            && self.picking.is_none()
            && !self.document.standing()
            && !self.print.active()
    }
    fn pen_control_occupied(&self) -> bool {
        self.drag.is_some()
            || self.buttons.armed().is_some()
            || self.column_scroll.held()
            || self.view.is_held()
    }
    fn sample_pen(&mut self, event: TabletToolEvent) -> Option<Rect> {
        let at = event.sample.position?;
        let (owner, stroke) = self.pen.active.as_mut()?;
        if *owner != event.tool {
            return None;
        }
        let point = stroke.placement.image_point(at.0, at.1);
        let area = match stroke.sample(&mut self.image, point, pressure(event)) {
            Ok(area) => area,
            Err(trouble) => {
                // What the pen drew up to here stays, as one step to undo,
                // and the pen is free for a new stroke.
                self.finish_pen();
                self.report_trouble(trouble);
                return Some(self.layout().canvas);
            }
        };
        let damage = stroke.window_damage(area);
        let announce = !area.is_empty() && !stroke.announced;
        stroke.announced |= announce;
        if announce {
            self.touched();
        }
        (!area.is_empty()).then_some(damage.intersect(self.layout().canvas))
    }
    #[cfg(test)]
    pub fn tablet_tool(&mut self, event: TabletToolEvent) -> Option<Rect> {
        self.tablet_tool_owned(event, false)
    }
    pub fn tablet_tool_owned(
        &mut self,
        event: TabletToolEvent,
        external_occupied: bool,
    ) -> Option<Rect> {
        self.pen.last = Some(event);
        let id = event.tool.0 as i32;
        self.pen.controls.proximity(id, (), event.sample.position);
        if let Some(at) = event.sample.position {
            self.pen.controls.position(id, at);
        }
        let occupied =
            external_occupied || self.pen_control_occupied() || self.pen.active.is_some();
        let actions = match event.kind {
            Kind::Down { serial } => {
                if self.pen.active.is_some() {
                    return None;
                }
                let at = event.sample.position?;
                if !occupied
                    && !self.pen.controls.has_holds(id)
                    && !self.pen.controls.owns_pointer()
                    && self.pen_pressure_at(event)
                {
                    let placement = self.placement();
                    let point = placement.image_point(at.0, at.1);
                    let secondary = self
                        .pen
                        .secondary
                        .iter()
                        .any(|(tool, _)| *tool == event.tool);
                    let settings = self.draw_settings(secondary);
                    let erase =
                        event.tool_type == TabletToolType::Eraser || self.tool == Tool::Eraser;
                    let begun = Stroke::new(
                        &self.image,
                        settings,
                        erase,
                        placement,
                        point,
                        pressure(event),
                    )
                    .and_then(|mut stroke| {
                        stroke
                            .sample(&mut self.image, point, pressure(event))
                            .map(|area| (stroke, area))
                    });
                    let (mut stroke, area) = match begun {
                        Ok(begun) => begun,
                        Err(trouble) => {
                            self.report_trouble(trouble);
                            return None;
                        }
                    };
                    let damage = stroke.window_damage(area).intersect(self.layout().canvas);
                    if !area.is_empty() {
                        stroke.announced = true;
                        self.touched();
                    }
                    self.pen.active = Some((event.tool, stroke));
                    return (!area.is_empty()).then_some(damage);
                }
                self.pen
                    .controls
                    .tip(id, true, Some(serial), event.time, occupied)
            }
            Kind::Motion => {
                let at = event.sample.position?;
                if self.pen.active.is_some() {
                    return self.sample_pen(event);
                }
                self.pen.controls.motion(id, at, event.time)
            }
            Kind::Up => {
                if self
                    .pen
                    .active
                    .as_ref()
                    .is_some_and(|(owner, _)| *owner == event.tool)
                {
                    // The final tablet frame can carry motion and pressure
                    // together with Up, without a separate Motion callback.
                    let damage = self.sample_pen(event);
                    self.finish_pen();
                    return damage;
                }
                self.pen.controls.tip(id, false, None, event.time, occupied)
            }
            Kind::Button {
                serial,
                button,
                pressed,
            } => {
                if matches!(button, 331 | BTN_RIGHT) {
                    if pressed {
                        self.pen.secondary.insert((event.tool, button));
                    } else {
                        self.pen.secondary.remove(&(event.tool, button));
                    }
                }
                if self.pen.active.is_none()
                    && (self.pen.controls.has_holds(id) || !self.pen_pressure_at(event))
                {
                    self.pen
                        .controls
                        .button(id, button, pressed, serial, event.time, occupied)
                } else {
                    Vec::new()
                }
            }
            Kind::Cancel | Kind::Removed | Kind::ProximityOut => {
                self.pen.secondary.retain(|(tool, _)| *tool != event.tool);
                if self
                    .pen
                    .active
                    .as_ref()
                    .is_some_and(|(owner, _)| *owner == event.tool)
                {
                    self.finish_pen();
                }
                self.pen.controls.cancel_id(id)
            }
            _ => Vec::new(),
        };
        self.pen.pointers.extend(actions.into_iter().map(|action| {
            seeddesk_app_window::shell::PointerEvent {
                position: action.position,
                kind: action.kind,
            }
        }));
        None
    }
    pub fn take_tablet_pointers(&mut self) -> Vec<seeddesk_app_window::shell::PointerEvent> {
        std::mem::take(&mut self.pen.pointers)
    }
    /// A tip-up or cancellation retains the visible stroke as exactly one
    /// undo step. Document changes are announced at stroke boundaries only.
    pub(super) fn finish_pen(&mut self) {
        if let Some((_, stroke)) = self.pen.active.take() {
            if self.image != stroke.base {
                self.remember(stroke.base);
                self.touched();
                self.redraw = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{started_app as app, tablet_event};
    use seeddesk_app_window::shell::{PointerEventKind, BTN_LEFT, BTN_RIGHT};
    fn event(
        kind: Kind,
        at: (f64, f64),
        pressure: f64,
        tool_type: TabletToolType,
    ) -> TabletToolEvent {
        tablet_event(
            TabletToolId(1),
            tool_type,
            kind,
            at,
            pressure,
            Some((20., -10.)),
        )
    }
    fn pen(app: &mut App, kind: Kind, at: (f64, f64), pressure: f64) -> Option<Rect> {
        app.tablet_tool(event(kind, at, pressure, TabletToolType::Pen))
    }
    fn pen_button(
        app: &mut App,
        serial: u32,
        button: u32,
        pressed: bool,
        at: (f64, f64),
        pressure: f64,
    ) {
        pen(
            app,
            Kind::Button {
                serial,
                button,
                pressed,
            },
            at,
            pressure,
        );
    }
    #[test]
    fn pressure_changes_width_without_replaying_or_darkening_a_stroke() {
        let mut image = Image::new(80, 40, crate::image::WHITE).unwrap();
        let mut app = app();
        app.image = image.clone();
        let settings = Settings {
            size: 20,
            opacity: 50,
            ..Default::default()
        };
        let mut stroke =
            Stroke::new(&image, settings, false, app.placement(), (10., 20.), 0.2).unwrap();
        let first = stroke.sample(&mut image, (10., 20.), 0.2).unwrap();
        assert!(first.width < image.width());
        assert_eq!(image.pixel(10, 25), crate::image::WHITE);
        let narrow = image.pixel(10, 20);
        let storage = image.storage_identity();
        stroke.sample(&mut image, (50., 20.), 1.).unwrap();
        assert_ne!(image.pixel(50, 25), crate::image::WHITE);
        assert_eq!(
            image.storage_identity(),
            storage,
            "source samples reuse the writable pixel allocation"
        );
        assert_eq!(
            image.pixel(10, 20),
            narrow,
            "overlap uses original pixels and maximum coverage"
        );
        let before = image.clone();
        stroke.sample(&mut image, (50., 20.), 1.).unwrap();
        assert_eq!(image, before);
    }
    #[test]
    fn pen_cancel_keeps_one_undo_and_eraser_does_not_change_selected_tool() {
        let mut app = app();
        app.settings.size = 20;
        let before = app.image.clone();
        let at = app.placement().window_point(30., 30.);
        pen(&mut app, Kind::Down { serial: 4 }, at, 0.5);
        assert_ne!(app.image, before);
        assert!(!app.can_undo());
        pen(&mut app, Kind::Cancel, at, 0.);
        assert!(app.can_undo());
        app.undo_step();
        assert_eq!(app.image, before);
        assert!(!app.can_undo());
        app.tablet_tool(event(
            Kind::Down { serial: 5 },
            at,
            1.,
            TabletToolType::Eraser,
        ));
        app.tablet_tool(event(Kind::Up, at, 0., TabletToolType::Eraser));
        assert_eq!(app.tool, Tool::Brush);
        assert_eq!(app.image.pixel(30, 30), TRANSPARENT);
        assert_eq!(app.settings.tilt, 0);
        assert_eq!(app.tablet_sample().unwrap().sample.tilt, Some((20., -10.)));
        app.undo_step();
        assert_eq!(app.image, before);
    }
    #[test]
    fn a_pen_refused_its_memory_draws_nothing_or_keeps_what_it_drew_as_one_step() {
        use crate::image::{refusal, Storage};
        for storage in [Storage::Mask, Storage::Pixels] {
            let mut app = app();
            app.settings.size = 20;
            let before = app.image.clone();
            let revision = app.document.revision();
            let at = app.placement().window_point(30., 30.);
            refusal::refuse(storage, 0);
            pen(&mut app, Kind::Down { serial: 4 }, at, 0.5);
            assert!(!refusal::pending(), "the pen never asked for {storage:?}");
            assert!(app.pen.active.is_none(), "{storage:?}");
            assert_eq!(app.image, before, "{storage:?}");
            assert_eq!(app.document.revision(), revision, "{storage:?}");
            assert!(!app.can_undo(), "{storage:?}");
            assert!(app.status.is_trouble(), "{}", app.status.text());
        }
        let mut app = app();
        app.settings.size = 20;
        let before = app.image.clone();
        let start = app.placement().window_point(30., 30.);
        let middle = app.placement().window_point(50., 30.);
        let end = app.placement().window_point(80., 30.);
        pen(&mut app, Kind::Down { serial: 4 }, start, 0.5);
        pen(&mut app, Kind::Motion, middle, 0.5);
        // Held as a recovery copy would hold it, so the next sample needs
        // pixels of its own.
        let drawn = app.image.clone();
        refusal::refuse(Storage::Pixels, 0);
        pen(&mut app, Kind::Motion, end, 0.5);
        assert!(!refusal::pending());
        assert!(app.pen.active.is_none());
        assert_eq!(app.image, drawn);
        assert!(app.status.is_trouble(), "{}", app.status.text());
        pen(&mut app, Kind::Up, end, 0.);
        assert_eq!(app.image, drawn);
        app.undo_step();
        assert_eq!(app.image, before, "one undo takes the whole stroke back");
    }
    #[test]
    fn final_up_frame_samples_its_last_segment_and_retains_one_undo() {
        let mut app = app();
        app.settings.size = 20;
        let before = app.image.clone();
        let start = app.placement().window_point(30., 30.);
        let end = app.placement().window_point(80., 30.);
        pen(&mut app, Kind::Down { serial: 4 }, start, 0.3);
        assert_eq!(app.image.pixel(60, 30), before.pixel(60, 30));
        assert!(pen(&mut app, Kind::Up, end, 0.).is_some());
        assert_ne!(app.image.pixel(60, 30), before.pixel(60, 30));
        app.undo_step();
        assert_eq!(app.image, before);
        assert!(!app.can_undo());
    }
    #[test]
    fn default_and_remapped_secondary_buttons_release_and_cancel_cleanly() {
        for button in [331, BTN_RIGHT] {
            let mut app = app();
            app.settings.size = 10;
            app.secondary = 0xffff0000;
            let at = app.placement().window_point(30., 30.);
            pen_button(&mut app, 1, button, true, at, 1.);
            pen(&mut app, Kind::Down { serial: 2 }, at, 1.);
            pen(&mut app, Kind::Up, at, 0.);
            assert_eq!(app.image.pixel(30, 30), app.secondary);
            pen_button(&mut app, 3, button, false, at, 0.);
            let at = app.placement().window_point(80., 30.);
            pen(&mut app, Kind::Down { serial: 4 }, at, 1.);
            pen(&mut app, Kind::Up, at, 0.);
            assert_eq!(app.image.pixel(80, 30), app.settings.colour);
            pen_button(&mut app, 5, button, true, at, 1.);
            pen(&mut app, Kind::Cancel, at, 0.);
            let at = app.placement().window_point(130., 30.);
            pen(&mut app, Kind::Down { serial: 6 }, at, 1.);
            pen(&mut app, Kind::Up, at, 0.);
            assert_eq!(app.image.pixel(130, 30), app.settings.colour);
        }
    }
    #[test]
    fn rich_pen_does_not_replace_an_armed_control_or_pointer_stroke() {
        let mut app = app();
        let before = app.image.clone();
        let original = Target::Opacity(75);
        app.buttons.press(Some(original));
        for at in [app.placement().window_point(30., 30.), (10., 10.)] {
            pen(&mut app, Kind::Down { serial: 7 }, at, 1.);
            pen(&mut app, Kind::Cancel, at, 0.);
            assert_eq!(app.buttons.armed(), Some(&original));
            assert_eq!(app.image, before);
            assert!(app.pen.active.is_none());
        }
        app.buttons.cancel();
        let at = app.placement().window_point(30., 30.);
        app.pointer_pressed(at.0, at.1, false);
        let drawn = app.image.clone();
        pen(&mut app, Kind::Down { serial: 8 }, at, 1.);
        assert_eq!(app.image, drawn);
        assert!(app.pen.active.is_none());
        assert!(
            app.drag.is_some(),
            "the existing pointer stroke still owns its release"
        );
    }
    #[test]
    fn mapped_barrel_and_tip_keep_their_original_logical_codes() {
        let mut app = app();
        app.tool = Tool::Line;
        let at = app.placement().window_point(30., 30.);
        pen_button(&mut app, 1, BTN_RIGHT, true, at, 1.);
        assert!(app.take_tablet_pointers().iter().any(|e| matches!(
            e.kind,
            PointerEventKind::Press {
                button: BTN_RIGHT,
                ..
            }
        )));
        pen(&mut app, Kind::Down { serial: 2 }, at, 1.);
        assert!(app.take_tablet_pointers().iter().any(|e| matches!(
            e.kind,
            PointerEventKind::Press {
                button: BTN_LEFT,
                ..
            }
        )));
        pen_button(&mut app, 3, BTN_RIGHT, false, at, 0.);
        assert!(app.take_tablet_pointers().iter().any(|e| matches!(
            e.kind,
            PointerEventKind::Release {
                button: BTN_RIGHT,
                ..
            }
        )));
        pen(&mut app, Kind::Up, at, 0.);
        assert!(app.take_tablet_pointers().iter().any(|e| matches!(
            e.kind,
            PointerEventKind::Release {
                button: BTN_LEFT,
                ..
            }
        )));
    }
    #[test]
    fn hybrid_primary_barrel_and_tip_share_one_field_hold() {
        let mut app = app();
        let at = (10., 10.);
        pen_button(&mut app, 1, BTN_LEFT, true, at, 0.);
        let first = app.take_tablet_pointers();
        assert_eq!(
            first
                .iter()
                .filter(|e| matches!(e.kind, PointerEventKind::Press { .. }))
                .count(),
            1
        );
        pen(&mut app, Kind::Down { serial: 2 }, at, 0.);
        assert!(app.take_tablet_pointers().is_empty());
        pen(&mut app, Kind::Up, at, 0.);
        assert!(app.take_tablet_pointers().is_empty());
        pen_button(&mut app, 3, BTN_LEFT, false, at, 0.);
        let ended = app.take_tablet_pointers();
        assert_eq!(
            ended
                .iter()
                .filter(|e| matches!(e.kind, PointerEventKind::Release { serial: 3, .. }))
                .count(),
            1
        );
    }
}

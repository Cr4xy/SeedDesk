//! Camera page view: delegates all changes to [`Model`], renders app names verbatim from the
//! desktop authority, and describes active use as "open" (never "recording"). Lasting changes
//! require desktop confirmation before taking effect, while Stop revokes immediately.

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::{wrap, Align, Text};
use seeddesk_app_drawing::widget::{
    build_id, label_of, Hierarchy, WidgetInspectionPayload, WidgetInteractionState,
    WidgetInventoryNode, WidgetInventoryPayload, WidgetRegion, WidgetSource, WidgetValue,
    MAX_INVENTORY_NODES,
};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::camera_portal::{
    CameraBackendStatus, CameraError, CameraPermission, CameraPersistenceStatus, CameraSnapshot,
};
use seeddesk_app_services::regional::{self, Catalog, OwnedMessage};
use seeddesk_app_widgets::choice::{self, RadioStyle};
use seeddesk_app_widgets::controls::{button, Look};
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Style, Words};
use seeddesk_ui::appearance::{metric, text_pixels};
use seeddesk_ui::moved_controls::MovedControls;
use seeddesk_ui::ButtonState;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use seeddesk_app_ui::inventory::WorkState;
use seeddesk_control_ui::form::Key;
use seeddesk_control_ui::key_of;

use super::model::{Action, Model, Selection};
use super::service::Failure;
use crate::page::Page;

pub const DRAW: WidgetSource = widget_source!(Draw);
pub const DEFINITION: WidgetSource = widget_source!(Definition);

const PERMISSIONS: [CameraPermission; 3] = [
    CameraPermission::Ask,
    CameraPermission::Allow,
    CameraPermission::Block,
];

static WORDS: Catalog = Catalog::new(
    "settings-camera",
    include_str!("camera-en.json"),
    include_str!("camera-de.json"),
)
.with_translations(&[
    (
        "fr",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-fr.json")),
    ),
    (
        "es",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-es.json")),
    ),
    (
        "pt_BR",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-pt_BR.json")),
    ),
    (
        "it",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-it.json")),
    ),
    (
        "nl",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-nl.json")),
    ),
    (
        "pl",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-pl.json")),
    ),
    (
        "ru",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-ru.json")),
    ),
    (
        "uk",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-uk.json")),
    ),
    (
        "tr",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-tr.json")),
    ),
    (
        "zh_CN",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-zh_CN.json")),
    ),
    (
        "ko",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-ko.json")),
    ),
    (
        "ja",
        seeddesk_app_services::regional::shared_translation!(include_str!("camera-ja.json")),
    ),
]);

fn text(key: &'static str) -> &'static str {
    regional::text(&WORDS, key)
}

fn permission_key(permission: CameraPermission) -> &'static str {
    match permission {
        CameraPermission::Ask => "ask",
        CameraPermission::Allow => "allow",
        CameraPermission::Block => "block",
    }
}

fn permission_label(permission: CameraPermission) -> &'static str {
    text(permission_key(permission))
}

// A failed Always block stays in force for this session only, so choosing it
// again is how the person retries saving it. A failed Allow or Forget leaves
// Ask in force for safety, which is not what was asked for and is never saved
// by pressing it.
fn retries_block(effective: CameraPermission, previous: CameraPermission) -> bool {
    effective == CameraPermission::Block && previous != CameraPermission::Block
}

// The controller retains typed outcomes, never frozen display strings. Resolve
// their complete owned templates only when laying out the current language.
fn decisions(key: &'static str, session: CameraPermission, saved: CameraPermission) -> String {
    let message = OwnedMessage::new(&WORDS, key, &[], None)
        .with_message_argument(
            "session",
            OwnedMessage::new(&WORDS, permission_key(session), &[], None),
        )
        .with_message_argument(
            "saved",
            OwnedMessage::new(&WORDS, permission_key(saved), &[], None),
        );
    regional::render_message(&message).expect("validated Camera decision template")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// One answer of a remembered app's lasting choice.
    Choice {
        chosen: bool,
    },
    Button,
    ReadAgain,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Control {
    area: Rect,
    label: String,
    kind: Kind,
    /// The request a press makes, bound to the identity it was shown for.
    action: Option<Action>,
    control_id: String,
    row: Option<Selection>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    area: Rect,
    label: String,
    detail: String,
    label_area: Rect,
    detail_area: Rect,
    selection: Selection,
    control_id: String,
    value: WidgetValue,
}

#[derive(Clone, Debug)]
struct Label {
    area: Rect,
    text: String,
    size: f32,
    strong: bool,
    role: &'static str,
}

/// Exceptional top notice (failure or unsaved choice) that pushes controls down. Changes to
/// this—not scrolling, resizing, or language changes—start the moved-controls settling interval.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Notice {
    failure: Option<Failure>,
    unsaved: Option<(String, CameraPermission)>,
}

/// Where a control stands on the page (not scrolled) and what pressing it asks
/// for: a control that gains a request without moving has changed too.
type Placed = (Rect, Option<Action>);

type Observation = (Option<Notice>, Vec<(String, Placed)>);

#[derive(Clone, Debug, Default)]
struct Layout {
    viewport: Rect,
    status_bar: Rect,
    content_height: i32,
    words: Vec<Label>,
    rows: Vec<Row>,
    controls: Vec<Control>,
}

pub struct CameraPage {
    text: Text,
    model: Model,
    width: i32,
    height: i32,
    scroll: ScrollView,
    hover: Option<usize>,
    pressed: Option<Control>,
    focus: Option<String>,
    keyboard: bool,
    pending: Option<Action>,
    moved: MovedControls<String, Placed, Option<Notice>>,
    /// What the guard last observed. Unchanged notices and controls are not
    /// observed again, so painting and pointer motion cost no guard scan.
    observed: Option<Observation>,
}

impl CameraPage {
    pub fn new(text: Text) -> Self {
        Self {
            text,
            model: Model::new(Arc::new(crate::wake::ring)),
            width: 0,
            height: 0,
            scroll: ScrollView::default(),
            hover: None,
            pressed: None,
            focus: None,
            keyboard: false,
            pending: None,
            moved: MovedControls::default(),
            observed: None,
        }
    }

    fn notice(&self) -> Option<Notice> {
        let unsaved = self
            .model
            .shown
            .as_ref()
            .and_then(|snapshot| match &snapshot.persistence {
                CameraPersistenceStatus::Failed {
                    principal,
                    previous,
                } => Some((principal.clone(), *previous)),
                _ => None,
            });
        let failure = self.model.failure.clone();
        (failure.is_some() || unsaved.is_some()).then_some(Notice { failure, unsaved })
    }

    fn guarded_layout(&mut self, now: Instant) -> Layout {
        let layout = self.layout();
        let offset = self.scroll.pixels();
        let observed: Observation = (
            self.notice(),
            layout
                .controls
                .iter()
                .map(|control| {
                    let area = control.area;
                    (
                        control.control_id.clone(),
                        (
                            Rect::new(area.x, area.y + offset, area.width, area.height),
                            control.action.clone(),
                        ),
                    )
                })
                .collect::<Vec<_>>(),
        );
        if self.observed.as_ref() != Some(&observed) {
            self.moved
                .observe(observed.0.clone(), observed.1.iter().cloned(), now);
            self.observed = Some(observed);
        }
        layout
    }

    /// Whether a pointer at this place on screen is over a control that moved
    /// and has not settled. Such input is consumed before ordinary hit testing.
    fn blocked(&self, layout: &Layout, x: f64, y: f64, now: Instant) -> bool {
        let page_y = y + f64::from(self.scroll.pixels());
        layout.viewport.holds(x, y)
            && self
                .moved
                .blocked_at(now, |(area, _)| area.holds(x, page_y))
    }

    fn enabled(&self) -> bool {
        !self.foreground_pending() && !self.model.awaiting_confirmation()
    }

    fn foreground_pending(&self) -> bool {
        self.model
            .foreground_work()
            .is_some_and(|work| work.state == WorkState::Pending)
    }

    fn line(&self) -> i32 {
        metric(20)
    }

    fn button_width(&self, label: &str) -> i32 {
        let style = crate::theme::button(Look::Plain, text_pixels(13.0));
        self.text.measure(label, style.label_size) + 2 * style.label_inset
    }

    fn row_words(&self, x: i32, y: i32, width: i32, detail: &str) -> (Rect, Rect) {
        let label = Rect::new(x, y, width.max(1), self.line());
        let lines = wrap(&self.text, detail, width.max(1), text_pixels(11.5))
            .len()
            .max(1);
        let detail = Rect::new(
            x,
            label.bottom(),
            width.max(1),
            self.line() * i32::try_from(lines).unwrap_or(1),
        );
        (label, detail)
    }

    fn layout(&self) -> Layout {
        let margin = metric(24);
        let status_height = metric(32);
        let scrollbar = metric(12);
        let viewport = Rect::new(
            0,
            0,
            self.width.max(1),
            (self.height - status_height).max(1),
        );
        let status_bar = Rect::new(0, viewport.bottom(), self.width.max(1), status_height);
        let inner = (self.width - 2 * margin - scrollbar).max(1);
        let mut layout = Layout {
            viewport,
            status_bar,
            ..Layout::default()
        };
        let mut y = margin;
        let top = -self.scroll.pixels();
        let place = |y: i32, height: i32| Rect::new(margin, top + y, inner, height);
        let paragraph = |layout: &mut Layout,
                         y: &mut i32,
                         text: &str,
                         size: f32,
                         strong: bool,
                         role: &'static str| {
            let lines = wrap(&self.text, text, inner, text_pixels(size))
                .len()
                .max(1);
            let height = self.line() * i32::try_from(lines).unwrap_or(1);
            layout.words.push(Label {
                area: place(*y, height),
                text: text.to_owned(),
                size,
                strong,
                role,
            });
            *y += height;
        };

        // The shared footer deliberately shortens long notices. Also lay out
        // their full wording in the scrollable page, including opaque detail.
        let status = self.status_words();
        if status.text.contains('\n') || self.text.measure(&status.text, text_pixels(13.0)) > inner
        {
            paragraph(&mut layout, &mut y, &status.text, 13.0, false, "status");
            y += metric(10);
        }

        let Some(snapshot) = self.model.shown.as_ref() else {
            let words = if self.model.failure.is_some() {
                text("read-failed")
            } else {
                text("reading")
            };
            paragraph(&mut layout, &mut y, words, 13.0, false, "status");
            if self.model.failure.is_some() {
                y += metric(10);
                layout.controls.push(Control {
                    area: Rect::new(
                        margin,
                        top + y,
                        self.button_width(text("read-again"))
                            .max(metric(120))
                            .min(inner),
                        metric(30),
                    ),
                    label: text("read-again").to_owned(),
                    kind: Kind::ReadAgain,
                    action: None,
                    control_id: "camera.read_again".to_owned(),
                    row: None,
                });
                y += metric(30);
            }
            layout.content_height = y + margin;
            return layout;
        };

        paragraph(
            &mut layout,
            &mut y,
            backend_words(snapshot.backend),
            13.0,
            false,
            "status",
        );
        y += metric(18);
        paragraph(
            &mut layout,
            &mut y,
            text("grants-heading"),
            15.0,
            true,
            "heading",
        );
        y += metric(4);
        // The list holds SeedDesk's own camera permissions. A program outside
        // any sandbox opens the camera device itself and never asks, so the
        // page says that it cannot appear here.
        paragraph(
            &mut layout,
            &mut y,
            text("grants-unsandboxed"),
            13.0,
            false,
            "text",
        );
        y += metric(6);
        let padding = metric(10);
        let gap = metric(8);
        let control_height = metric(30);
        let stop_width = self.button_width(text("stop")).max(metric(96)).min(inner);
        if snapshot.grants.is_empty() {
            paragraph(
                &mut layout,
                &mut y,
                text("grants-empty"),
                13.0,
                false,
                "text",
            );
        }
        for grant in &snapshot.grants {
            let detail = match grant.remote_count {
                0 => text("grant-idle").to_owned(),
                1 => text("grant-open").to_owned(),
                count => regional::plural_message(
                    &WORDS,
                    "grant-places",
                    count.into(),
                    &[("count", &regional::integer(count))],
                )
                .expect("validated Camera count"),
            };
            let (label_area, detail_area) = self.row_words(
                margin + padding,
                top + y + padding,
                inner - 3 * padding - stop_width,
                &detail,
            );
            let row_height =
                (detail_area.bottom() - (top + y) + padding).max(control_height + 2 * padding);
            let area = place(y, row_height);
            let identity = grant.id.to_string();
            layout.rows.push(Row {
                area,
                label: grant.label.clone(),
                detail,
                label_area,
                detail_area,
                selection: Selection::Grant(grant.id),
                control_id: format!("camera.grant.{identity}"),
                // The caller is descriptive only. Without one, the identity
                // stays explicitly unknown rather than guessed from a name.
                value: match grant.caller.filter(|caller| caller.validate()) {
                    Some(caller) => WidgetValue::resource(
                        "camera.grant",
                        &identity,
                        &format!("{}:{}", caller.pid, caller.start_ticks),
                    ),
                    None => WidgetValue::resource("", "", ""),
                },
            });
            layout.controls.push(Control {
                area: Rect::new(
                    area.right() - padding - stop_width,
                    area.y + (row_height - control_height) / 2,
                    stop_width,
                    control_height,
                ),
                label: text("stop").to_owned(),
                kind: Kind::Button,
                action: Some(Action::Stop { grant: grant.id }),
                control_id: format!("camera.stop.{identity}"),
                row: Some(Selection::Grant(grant.id)),
            });
            y += row_height + metric(4);
        }

        y += metric(22);
        paragraph(
            &mut layout,
            &mut y,
            text("entries-heading"),
            15.0,
            true,
            "heading",
        );
        paragraph(
            &mut layout,
            &mut y,
            text("entries-help"),
            13.0,
            false,
            "text",
        );
        y += metric(8);
        if snapshot.entries.is_empty() {
            paragraph(
                &mut layout,
                &mut y,
                text("entries-empty"),
                13.0,
                false,
                "text",
            );
        }
        let radio_style = RadioStyle::standard();
        for entry in &snapshot.entries {
            let unsaved = match &snapshot.persistence {
                CameraPersistenceStatus::Failed {
                    principal,
                    previous,
                } if *principal == entry.principal => Some(*previous),
                _ => None,
            };
            let detail = match unsaved {
                Some(previous) => decisions("entry-unsaved", entry.permission, previous),
                None => permission_label(entry.permission).to_owned(),
            };
            let (label_area, detail_area) = self.row_words(
                margin + padding,
                top + y + padding,
                inner - 2 * padding,
                &detail,
            );
            let retry_block =
                unsaved.is_some_and(|previous| retries_block(entry.permission, previous));
            let controls_start = layout.controls.len();
            for permission in PERMISSIONS {
                layout.controls.push(Control {
                    area: Rect::new(
                        0,
                        0,
                        choice::radio_width(&self.text, permission_label(permission), &radio_style)
                            + padding,
                        control_height,
                    ),
                    label: permission_label(permission).to_owned(),
                    kind: Kind::Choice {
                        chosen: entry.permission == permission,
                    },
                    action: (entry.permission != permission
                        || (retry_block && permission == CameraPermission::Block))
                        .then(|| Action::SetPermission {
                            principal: entry.principal.clone(),
                            permission,
                        }),
                    control_id: format!(
                        "camera.set.{}.{}",
                        match permission {
                            CameraPermission::Ask => "ask",
                            CameraPermission::Allow => "allow",
                            CameraPermission::Block => "block",
                        },
                        entry.principal
                    ),
                    row: Some(Selection::Permission(entry.principal.clone())),
                });
            }
            layout.controls.push(Control {
                area: Rect::new(
                    0,
                    0,
                    self.button_width(text("forget")).max(metric(96)),
                    control_height,
                ),
                label: text("forget").to_owned(),
                kind: Kind::Button,
                action: Some(Action::Forget {
                    principal: entry.principal.clone(),
                }),
                control_id: format!("camera.forget.{}", entry.principal),
                row: Some(Selection::Permission(entry.principal.clone())),
            });
            let left = margin + padding;
            let right = margin + inner - padding;
            let mut x = left;
            let mut controls_y = detail_area.bottom() + gap;
            for control in &mut layout.controls[controls_start..] {
                let width = control.area.width.min((right - left).max(1));
                if x > left && x + width > right {
                    x = left;
                    controls_y += control_height + gap;
                }
                control.area = Rect::new(x, controls_y, width, control_height);
                x += width + gap;
            }
            let entry_height = controls_y + control_height + padding - (top + y);
            layout.rows.push(Row {
                area: place(y, entry_height),
                label: entry.label.clone(),
                detail,
                label_area,
                detail_area,
                selection: Selection::Permission(entry.principal.clone()),
                control_id: format!("camera.entry.{}", entry.principal),
                value: WidgetValue::resource("camera.entry", &entry.principal, "remembered"),
            });
            y += entry_height + metric(4);
        }
        layout.content_height = y + margin;
        layout
    }

    fn extent(&self) -> Extent {
        let layout = self.layout();
        Extent::pixels(layout.content_height, layout.viewport.height)
    }

    /// The page's scrollbar while what it shows is taller than its viewport.
    /// Painting and the pointer share it, so a press takes hold of exactly
    /// the thumb that is drawn.
    fn scrollbar(&self, layout: &Layout) -> Option<(Scrollbar, Extent)> {
        let extent = Extent::pixels(layout.content_height, layout.viewport.height);
        (extent.content > extent.viewport).then(|| {
            let track = Rect::new(
                layout.viewport.right() - metric(12),
                layout.viewport.y,
                metric(12),
                layout.viewport.height,
            );
            (self.scroll.bar(track, extent), extent)
        })
    }

    fn label_of(snapshot: &CameraSnapshot, principal: &str) -> String {
        snapshot
            .entries
            .iter()
            .find(|entry| entry.principal == principal)
            .map(|entry| entry.label.clone())
            .or_else(|| {
                snapshot
                    .grants
                    .iter()
                    .find(|grant| grant.principal.as_deref() == Some(principal))
                    .map(|grant| grant.label.clone())
            })
            .unwrap_or_else(|| text("unknown-app").to_owned())
    }

    /// What the line along the bottom says: the request in flight, the
    /// question waiting on the screen, or what went wrong, which stays until
    /// the person makes another change.
    fn status_words(&self) -> Words {
        if self.model.awaiting_confirmation() {
            return Words::plain(text("confirm"));
        }
        if self.foreground_pending() {
            return Words::quiet(match &self.pending {
                Some(Action::Stop { .. }) => text("stopping"),
                Some(_) => text("changing"),
                None => text("reading"),
            });
        }
        let unsaved = self.model.shown.as_ref().and_then(|snapshot| {
            match &snapshot.persistence {
                CameraPersistenceStatus::Failed {
                    principal,
                    previous,
                } => {
                    let effective = snapshot
                        .entries
                        .iter()
                        .find(|entry| entry.principal == *principal)
                        .map_or(CameraPermission::Ask, |entry| entry.permission);
                    let mut shown = decisions("unsaved", effective, *previous);
                    if retries_block(effective, *previous) {
                        shown.push(' ');
                        shown.push_str(
                            &regional::render_message(
                                &OwnedMessage::new(&WORDS, "unsaved-retry-block", &[], None)
                                    .with_message_argument(
                                        "choice",
                                        OwnedMessage::new(&WORDS, "block", &[], None),
                                    ),
                            )
                            .expect("validated Camera retry template"),
                        );
                    }
                    // Opaque names (including long names or message-like bytes)
                    // never enter the bounded message formatter.
                    shown.push('\n');
                    shown.push_str(&Self::label_of(snapshot, principal));
                    Some(shown)
                }
                _ => None,
            }
        });
        if let Some(failure) = &self.model.failure {
            return Words::trouble(match failure {
                Failure::Refused(CameraError::PersistenceFailed) if unsaved.is_some() => {
                    unsaved.clone().unwrap_or_default()
                }
                failure => failure_words(failure).to_owned(),
            });
        }
        if let Some(unsaved) = unsaved {
            return Words::trouble(unsaved);
        }
        if self
            .model
            .shown
            .as_ref()
            .is_some_and(|s| s.persistence == CameraPersistenceStatus::Saving)
        {
            return Words::quiet(text("saving"));
        }
        if self.model.shown.is_some() {
            return Words::quiet(text("saved"));
        }
        Words::default()
    }

    fn status(&self, area: Rect) -> StatusLine {
        status_line::lay_out(
            &self.text,
            area,
            Line::new(self.status_words()),
            &Style::document(),
        )
    }

    fn button_state(&self, index: usize, control: &Control, now: Instant) -> ButtonState {
        // The answer already chosen stays lit as chosen; pressing it again
        // asks for nothing, unless it is an Always block still to be saved.
        let enabled = match control.kind {
            Kind::ReadAgain => !self.model.busy(),
            Kind::Choice { .. } => self.enabled(),
            Kind::Button => self.enabled() && control.action.is_some(),
        } && self.moved.enabled(&control.control_id, now);
        if !enabled {
            ButtonState::Disabled
        } else if self.pressed.as_ref().is_some_and(|held| {
            held.control_id == control.control_id && held.action == control.action
        }) {
            ButtonState::Pressed
        } else if self.hover == Some(index)
            || (self.keyboard && self.focus.as_deref() == Some(control.control_id.as_str()))
        {
            ButtonState::Hovered
        } else {
            ButtonState::Idle
        }
    }

    fn control_at(&self, layout: &Layout, x: f64, y: f64) -> Option<usize> {
        if !layout.viewport.holds(x, y) {
            return None;
        }
        layout.controls.iter().position(|c| c.area.holds(x, y))
    }

    fn activate(&mut self, control: &Control, now: Instant) -> bool {
        match control.kind {
            Kind::ReadAgain => self.model.refresh(now, true),
            _ => match &control.action {
                Some(action) if self.enabled() => {
                    let admitted = self.model.act(action.clone(), now);
                    if admitted {
                        self.pending = Some(action.clone());
                    }
                    true
                }
                _ => false,
            },
        }
    }

    fn paint_frame(&self, canvas: &mut Canvas, layout: &Layout, now: Instant) {
        canvas.clear(crate::theme::role_background());
        canvas.clipped(layout.viewport, |canvas| {
            for words in &layout.words {
                for (index, line) in wrap(
                    &self.text,
                    &words.text,
                    words.area.width,
                    text_pixels(words.size),
                )
                .iter()
                .enumerate()
                {
                    let y = words.area.y + self.line() * i32::try_from(index).unwrap_or(0);
                    self.text.draw_in(
                        canvas,
                        Rect::new(words.area.x, y, words.area.width, self.line()),
                        Align::Left,
                        line,
                        text_pixels(words.size),
                        if words.strong {
                            crate::theme::role_text_strong()
                        } else {
                            crate::theme::muted()
                        },
                    );
                }
            }
            for row in &layout.rows {
                let _control = seeddesk_app_drawing::shown_text::control();
                let selected = self.model.selected.as_ref() == Some(&row.selection);
                canvas.fill(
                    row.area,
                    if selected {
                        crate::theme::role_surface_edge()
                    } else {
                        crate::theme::role_surface()
                    },
                );
                let label =
                    self.text
                        .ellipsize(&row.label, text_pixels(13.0), row.label_area.width);
                self.text.draw_in(
                    canvas,
                    row.label_area,
                    Align::Left,
                    &label,
                    text_pixels(13.0),
                    crate::theme::text(),
                );
                for (index, line) in wrap(
                    &self.text,
                    &row.detail,
                    row.detail_area.width,
                    text_pixels(11.5),
                )
                .iter()
                .enumerate()
                {
                    let area = Rect::new(
                        row.detail_area.x,
                        row.detail_area.y + self.line() * i32::try_from(index).unwrap_or(0),
                        row.detail_area.width,
                        self.line(),
                    );
                    self.text.draw_in(
                        canvas,
                        area,
                        Align::Left,
                        line,
                        text_pixels(11.5),
                        crate::theme::muted(),
                    );
                }
            }
            for (index, control) in layout.controls.iter().enumerate() {
                let state = self.button_state(index, control, now);
                match control.kind {
                    Kind::Choice { chosen } => choice::radio(
                        canvas,
                        &self.text,
                        control.area,
                        &control.label,
                        chosen,
                        state,
                        &RadioStyle::standard(),
                    ),
                    Kind::Button | Kind::ReadAgain => button(
                        canvas,
                        &self.text,
                        control.area,
                        &control.label,
                        &crate::theme::button(Look::Plain, text_pixels(13.0)),
                        state,
                    ),
                }
                if self.keyboard && self.focus.as_deref() == Some(control.control_id.as_str()) {
                    canvas.stroke(control.area, metric(2), crate::theme::accent());
                }
            }
        });
        if let Some((bar, _)) = self.scrollbar(layout) {
            bar.paint(canvas, seeddesk_app_widgets::scrollbar::Look::standard());
        }
        self.status(layout.status_bar).paint(canvas, &self.text);
    }

    fn payload(&self, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
        let page = Rect::new(0, 0, self.width, self.height);
        if !x.is_finite() || !y.is_finite() || !page.holds(x, y) {
            return None;
        }
        let layout = self.layout();
        let mut hierarchy = Hierarchy::new();
        hierarchy.push_rect(
            crate::localization::text("Camera"),
            "page",
            false,
            page,
            &[DEFINITION, DRAW],
        );
        if layout.status_bar.holds(x, y) {
            self.status(layout.status_bar).inspect(
                &mut hierarchy,
                x,
                y,
                &[DEFINITION, status_line::DRAW],
            );
            return hierarchy.finish(x, y);
        }
        if !layout.viewport.holds(x, y) {
            return hierarchy.finish(x, y);
        }
        if let Some(row) = layout.rows.iter().find(|row| row.area.holds(x, y)) {
            hierarchy.push_rect(
                format!("{} {}", row.label, row.detail),
                "list-item",
                false,
                row.area.intersect(layout.viewport),
                &[DEFINITION, DRAW],
            );
        }
        if let Some(control) = layout.controls.iter().find(|c| c.area.holds(x, y)) {
            hierarchy.push_rect(
                &control.label,
                match control.kind {
                    Kind::Choice { .. } => choice::ROLE,
                    _ => "button",
                },
                true,
                control.area.intersect(layout.viewport),
                &[DEFINITION, DRAW],
            );
        } else if let Some(words) = layout.words.iter().find(|w| w.area.holds(x, y)) {
            hierarchy.push_rect(
                &words.text,
                words.role,
                false,
                words.area.intersect(layout.viewport),
                &[DRAW],
            );
        }
        hierarchy.finish(x, y)
    }

    fn inventory_payload(&self, max_nodes: u32) -> WidgetInventoryPayload {
        let layout = self.layout();
        let now = seeddesk_ui::clock::behaviour();
        let page = Rect::new(0, 0, self.width, self.height);
        let mut nodes = vec![WidgetInventoryNode {
            control_id: Some("camera-page".to_owned()),
            value: Some(WidgetValue::scope(
                None,
                self.model.foreground_work().cloned(),
            )),
            parent: None,
            label: label_of(crate::localization::text("Camera")),
            role: "page",
            interaction: WidgetInteractionState::default(),
            sources: vec![DEFINITION, DRAW],
            region: WidgetRegion::logical(page),
        }];
        let region = |area: Rect| WidgetRegion::logical(area.intersect(layout.viewport));
        let visible = |area: Rect| !area.intersect(layout.viewport).is_empty();
        for words in layout.words.iter().filter(|w| visible(w.area)) {
            nodes.push(WidgetInventoryNode {
                control_id: None,
                value: None,
                parent: Some(0),
                label: label_of(&words.text),
                role: words.role,
                interaction: WidgetInteractionState::default(),
                sources: vec![DRAW],
                region: region(words.area),
            });
        }
        // Each app's row carries its identities in the same observation as
        // its controls, which hang beneath it.
        let mut row_nodes = Vec::new();
        for row in &layout.rows {
            if !visible(row.area) {
                row_nodes.push(None);
                continue;
            }
            row_nodes.push(Some(nodes.len()));
            nodes.push(WidgetInventoryNode {
                control_id: Some(row.control_id.clone()),
                value: Some(row.value.clone()),
                parent: Some(0),
                label: label_of(&format!("{} {}", row.label, row.detail)),
                role: "list-item",
                interaction: WidgetInteractionState {
                    selected: Some(self.model.selected.as_ref() == Some(&row.selection)),
                    ..WidgetInteractionState::default()
                },
                sources: vec![DEFINITION, DRAW],
                region: region(row.area),
            });
        }
        for (index, control) in layout.controls.iter().enumerate() {
            if !visible(control.area) {
                continue;
            }
            let parent = control
                .row
                .as_ref()
                .and_then(|row| layout.rows.iter().position(|r| r.selection == *row))
                .and_then(|row| row_nodes[row])
                .or(Some(0));
            let enabled = self.button_state(index, control, now) != ButtonState::Disabled;
            let focused = self
                .keyboard
                .then(|| self.focus.as_deref() == Some(control.control_id.as_str()));
            nodes.push(WidgetInventoryNode {
                control_id: Some(control.control_id.clone()),
                value: None,
                parent,
                label: label_of(&control.label),
                role: match control.kind {
                    Kind::Choice { .. } => choice::ROLE,
                    _ => "button",
                },
                interaction: match control.kind {
                    Kind::Choice { chosen } => choice::interaction(chosen, enabled, focused),
                    _ => WidgetInteractionState {
                        interactive: true,
                        enabled,
                        supports_press: enabled,
                        focused,
                        ..WidgetInteractionState::default()
                    },
                },
                sources: vec![DEFINITION, DRAW],
                region: region(control.area),
            });
        }
        let status = self.status(layout.status_bar);
        if let Some(area) = status.areas().next() {
            let words = self.status_words();
            if !words.text.is_empty() {
                nodes.push(WidgetInventoryNode {
                    control_id: Some("camera-status".to_owned()),
                    value: None,
                    parent: Some(0),
                    label: label_of(&words.text),
                    role: "status",
                    interaction: WidgetInteractionState::default(),
                    sources: vec![status_line::DRAW],
                    region: WidgetRegion::logical(area),
                });
            }
        }
        let total = nodes.len();
        nodes.truncate((max_nodes as usize).min(MAX_INVENTORY_NODES));
        WidgetInventoryPayload {
            build_id: build_id(),
            nodes_total: Some(total),
            nodes_complete: total == nodes.len(),
            nodes,
        }
    }

    fn pointer_at(&mut self, kind: &PointerEventKind, (x, y): (f64, f64), now: Instant) -> bool {
        let layout = self.guarded_layout(now);
        // A control a notice has just moved is not hovered, pressed, released
        // on or scrolled over until it settles; nothing underneath gets it.
        let blocked = self.blocked(&layout, x, y, now);
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.model.pointer(layout.viewport.holds(x, y));
                if self.scroll.held() {
                    return self
                        .scrollbar(&layout)
                        .is_some_and(|(bar, extent)| self.scroll.drag(bar, x, y, extent));
                }
                let hover = (!blocked).then(|| self.control_at(&layout, x, y)).flatten();
                let changed = hover != self.hover;
                self.hover = hover;
                changed
            }
            PointerEventKind::Leave { .. } => {
                self.model.pointer(false);
                let changed = self.hover.is_some();
                self.hover = None;
                changed | self.scroll.release()
            }
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                if seeddesk_ui::appearance::settling() {
                    return false;
                }
                // The scrollbar stands over the viewport's right edge, so it
                // is asked before the controls and rows beneath it.
                if let Some((bar, extent)) = self.scrollbar(&layout) {
                    if self.scroll.press(bar, x, y, extent) {
                        return true;
                    }
                }
                let index = (!blocked).then(|| self.control_at(&layout, x, y)).flatten();
                let target = index.map(|index| layout.controls[index].control_id.clone());
                if !self.moved.press(target.as_ref(), now) || blocked {
                    return false;
                }
                let Some(index) = index else {
                    if let Some(row) = layout.rows.iter().find(|row| row.area.holds(x, y)) {
                        return self.model.select(row.selection.clone());
                    }
                    return false;
                };
                let control = &layout.controls[index];
                if self.button_state(index, control, now) == ButtonState::Disabled
                    || (control.action.is_none() && control.kind != Kind::ReadAgain)
                {
                    return false;
                }
                self.pressed = Some(control.clone());
                self.focus = Some(control.control_id.clone());
                if let Some(row) = control.row.clone() {
                    self.model.select(row);
                }
                if let Some(action) = control.action.clone() {
                    self.model.press(action);
                }
                true
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                if self.scroll.release() {
                    return true;
                }
                let Some(held) = self.pressed.take() else {
                    return false;
                };
                let control = (!blocked)
                    .then(|| self.control_at(&layout, x, y))
                    .flatten()
                    .map(|index| layout.controls[index].clone());
                // The guard pairs the press with this release: a press made
                // before the control moved never activates it afterwards.
                let settled = self.moved.release(&held.control_id, now);
                let over = settled
                    && control.as_ref().is_some_and(|control| {
                        control.control_id == held.control_id && control.action == held.action
                    });
                match held.kind {
                    Kind::ReadAgain => {
                        self.model.release(false, now);
                        if over {
                            self.model.refresh(now, true);
                        }
                    }
                    _ => {
                        let enabled = self.enabled();
                        if self.model.release(over && enabled, now) {
                            self.pending = held.action;
                        }
                    }
                }
                true
            }
            PointerEventKind::Axis { vertical, .. } => {
                if blocked {
                    return false;
                }
                let extent = self.extent();
                let notch = usize::try_from(metric(54)).unwrap_or(0);
                self.scroll.wheel(Wheel::of(vertical), notch, 1.0, extent)
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }
}

fn backend_words(backend: CameraBackendStatus) -> &'static str {
    text(match backend {
        CameraBackendStatus::Ready => "backend-ready",
        CameraBackendStatus::NoCamera => "backend-no-camera",
        CameraBackendStatus::Unavailable => "backend-unavailable",
        CameraBackendStatus::NewLoginNeeded => "backend-new-login",
    })
}

fn failure_words(failure: &Failure) -> &'static str {
    text(match failure {
        Failure::Unreachable => "failure-unreachable",
        Failure::Unconfirmed => "failure-unconfirmed",
        Failure::InvalidReply => "failure-invalid-reply",
        Failure::Refused(error) => match error {
            CameraError::Stale => "failure-stale",
            CameraError::Cancelled => "failure-cancelled",
            CameraError::Denied | CameraError::NotAllowed => "failure-denied",
            CameraError::PersistenceFailed => "failure-persistence",
            CameraError::BackendUnavailable => "failure-backend",
            CameraError::NoCamera => "failure-no-camera",
            CameraError::NewLoginNeeded => "failure-new-login",
            CameraError::LimitReached => "failure-limit",
            CameraError::InvalidArgument => "failure-argument",
        },
    })
}

impl Page for CameraPage {
    fn shown(&mut self, shown: bool) {
        if !shown {
            self.pressed = None;
            self.hover = None;
            self.moved.reset();
            self.observed = None;
            self.model.release(false, Instant::now());
            self.model.pointer(false);
        }
        self.model.visibility(shown, Instant::now());
    }

    fn resized(&mut self, width: i32, height: i32) {
        self.width = width;
        self.height = height;
        let extent = self.extent();
        self.scroll.clamp(extent);
    }

    fn set_scale(&mut self, scale: i32) {
        self.text.set_scale(scale);
    }

    fn appearance_changed(&mut self) {
        // layout() reads the cached language and measures the same words for
        // painting, inspection and input. No controller call belongs here.
        self.hover = None;
        self.scroll.clamp(self.extent());
    }

    fn poll(&mut self, _: Option<&mut Input>, now: Instant) -> bool {
        let changed = self.model.poll(now);
        if !self.foreground_pending() {
            self.pending = None;
        }
        let settled = self.moved.expire(now);
        if changed {
            let extent = self.extent();
            self.scroll.clamp(extent);
            // An arriving failure is observed here, as it arrives, so the
            // controls it moved are protected from the first frame showing it.
            let layout = self.guarded_layout(now);
            if self
                .focus
                .as_ref()
                .is_some_and(|id| !layout.controls.iter().any(|c| c.control_id == *id))
            {
                self.focus = None;
            }
        }
        changed || settled
    }

    fn wait(&self) -> Option<Duration> {
        // The controller reads the desktop again every two seconds while the
        // page is shown; the loop has to wake for it to, and once more when a
        // moved control settles.
        let read = Duration::from_secs(1);
        Some(
            self.moved
                .wait(seeddesk_ui::clock::behaviour())
                .map_or(read, |settle| settle.min(read)),
        )
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        let now = seeddesk_ui::clock::behaviour();
        let layout = self.guarded_layout(now);
        self.paint_frame(canvas, &layout, now);
    }

    fn key(&mut self, _: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        let layout = self.layout();
        let ids: Vec<&str> = layout
            .controls
            .iter()
            .map(|c| c.control_id.as_str())
            .collect();
        if ids.is_empty() {
            return false;
        }
        let at = self
            .focus
            .as_deref()
            .and_then(|id| ids.iter().position(|known| *known == id));
        let step = |forward: bool| match at {
            None if forward => 0,
            None => ids.len() - 1,
            Some(at) if forward => (at + 1) % ids.len(),
            Some(at) => (at + ids.len() - 1) % ids.len(),
        };
        let key = if event.keysym == Keysym::space {
            Some(Key::Enter)
        } else {
            key_of(event.keysym, modifiers)
        };
        let next = match key {
            Some(Key::Tab(backwards)) => Some(step(!backwards)),
            Some(Key::Down) => Some(step(true)),
            Some(Key::Up) => Some(step(false)),
            Some(Key::Enter) => {
                let Some(control) = at.map(|at| layout.controls[at].clone()) else {
                    return false;
                };
                return self.activate(&control, Instant::now());
            }
            _ => None,
        };
        let Some(next) = next else {
            return false;
        };
        self.focus = Some(ids[next].to_owned());
        let area = layout.controls[next].area;
        let offset = self.scroll.pixels();
        let start = usize::try_from(area.y + offset).unwrap_or(0);
        let length = usize::try_from(area.height).unwrap_or(0);
        let extent = self.extent();
        self.scroll.reveal(start, length, extent);
        if let Some(row) = layout.controls[next].row.clone() {
            self.model.select(row);
        }
        true
    }

    fn keyboard_focus(&mut self, _: &mut Input, focused: bool) -> bool {
        let changed = self.keyboard != focused;
        self.keyboard = focused;
        changed
    }

    fn pointer(
        &mut self,
        _: &mut Input,
        kind: &PointerEventKind,
        position: (f64, f64),
        _: Modifiers,
    ) -> bool {
        self.pointer_at(kind, position, seeddesk_ui::clock::behaviour())
    }

    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        let layout = self.layout();
        let index = self.hover?;
        let control = layout.controls.get(index)?;
        Some(self.button_state(index, control, seeddesk_ui::clock::behaviour()))
    }

    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        serde_json::to_value(self.payload(x, y)?).ok()
    }

    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value> {
        serde_json::to_value(self.inventory_payload(max_nodes)).ok()
    }

    fn closing(&mut self) {
        self.model.visibility(false, Instant::now());
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;

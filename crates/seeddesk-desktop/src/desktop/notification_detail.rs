//! Full-content notification detail view holding a snapshot (`NotificationContent`) of the opened
//! notification; live replacements never alter shown/copied text, and sender actions appear only
//! while that exact publication remains active.

use super::*;
use seeddesk_ui::appearance::skin;
use seeddesk_ui::text_layout::LineLayout;

pub(super) const NOTIFICATION_DETAIL_DRAW: WidgetSite = widget_site!(Draw);

const NOTIFICATION_DETAIL_SCROLL_LINES: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NotificationDetailPart {
    App,
    Summary,
    Body,
}

impl NotificationDetailPart {
    fn font(self) -> ShellFont {
        match self {
            Self::App => detail_font(),
            Self::Summary | Self::Body => body_font(),
        }
    }
}

/// One wrapped line of the text, or an empty one where the text has a blank
/// line or one part ends and the next begins.
#[derive(Clone)]
pub(super) struct NotificationDetailLine {
    pub(super) part: NotificationDetailPart,
    pub(super) line: Option<Arc<LineLayout>>,
    /// The paragraph `line` was shaped from.
    pub(super) text: Option<Arc<str>>,
}

impl NotificationDetailLine {
    fn height(&self) -> i32 {
        self.part.font().line_height
    }
}

struct NotificationDetailView {
    content: NotificationContent,
    first: usize,
    review_complete: bool,
    review_revision: u64,
    /// The wrapped text for one width, kept while that width holds. Wrapping a
    /// long body is done once, never on every frame.
    wrapped: Option<(i32, Rc<Vec<NotificationDetailLine>>)>,
}

thread_local! {
    static NOTIFICATION_DETAIL: RefCell<Option<NotificationDetailView>> = const { RefCell::new(None) };
    static NOTIFICATION_REVIEW_REVISION: Cell<u64> = const { Cell::new(0) };
}

fn next_notification_review_revision() -> u64 {
    NOTIFICATION_REVIEW_REVISION.with(|held| {
        let next = held
            .get()
            .checked_add(1)
            .expect("notification review revision exhausted");
        held.set(next);
        next
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NotificationDetailControl {
    Back,
    Copy,
    Action(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NotificationDetailPress {
    pub(super) key: notifications::NotificationKey,
    pub(super) content: NotificationContent,
    pub(super) control: NotificationDetailControl,
    reviewed: bool,
    review_revision: u64,
}

/// Every box of the open view. Drawing, inspection, presses, the wheel and
/// the keyboard all read this one answer.
pub(super) struct NotificationDetailLayout {
    pub(super) output: usize,
    pub(super) key: notifications::NotificationKey,
    pub(super) panel: Rect,
    pub(super) title: Rect,
    pub(super) back: Rect,
    pub(super) copy: Rect,
    pub(super) text: Rect,
    pub(super) lines: Vec<(Rect, NotificationDetailLine)>,
    pub(super) scrollbar: Option<(Rect, Rect)>,
    pub(super) actions: Vec<(Rect, notifications::NotificationAction)>,
    /// Whether the exact publication is active and its required full review
    /// has reached the end. Copy never needs that approval.
    pub(super) actions_live: bool,
    /// The first wrapped line in view, the lines in view, and the furthest
    /// first line the text can scroll to: its last line at the bottom.
    pub(super) first: usize,
    pub(super) shown: usize,
    pub(super) last_first: usize,
}

pub(super) fn notification_detail_open() -> bool {
    NOTIFICATION_DETAIL.with(|view| view.borrow().is_some())
}

pub(super) fn close_notification_detail() {
    NOTIFICATION_DETAIL.with(|view| view.borrow_mut().take());
}

/// Opens the view on the record the person chose, by its key. Nothing opens
/// while the notification center is closed or the record is gone.
pub(super) fn open_notification_detail_for(
    state: &DesktopState,
    key: &notifications::NotificationKey,
) {
    if notification_center_layout(state).is_none() {
        return;
    }
    let Some(content) = notification_content(state, key) else {
        return;
    };
    let review_complete = !content.requires_full_review();
    let review_revision = if review_complete {
        0
    } else {
        next_notification_review_revision()
    };
    NOTIFICATION_DETAIL.with(|view| {
        *view.borrow_mut() = Some(NotificationDetailView {
            content,
            first: 0,
            review_complete,
            review_revision,
            wrapped: None,
        })
    });
}

fn wrap_notification_detail(
    content: &NotificationContent,
    width: i32,
) -> Vec<NotificationDetailLine> {
    let notification = &content.notification;
    let body = content.body_text();
    let mut lines = Vec::new();
    let parts = [
        (NotificationDetailPart::App, notification.app_name.as_str()),
        (
            NotificationDetailPart::Summary,
            notification.summary.as_str(),
        ),
        (NotificationDetailPart::Body, body.as_ref()),
    ];
    for (part, text) in parts {
        if text.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            lines.push(NotificationDetailLine {
                part,
                line: None,
                text: None,
            });
        }
        for paragraph in text.split('\n') {
            let paragraph = paragraph.strip_suffix('\r').unwrap_or(paragraph);
            if paragraph.trim().is_empty() {
                lines.push(NotificationDetailLine {
                    part,
                    line: None,
                    text: None,
                });
                continue;
            }
            for row in shell_text_rows(part.font(), paragraph, width, usize::MAX).iter() {
                lines.push(NotificationDetailLine {
                    part,
                    line: Some(Arc::clone(&row.line)),
                    text: Some(Arc::clone(&row.text)),
                });
            }
        }
    }
    lines
}

/// The open view and its layout. It closes with the notification center it
/// stands in, and at the lock, where nothing of a notification is shown.
pub(super) fn open_notification_detail(state: &DesktopState) -> Option<NotificationDetailLayout> {
    if !notification_detail_open() {
        return None;
    }
    let center = notification_center_layout(state).filter(|_| !generation_state(state).locked());
    let Some(center) = center else {
        close_notification_detail();
        return None;
    };
    let panel = center.panel;
    let header_y = panel.y + (NOTIFICATION_CENTER_HEADER_HEIGHT - NOTIFICATION_CLOSE_SIZE) / 2;
    let back_width = text_width(detail_font(), ui_static("Back")) + NOTIFICATION_PADDING * 2;
    let back = Rect {
        x: panel.x + NOTIFICATION_PADDING,
        y: header_y,
        width: back_width,
        height: NOTIFICATION_CLOSE_SIZE,
    };
    let copy_width = text_width(detail_font(), ui_static("Copy")) + NOTIFICATION_PADDING * 2;
    let copy = Rect {
        x: panel.right() - NOTIFICATION_PADDING - copy_width,
        y: header_y,
        width: copy_width,
        height: NOTIFICATION_CLOSE_SIZE,
    };
    let title = Rect {
        x: back.right() + NOTIFICATION_ACTION_GAP,
        y: panel.y,
        width: (copy.x - NOTIFICATION_ACTION_GAP - back.right() - NOTIFICATION_ACTION_GAP).max(0),
        height: NOTIFICATION_CENTER_HEADER_HEIGHT,
    };
    NOTIFICATION_DETAIL.with(|view| {
        let mut view = view.borrow_mut();
        let view = view.as_mut()?;
        let declared = view.content.notification.actions.clone();
        let actions_top = if declared.is_empty() {
            panel.bottom() - NOTIFICATION_PADDING
        } else {
            panel.bottom() - NOTIFICATION_PADDING - NOTIFICATION_ACTION_HEIGHT
        };
        let count = i32::try_from(declared.len()).unwrap_or(i32::MAX).max(1);
        let action_width =
            (panel.width - NOTIFICATION_PADDING * 2 - NOTIFICATION_ACTION_GAP * (count - 1))
                / count;
        let actions = declared
            .into_iter()
            .enumerate()
            .map(|(index, action)| {
                (
                    Rect {
                        x: panel.x
                            + NOTIFICATION_PADDING
                            + i32::try_from(index).unwrap_or(0)
                                * (action_width + NOTIFICATION_ACTION_GAP),
                        y: actions_top,
                        width: action_width,
                        height: NOTIFICATION_ACTION_HEIGHT,
                    },
                    action,
                )
            })
            .collect::<Vec<_>>();
        // Always reserve the scrollbar gutter so text never rewraps when scrolling starts.
        let area = Rect {
            x: panel.x + NOTIFICATION_PADDING,
            y: panel.y + NOTIFICATION_CENTER_HEADER_HEIGHT,
            width: panel.width - NOTIFICATION_PADDING * 2,
            height: (actions_top
                - NOTIFICATION_ACTION_GAP
                - panel.y
                - NOTIFICATION_CENTER_HEADER_HEIGHT)
                .max(0),
        };
        let text = Rect {
            width: (area.width - start_scrollbar_width() - start_scrollbar_gap()).max(1),
            ..area
        };
        if view
            .wrapped
            .as_ref()
            .is_none_or(|(width, _)| *width != text.width)
        {
            view.wrapped = Some((
                text.width,
                Rc::new(wrap_notification_detail(&view.content, text.width)),
            ));
        }
        let wrapped = Rc::clone(&view.wrapped.as_ref()?.1);
        let total = wrapped.len();
        let mut last_first = total;
        let mut height = 0;
        while last_first > 0 {
            let next = wrapped[last_first - 1].height();
            if height + next > text.height {
                break;
            }
            height += next;
            last_first -= 1;
        }
        view.first = view.first.min(last_first);
        let first = view.first;
        let mut y = text.y;
        let mut lines = Vec::new();
        for line in wrapped.iter().skip(first) {
            if y + line.height() > text.bottom() {
                break;
            }
            lines.push((
                Rect {
                    x: text.x,
                    y,
                    width: text.width,
                    height: line.height(),
                },
                line.clone(),
            ));
            y += line.height();
        }
        let shown = lines.len();
        let scrollbar = (total > shown).then(|| {
            let track = Rect {
                x: area.right() - start_scrollbar_width(),
                y: area.y,
                width: start_scrollbar_width(),
                height: area.height,
            };
            let all = i64::try_from(total).unwrap_or(i64::MAX).max(1);
            let visible = i64::try_from(shown).unwrap_or(0);
            let thumb_height = i32::try_from(i64::from(track.height) * visible / all)
                .unwrap_or(track.height)
                .clamp(START_SCROLLBAR_MIN_THUMB.min(track.height), track.height);
            let travel = i64::from(track.height - thumb_height);
            let offset = i32::try_from(
                travel * i64::try_from(first).unwrap_or(0)
                    / i64::try_from(last_first).unwrap_or(1).max(1),
            )
            .unwrap_or(0);
            (
                track,
                Rect {
                    y: track.y + offset.clamp(0, track.height - thumb_height),
                    height: thumb_height,
                    ..track
                },
            )
        });
        if shown > 0 && first.saturating_add(shown) == total {
            view.review_complete = true;
        }
        let content = &view.content;
        let actions_live = (!content.requires_full_review() || view.review_complete)
            && generation_state(state)
                .notifications
                .items
                .iter()
                .any(|record| {
                    record.origin == content.origin
                        && record.notification == content.notification
                        && record.active
                });
        Some(NotificationDetailLayout {
            output: center.output,
            key: content.notification.key.clone(),
            panel,
            title,
            back,
            copy,
            text,
            lines,
            scrollbar,
            actions,
            actions_live,
            first,
            shown,
            last_first,
        })
    })
}

pub(super) fn notification_detail_press_at(
    state: &DesktopState,
) -> Option<NotificationDetailPress> {
    let layout = open_notification_detail(state)?;
    let pointer = state.pointer;
    let control = if layout.back.contains(pointer) {
        NotificationDetailControl::Back
    } else if layout.copy.contains(pointer) {
        NotificationDetailControl::Copy
    } else {
        let (_, action) = layout
            .actions
            .iter()
            .find(|(rectangle, _)| rectangle.contains(pointer))
            .filter(|_| layout.actions_live)?;
        NotificationDetailControl::Action(action.key.clone())
    };
    let (content, reviewed, review_revision) = NOTIFICATION_DETAIL.with(|view| {
        view.borrow().as_ref().map(|view| {
            (
                view.content.clone(),
                view.review_complete,
                view.review_revision,
            )
        })
    })?;
    Some(NotificationDetailPress {
        key: layout.key,
        content,
        control,
        reviewed,
        review_revision,
    })
}

/// The release of a press on one of the view's controls. It acts only while
/// the view still shows the notification the press was made on.
pub(super) fn dispatch_notification_detail_press(
    state: &mut DesktopState,
    press: NotificationDetailPress,
) -> DesktopAction {
    let content = NOTIFICATION_DETAIL.with(|view| {
        view.borrow()
            .as_ref()
            .filter(|view| {
                view.content.notification.key == press.key
                    && view.content == press.content
                    && view.review_revision == press.review_revision
            })
            .map(|view| (view.content.clone(), view.review_complete))
    });
    let Some((content, review_complete)) = content else {
        return DesktopAction::None;
    };
    match press.control {
        NotificationDetailControl::Back => {
            close_notification_detail();
            DesktopAction::None
        }
        NotificationDetailControl::Copy => content.copy(),
        NotificationDetailControl::Action(action) => {
            if content.requires_full_review() && !(press.reviewed && review_complete) {
                return DesktopAction::None;
            }
            // The snapshot refuses a replacement or a retired publication by
            // itself; the view goes back to the list either way, as a card
            // does once its action was chosen.
            let dispatched = if content.requires_full_review() {
                content.invoke_after_review(state, &action, press.reviewed && review_complete)
            } else {
                content.invoke(state, &action)
            };
            close_notification_detail();
            dispatched
        }
    }
}

/// Presses inside the view that are not on a control: the scrollbar pages,
/// and the rest lands on nothing. None of them reaches the list beneath.
pub(super) fn handle_notification_detail_press(
    state: &mut DesktopState,
    layout: &NotificationDetailLayout,
    button: u32,
) -> DesktopAction {
    let pointer = state.pointer;
    if button != PRIMARY_POINTER_BUTTON {
        return DesktopAction::None;
    }
    let page = i64::try_from(layout.shown.max(1)).unwrap_or(1);
    press_row_scrollbar(
        RowScrollView::NotificationDetail,
        layout.scrollbar,
        pointer,
        button,
        |direction| scroll_notification_detail_by(direction * page),
    );
    DesktopAction::None
}

/// Stands the text where its scrollbar's thumb, its top edge carried to
/// `thumb_y`, says, and answers whether the view is still open to drag.
pub(super) fn drag_notification_detail_thumb(state: &DesktopState, thumb_y: f64) -> bool {
    let Some(layout) = open_notification_detail(state) else {
        return false;
    };
    let target = layout
        .scrollbar
        .and_then(|(track, thumb)| row_at_thumb(track, thumb, layout.last_first, thumb_y));
    if let Some(first) = target.filter(|first| *first != layout.first) {
        scroll_notification_detail_by(
            i64::try_from(first).unwrap_or(i64::MAX) - i64::try_from(layout.first).unwrap_or(0),
        );
    }
    true
}

fn scroll_notification_detail_by(lines: i64) {
    NOTIFICATION_DETAIL.with(|view| {
        if let Some(view) = view.borrow_mut().as_mut() {
            if view.content.requires_full_review() {
                SHELL_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
                view.review_revision = next_notification_review_revision();
            }
            let steps = usize::try_from(lines.unsigned_abs()).unwrap_or(usize::MAX);
            // The layout clamps the far end against the text's real height.
            view.first = if lines < 0 {
                view.first.saturating_sub(steps)
            } else {
                view.first.saturating_add(steps)
            };
        }
    });
}

pub(super) fn scroll_notification_detail(state: &mut DesktopState, vertical: f64) -> bool {
    let Some(layout) = open_notification_detail(state) else {
        return false;
    };
    if !layout.panel.contains(state.pointer) {
        return false;
    }
    scroll_notification_detail_by((vertical * NOTIFICATION_DETAIL_SCROLL_LINES).round() as i64);
    true
}

/// Handles open-view keys (scroll, Ctrl+C copy, Escape back) and swallows keys meant for the hidden
/// list behind it so off-screen notifications cannot be triggered.
pub(super) fn handle_notification_detail_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    let layout = open_notification_detail(state)?;
    if key.evdev_code == COPY_EVDEV_CODE
        && key.modifiers.ctrl
        && !key.modifiers.alt
        && !key.modifiers.logo
    {
        let action = NOTIFICATION_DETAIL.with(|view| {
            view.borrow()
                .as_ref()
                .map_or(DesktopAction::None, |view| view.content.copy())
        });
        return Some((action, true));
    }
    if key.modifiers.ctrl || key.modifiers.alt || key.modifiers.logo {
        return None;
    }
    let page = i64::try_from(layout.shown.max(1)).unwrap_or(1);
    match key.evdev_code {
        ESCAPE_EVDEV_CODE => close_notification_detail(),
        UP_EVDEV_CODE => scroll_notification_detail_by(-1),
        DOWN_EVDEV_CODE => scroll_notification_detail_by(1),
        PAGE_UP_EVDEV_CODE => scroll_notification_detail_by(-page),
        PAGE_DOWN_EVDEV_CODE => scroll_notification_detail_by(page),
        HOME_EVDEV_CODE => scroll_notification_detail_by(i64::MIN + 1),
        END_EVDEV_CODE => scroll_notification_detail_by(i64::MAX),
        DELETE_EVDEV_CODE | RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE | SPACE_EVDEV_CODE => {}
        _ => return None,
    }
    Some((DesktopAction::None, true))
}

/// The view's actual hit-test layout, for the shell's inventory: one probe
/// per control rather than one per glyph of a long body.
pub(super) fn notification_detail_inventory_regions(
    state: &DesktopState,
) -> Option<(Rect, Vec<Rect>)> {
    let layout = open_notification_detail(state)?;
    let mut regions = state.outputs.clone();
    regions.extend([layout.title, layout.back, layout.copy, layout.text]);
    regions.extend(layout.actions.iter().map(|(rectangle, _)| *rectangle));
    regions.extend(layout.scrollbar.map(|(track, _)| track));
    regions.extend(
        shell_outputs(state)
            .into_iter()
            .filter(|output| output.bar)
            .map(bar_rect),
    );
    Some((layout.panel, regions))
}

/// What a screen reader is told about the view's nodes: the text node reads
/// the whole notification, and an action button the label its sender gave it.
pub(super) fn notification_detail_reader_facts(
    state: &DesktopState,
    region: &WidgetRegion,
    role: &str,
) -> Option<String> {
    let layout = open_notification_detail(state)?;
    if *region == WidgetRegion::logical(layout.text) && role == "label" {
        return NOTIFICATION_DETAIL.with(|view| {
            view.borrow().as_ref().map(|view| {
                view.content
                    .text()
                    .chars()
                    .map(|character| {
                        if character.is_control() {
                            ' '
                        } else {
                            character
                        }
                    })
                    .collect()
            })
        });
    }
    layout
        .actions
        .iter()
        .find(|(rectangle, _)| *region == WidgetRegion::logical(*rectangle))
        .map(|(_, action)| notification_detail_action_label(action).to_owned())
}

fn notification_detail_action_label(action: &notifications::NotificationAction) -> &str {
    let label = action.label.trim();
    if label.is_empty() {
        ui_static("Open")
    } else {
        label
    }
}

/// Rasterize text into images so long bodies do not exhaust the scene coverage-run budget.
pub(super) fn push_notification_detail(
    mut scene: SceneLayers<'_>,
    state: &DesktopState,
    layout: &NotificationDetailLayout,
    detail: SceneDetail,
) {
    let grid = OutputGrid::of(state, layout.output);
    let theme = shell_theme();
    let pointer = state.pointer;
    skin::popup(
        &mut ScenePainter::solids(scene.solids, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    for control in [layout.back, layout.copy] {
        skin::button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(control),
            &panel_button_look(),
            skin::State::REST.hovered(control.contains(pointer)),
        );
    }
    for (rectangle, _) in &layout.actions {
        skin::button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(*rectangle),
            &panel_button_look(),
            skin::State::REST
                .disabled(!layout.actions_live)
                .hovered(layout.actions_live && rectangle.contains(pointer)),
        );
    }
    if let Some((track, thumb)) = layout.scrollbar {
        skin::scrollbar(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(track),
            area(thumb),
            &scrollbar_look(),
            skin::State::REST.pressed(row_scroll_thumb_held(RowScrollView::NotificationDetail)),
        );
    }
    if !detail.draws_controls() {
        return;
    }
    let title = ui_static("Notification");
    push_label(
        &mut scene,
        grid,
        heading_font(),
        &fitted_text(heading_font(), title, layout.title.width),
        layout.title.x,
        layout.title.y + (layout.title.height - heading_font().line_height) / 2,
        text_rgba(),
    );
    for (control, label) in [
        (layout.back, ui_static("Back")),
        (layout.copy, ui_static("Copy")),
    ] {
        push_label(
            &mut scene,
            grid,
            detail_font(),
            label,
            control.x + (control.width - text_width(detail_font(), label)) / 2,
            control.y + (control.height - detail_font().line_height) / 2,
            text_rgba(),
        );
    }
    for (rectangle, line) in &layout.lines {
        let (Some(shaped), Some(text)) = (line.line.as_ref(), line.text.as_deref()) else {
            continue;
        };
        push_label_line(
            &mut scene,
            grid,
            line.part.font(),
            shaped,
            (text, None),
            (rectangle.x, rectangle.y),
            if line.part == NotificationDetailPart::App {
                notification_detail_rgba()
            } else {
                text_rgba()
            },
        );
    }
    for (rectangle, action) in &layout.actions {
        let label = fitted_text(
            detail_font(),
            notification_detail_action_label(action),
            rectangle.width - NOTIFICATION_PADDING,
        );
        push_label(
            &mut scene,
            grid,
            detail_font(),
            &label,
            rectangle.x + (rectangle.width - text_width(detail_font(), &label)) / 2,
            rectangle.y + (rectangle.height - detail_font().line_height) / 2,
            if layout.actions_live {
                text_rgba()
            } else {
                panel_disabled_rgba()
            },
        );
    }
}

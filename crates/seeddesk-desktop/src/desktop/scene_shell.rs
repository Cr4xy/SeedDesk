use super::*;
use seeddesk_ui::appearance::{
    contrast_ratio, contrasted_in, high_contrast, skin,
    theme::{shell::ShellPalette, Color, Scheme, Theme},
    Ink, TrustedSurface,
};

/// The one curtain carrying the prompt: a fitting, nonmirrored output under
/// the pointer, otherwise the first fitting output. If none fits, retain the
/// pointer output (or first output) for the other lock controls.
pub(super) fn lock_text_output(state: &DesktopState) -> Option<usize> {
    if state.outputs.is_empty() {
        return None;
    }
    let eligible = |index: usize, output: Rect| {
        !state
            .displays
            .get(index)
            .is_some_and(|display| display.mirror_of.is_some())
            && lock_layout(output).is_some()
    };
    state
        .outputs
        .iter()
        .copied()
        .enumerate()
        .position(|(index, output)| output.contains(state.pointer) && eligible(index, output))
        .or_else(|| {
            state
                .outputs
                .iter()
                .copied()
                .enumerate()
                .position(|(index, output)| eligible(index, output))
        })
        .or_else(|| {
            Some(
                state
                    .outputs
                    .iter()
                    .position(|output| output.contains(state.pointer))
                    .unwrap_or(0),
            )
        })
}

pub(super) fn notification_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.notification)
}
pub(super) fn notification_critical_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.status.critical)
}
pub(super) fn notification_detail_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.notification_detail)
}

pub(super) fn push_notification_icon(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    rectangle: Rect,
    notification: &notifications::PublishedNotification,
) {
    if let Some(bitmap) = notification
        .icon
        .as_ref()
        .and_then(notifications::NotificationIcon::bitmap)
    {
        for (run, rgba) in picture_runs(&bitmap) {
            push_solid(
                elements,
                Rect {
                    x: rectangle.x + run.x,
                    y: rectangle.y + run.y,
                    width: run.width,
                    height: run.height,
                },
                rgba,
                false,
            );
        }
        return;
    }
    // Nothing the program sent: the shell's own bell stands for it, drawn
    // across the square the picture would have filled.
    push_status_mark_runs(
        elements,
        grid,
        StatusMark::Bell,
        box_center(rectangle),
        rectangle.width.min(rectangle.height) / 2,
        tray_icon_rgba(),
    );
}

pub(super) fn notification_app_label(record: &NotificationRecord) -> String {
    let suffix = record
        .arrived
        .map(|time| format!("  {}", short_clock_label(time)))
        .unwrap_or_default();
    format!("{}{suffix}", record.notification.app_name)
}

#[allow(clippy::too_many_arguments)] // Selection and settling decorate the same popup/history card.
pub(super) fn push_notification_card(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    record: &NotificationRecord,
    layout: &NotificationCardLayout,
    pointer: Point,
    selected: bool,
    ready: bool,
    detail: SceneDetail,
) {
    let theme = shell_theme();
    skin::notification(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &notification_look(),
        skin::State::REST
            .selected(selected)
            .attention(record.notification.urgency == 2),
        record.unread,
    );
    skin::button(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(layout.close),
        &hover_look(panel_control_hover_rgba()),
        skin::State::REST.hovered(ready && layout.close.contains(pointer)),
    );
    let action_look = panel_button_look();
    for action in &layout.actions {
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(*action),
            &action_look,
            skin::State::REST
                .disabled(!record.active || !ready)
                .hovered(action.contains(pointer)),
        );
    }
    if !detail.draws_controls() {
        return;
    }
    push_title_mark(
        elements,
        grid,
        layout.close,
        TitleMark::Close,
        if ready {
            tray_icon_rgba()
        } else {
            panel_disabled_rgba()
        },
    );
    push_notification_icon(elements, grid, layout.icon, &record.notification);
    // Composition over budget sheds sender line and body first ([`SceneLevel::Notices`]) while
    // keeping summary; opening from the notification center still shows full text.
    let bodies = detail.draws_notice_bodies();
    if bodies {
        let app = fitted_text(
            detail_font(),
            &notification_app_label(record),
            layout.app.width,
        );
        push_text(
            elements,
            grid,
            detail_font(),
            &app,
            layout.app.x,
            layout.app.y,
            notification_detail_rgba(),
        );
    }
    let summary = fitted_text(
        body_font(),
        &record.notification.summary,
        layout.summary.width,
    );
    push_text(
        elements,
        grid,
        body_font(),
        &summary,
        layout.summary.x,
        layout.summary.y,
        if ready
            || !record
                .notification
                .actions
                .iter()
                .any(|action| action.key == "default")
        {
            text_rgba()
        } else {
            panel_disabled_rgba()
        },
    );
    let body_lines = if bodies {
        usize::try_from(layout.body.height / detail_font().line_height)
            .unwrap_or(0)
            .min(2)
    } else {
        0
    };
    let rows = shell_text_rows(
        detail_font(),
        &record.notification.body,
        layout.body.width,
        body_lines,
    );
    for (index, row) in rows.iter().enumerate() {
        push_text_line(
            elements,
            grid,
            detail_font(),
            &row.line,
            (&row.text, row.whole(&record.notification.body)),
            (
                layout.body.x,
                layout.body.y + index as i32 * detail_font().line_height,
            ),
            notification_detail_rgba(),
        );
    }
    for (rectangle, action) in layout
        .actions
        .iter()
        .zip(record.notification.actions.iter())
    {
        let label = fitted_text(
            detail_font(),
            &action.label,
            rectangle.width - NOTIFICATION_PADDING,
        );
        push_text(
            elements,
            grid,
            detail_font(),
            &label,
            rectangle.x + (rectangle.width - text_width(detail_font(), &label)) / 2,
            rectangle.y + (rectangle.height - detail_font().line_height) / 2,
            if record.active && ready {
                text_rgba()
            } else {
                panel_disabled_rgba()
            },
        );
    }
}

pub(super) const NOTIFICATION_POPUP_DRAW: WidgetSite = widget_site!(Draw);

pub(super) fn push_notification_popups(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    detail: SceneDetail,
) {
    let generation = generation_state(state);
    for popup in notification_popup_layouts(state) {
        if let Some(record) = generation.notifications.items.get(popup.record) {
            present_notification(elements, &popup.key, &state.outputs, |elements| {
                push_notification_card(
                    elements,
                    OutputGrid::of(state, popup.output),
                    record,
                    &popup.card,
                    state.pointer,
                    false,
                    notification_target_ready(false, &popup.key),
                    detail,
                );
                push_notification_personality_inside(
                    elements,
                    OutputGrid::of(state, popup.output),
                    &popup.key,
                    record,
                    &popup.card,
                );
            });
        }
    }
}

pub(super) const NOTIFICATION_CENTER_DRAW: WidgetSite = widget_site!(Draw);

pub(super) fn push_notification_center(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    layout: &NotificationCenterLayout,
    detail: SceneDetail,
) {
    let snapshot = notification_center_snapshot(state);
    let grid = OutputGrid::of(state, layout.output);
    let theme = shell_theme();
    skin::popup(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    let lit = hover_look(panel_control_hover_rgba());
    skin::button(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(layout.close),
        &lit,
        skin::State::REST.hovered(layout.close.contains(state.pointer)),
    );
    skin::button(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(layout.clear),
        &panel_button_look(),
        skin::State::REST
            .disabled(!notification_clear_ready())
            .hovered(layout.clear.contains(state.pointer)),
    );
    skin::menu_item(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(layout.do_not_disturb),
        &lit,
        skin::State::REST.hovered(layout.do_not_disturb.contains(state.pointer)),
    );
    let dnd_box = Rect {
        x: layout.do_not_disturb.right() - SETTINGS_CHECKBOX,
        y: layout.do_not_disturb.y + (layout.do_not_disturb.height - SETTINGS_CHECKBOX) / 2,
        width: SETTINGS_CHECKBOX,
        height: SETTINGS_CHECKBOX,
    };
    skin::check_box(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(dnd_box),
        &check_box_look(),
        skin::State::REST.selected(persistent_state(state).do_not_disturb),
    );
    for row in &layout.rows {
        if let Some(record) = snapshot.items.get(row.record) {
            let begin = elements.len();
            push_notification_card(
                elements,
                grid,
                record,
                &row.card,
                state.pointer,
                row.available && row.record == layout.selected,
                row.available && notification_target_ready(true, &record.notification.key),
                detail,
            );
            // The row's way into the whole notification, beside its close
            // button. The card itself stays as compact as the popup was.
            let ready = row.available && notification_target_ready(true, &record.notification.key);
            skin::button(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(row.detail),
                &panel_button_look(),
                skin::State::REST
                    .disabled(!ready)
                    .hovered(ready && row.detail.contains(state.pointer)),
            );
            if detail.draws_controls() {
                let label = ui_static("Show all");
                push_text(
                    elements,
                    grid,
                    detail_font(),
                    label,
                    row.detail.x + (row.detail.width - text_width(detail_font(), label)) / 2,
                    row.detail.y + (row.detail.height - detail_font().line_height) / 2,
                    if ready {
                        text_rgba()
                    } else {
                        panel_disabled_rgba()
                    },
                );
            }
            if !row.available {
                for element in &mut elements[begin..] {
                    for channel in &mut element.rgba {
                        *channel /= 2;
                    }
                }
            }
        }
    }
    if !detail.draws_controls() {
        return;
    }
    push_text(
        elements,
        grid,
        heading_font(),
        ui_static("Notifications"),
        layout.title.x,
        layout.title.y + (layout.title.height - heading_font().line_height) / 2,
        text_rgba(),
    );
    push_title_mark(
        elements,
        grid,
        layout.close,
        TitleMark::Close,
        tray_icon_rgba(),
    );
    push_text(
        elements,
        grid,
        detail_font(),
        ui_static("Clear all"),
        layout.clear.x
            + (layout.clear.width - text_width(detail_font(), ui_static("Clear all"))) / 2,
        layout.clear.y + (layout.clear.height - detail_font().line_height) / 2,
        if !notification_clear_ready() {
            panel_disabled_rgba()
        } else {
            text_rgba()
        },
    );
    push_text(
        elements,
        grid,
        body_font(),
        ui_static("Do Not Disturb"),
        layout.do_not_disturb.x,
        layout.do_not_disturb.y + (layout.do_not_disturb.height - body_font().line_height) / 2,
        text_rgba(),
    );
    if snapshot.items.is_empty() && generation_state(state).notifications.items.is_empty() {
        let label = ui_static("No notifications");
        push_text(
            elements,
            grid,
            body_font(),
            label,
            layout.list.x + (layout.list.width - text_width(body_font(), label)) / 2,
            layout.list.y + NOTIFICATION_PADDING,
            notification_detail_rgba(),
        );
    }
}

/// What one bar reports, as opposed to what it offers: the broker-delivered
/// readings it shows. Each is `None` until the broker has reported one, which
/// is the whole of the first seconds of a session.
#[derive(Clone, Debug, Default)]
pub(super) struct BarReadings {
    /// Exact placed, mapped client surfaces under a modal shell. Chrome and
    /// undrawn offers keep their slot's ordinary bar background.
    pub(super) inlay_slots: Vec<Rect>,
    pub(super) active_desktop: usize,
    pub(super) attention_desktops: [bool; VIRTUAL_DESKTOP_COUNT],
    pub(super) clock: Option<WallClockTime>,
    pub(super) frame_rate: Option<u32>,
    /// What this bar says about recording, or nothing when it says nothing.
    /// Every bar carries the same one: it is the desktop that is recording.
    pub(super) recording: Option<RecordingReadout>,
    pub(super) notification_unread: usize,
    pub(super) do_not_disturb: bool,
    pub(super) notification_center: bool,
    /// Every system reading the status group shows, taken once for the whole
    /// request so a mark and the room reserved for it agree.
    pub(super) status: StatusReadings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct MenuButtonState {
    pub(super) armed: bool,
    pub(super) lift: f32,
}

pub(super) const BAR_DRAW: WidgetSite = widget_site!(Draw);

/// A pair of insertion positions in a painter-ordered scene's solid and raster
/// lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SlotPosition {
    pub(super) solids: usize,
    pub(super) rasters: usize,
}

impl SlotPosition {
    fn of(scene: &SceneLayers<'_>) -> Self {
        Self {
            solids: scene.solids.len(),
            rasters: scene.rasters.len(),
        }
    }
}

/// Where one bar's active microphone notice was drawn in the painter-ordered
/// scene so a foreground copy can be taken directly from the finished picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MicrophoneSlot {
    pub(super) slot: Rect,
    /// When the bar's own ground was kept behind the notice instead of stamping
    /// a built-in backing inside [`BarNotices::draw`], the range of that ground
    /// in [`push_bar`] so the foreground copy carries the same opaque backing.
    pub(super) bar_ground: Option<(SlotPosition, SlotPosition)>,
    pub(super) before_backing: SlotPosition,
    pub(super) before_mark: SlotPosition,
    pub(super) before_dot: SlotPosition,
    pub(super) end: SlotPosition,
}

/// Slots taken from the same layout that answers presses. Paint their
/// contents together after the themed buttons and window strip.
#[derive(Default)]
pub(super) struct BarNotices {
    warning: Option<Rect>,
    microphone: Option<Rect>,
    recording: Option<(Rect, RecordingReadout)>,
    inlay_slots: Vec<Rect>,
    bar_ground: (SlotPosition, SlotPosition),
}

pub(super) fn push_bar(
    mut scene: SceneLayers<'_>,
    grid: OutputGrid,
    output: ShellOutput,
    pointer: Point,
    button_state: MenuButtonState,
    detail: SceneDetail,
    readings: &BarReadings,
) -> BarNotices {
    let theme = shell_theme();
    let bar = bar_rect(output);
    let side = output.edge.is_side();
    // Exclude client inlay slots from the bar face on the modal plane so it does not occlude
    // client-drawn icons; modal cutouts reveal the lower composition while the Chrome plane keeps
    // the full bar beneath translucent icons.
    let mut face = vec![grid.output];
    for &slot in &readings.inlay_slots {
        face = face
            .into_iter()
            .flat_map(|rectangle| subtract_rectangle(rectangle, slot))
            .collect();
    }
    let bar_ground_start = SlotPosition::of(&scene);
    if face.as_slice() == [grid.output] {
        paint_bar(
            &mut ScenePainter::layers(&mut scene, grid).claiming(Claim::Ground),
            &theme,
            output.edge,
            bar,
        );
    } else {
        // Keep processor-rendered fallback art in the solid list for the
        // same cut. Placed boxes/backdrops retain their clipped native path
        // while the existing placement clip budget can express every piece.
        let _clipped = (face.len() > seeddesk_core::desktop_protocol::MAX_PLACEMENT_CLIPS)
            .then(ClippedSkinScope::enter);
        let from = scene.solids.len();
        paint_bar(
            &mut ScenePainter::solids(scene.solids, grid)
                .claiming(Claim::Ground)
                .clipped_to(&face),
            &theme,
            output.edge,
            bar,
        );
        clip_elements_from(scene.solids, from, &face);
    }
    let bar_ground_end = SlotPosition::of(&scene);
    let button_look = bar_button_look();
    let button = menu_button_rect(output);
    skin::bar_button(
        &mut ScenePainter::solids(scene.solids, grid),
        &theme,
        area(button),
        &button_look,
        skin::State::REST
            .pressed(button_state.armed)
            .hovered(button.contains(pointer)),
    );
    let icon = seed_icon_rect(output);
    if detail.draws_mark() {
        push_sprout(scene.solids, grid, icon, button_state.lift);
    }
    let label_y = bar.y + (bar_height() - body_font().line_height) / 2;
    if detail.draws_controls() && !side {
        push_label(
            &mut scene,
            grid,
            body_font(),
            ui_static("Menu"),
            icon.right() + 7,
            label_y,
            text_rgba(),
        );
    }
    let desktop_look = desktop_button_look();
    // A column's buttons are narrower than a row's, and so is their number.
    let desktop_font = if side { detail_font() } else { body_font() };
    for (desktop, rectangle) in virtual_desktop_buttons(output, output.desktops) {
        skin::bar_button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(rectangle),
            &desktop_look,
            skin::State::REST
                .attention(readings.attention_desktops[desktop])
                .selected(desktop == readings.active_desktop)
                .hovered(rectangle.contains(pointer)),
        );
        if detail.draws_controls() {
            let label = (desktop + 1).to_string();
            push_label(
                &mut scene,
                grid,
                desktop_font,
                &label,
                rectangle.x + (rectangle.width - text_width(desktop_font, &label)) / 2,
                rectangle.y + (rectangle.height - desktop_font.line_height) / 2,
                if readings.attention_desktops[desktop] {
                    theme.palette.shell.status.on_attention.premultiplied()
                } else {
                    theme.palette.shell.text.premultiplied()
                },
            );
        }
    }
    let status = bar_status(output);
    let mut notices = BarNotices {
        recording: status.recording.zip(readings.recording),
        inlay_slots: readings.inlay_slots.clone(),
        bar_ground: (bar_ground_start, bar_ground_end),
        ..Default::default()
    };
    // A tray item is a click target, so it stays drawn at every detail level.
    if let Some(tray) = status.tray {
        let (keyboard_shown, keyboard_available) = keyboard_tray_state();
        for (index, item) in built_in_tray_items().iter().copied().enumerate() {
            let item_rectangle = tray_item_rect(output.edge, tray, index);
            let mut button = || {
                skin::bar_button(
                    &mut ScenePainter::solids(scene.solids, grid),
                    &theme,
                    area(item_rectangle),
                    &button_look,
                    skin::State::REST.hovered(
                        item_rectangle.contains(pointer)
                            || (item == TrayItem::Notifications && readings.notification_center)
                            || (item == TrayItem::Keyboard && keyboard_shown),
                    ),
                )
            };
            match item {
                TrayItem::Notifications => {
                    button();
                    let half = status_mark_half();
                    push_status_mark_in(
                        &mut scene,
                        grid,
                        StatusMark::Bell,
                        item_rectangle,
                        half,
                        tray_icon_rgba(),
                    );
                    if readings.notification_unread > 0 {
                        push_corner_dot(
                            &mut scene,
                            grid,
                            item_rectangle,
                            half,
                            theme.palette.shell.status.unread.premultiplied(),
                        );
                    }
                    if readings.do_not_disturb {
                        push_status_mark_in(
                            &mut scene,
                            grid,
                            StatusMark::BellSilenced,
                            item_rectangle,
                            half,
                            panel_disabled_rgba(),
                        );
                    }
                }
                TrayItem::Warnings => notices.warning = Some(item_rectangle),
                TrayItem::Keyboard => {
                    button();
                    push_status_mark_in(
                        &mut scene,
                        grid,
                        StatusMark::Keyboard,
                        item_rectangle,
                        status_mark_half(),
                        if keyboard_available {
                            tray_icon_rgba()
                        } else {
                            panel_disabled_rgba()
                        },
                    );
                }
            }
        }
    }
    // Published tray icons occupy boxes beyond client-drawn `tray_inlays`; each box is a click
    // target kept at every detail level while its inner picture sheds with control marks.
    let published = tray_items();
    for (item_rectangle, item) in program_boxes_of(output)
        .into_iter()
        .skip(output.tray_inlays)
        .zip(published.iter())
        .take(output.tray_items)
    {
        skin::bar_button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(item_rectangle),
            &button_look,
            skin::State::REST.hovered(item_rectangle.contains(pointer)),
        );
        push_published_icon(
            scene.solids,
            grid,
            tray_inlay_rect(item_rectangle),
            item,
            detail,
        );
    }
    // The overflow button stands where the strip runs out of room, and lists
    // every published icon. It wears the same mark as the status group's own
    // overflow button, because it means the same thing.
    if let Some(rectangle) = tray_overflow_box_of(output) {
        skin::bar_button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(rectangle),
            &button_look,
            skin::State::REST
                .hovered(rectangle.contains(pointer))
                .selected(tray_overflow_output().is_some()),
        );
        if detail.draws_controls() {
            push_status_mark_in(
                &mut scene,
                grid,
                StatusMark::Overflow,
                rectangle,
                status_mark_half(),
                tray_icon_rgba(),
            );
        }
    }
    // The clock opens the calendar, so it lights under the pointer like every
    // other bar control. Its reading is a label like any other and goes at the
    // first detail level; the box it stands in is a click target and stays.
    if let Some(box_rectangle) = status.clock {
        skin::bar_button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(box_rectangle),
            &button_look,
            skin::State::REST
                .hovered(box_rectangle.contains(pointer) && calendar_layout(output).is_some()),
        );
        if let (Some(time), true) = (readings.clock, detail.draws_readings()) {
            // Time over date, both in the smaller face so the pair fits the
            // bar's height. Each line is right-aligned in the same reserved
            // box the one-line reading used to fill.
            let font = bar_clock_font();
            let (time_label, date_label) = if side {
                // A column writes both in the same order, each line in the
                // middle of it, and the seconds as a line between them.
                let clock = side_clock(time, box_rectangle);
                for (lines, y) in [(&clock.times, clock.times_y), (&clock.dates, clock.dates_y)] {
                    push_column_lines(&mut scene, grid, font, lines, box_rectangle, y, text_rgba());
                }
                if let Some(seconds) = clock.seconds {
                    skin::progress(
                        &mut ScenePainter::solids(scene.solids, grid),
                        &theme,
                        area(seconds.track),
                        seconds.filled,
                        &level_look(),
                    );
                }
                (String::new(), String::new())
            } else {
                locale_clock_lines(time)
            };
            let block_height = if date_label.is_empty() {
                font.line_height
            } else {
                font.line_height * 2 + CLOCK_LINE_GAP
            };
            let time_y = bar.y + (bar_height() - block_height) / 2 + CLOCK_VERTICAL_NUDGE;
            let date_y = time_y + font.line_height + CLOCK_LINE_GAP;
            push_label(
                &mut scene,
                grid,
                font,
                &time_label,
                box_rectangle.right() - text_width(font, &time_label),
                time_y,
                text_rgba(),
            );
            push_label(
                &mut scene,
                grid,
                font,
                &date_label,
                box_rectangle.right() - text_width(font, &date_label),
                date_y,
                text_rgba(),
            );
        }
    }
    // The frame-rate readout opens nothing and is never pressed, so its box is
    // a reservation for a reading rather than a control: it lights under no
    // pointer and disappears entirely with the rest of the bar's readings.
    if let (Some(box_rectangle), Some(rate), true) = (
        status.frame_rate,
        readings.frame_rate,
        detail.draws_readings(),
    ) {
        // Battery charge now has its own button in the status group (opening Power) rather than
        // sharing this display-FPS readout box.
        if side {
            push_column_lines(
                &mut scene,
                grid,
                detail_font(),
                &side_frame_rate_lines(rate),
                box_rectangle,
                box_rectangle.y,
                frame_rate_rgba(),
            );
        } else {
            let label = frame_rate_label(rate);
            push_label(
                &mut scene,
                grid,
                body_font(),
                &label,
                box_rectangle.right() - text_width(body_font(), &label),
                label_y,
                frame_rate_rgba(),
            );
        }
    }
    push_status_area(
        &mut scene,
        grid,
        output,
        pointer,
        detail,
        &readings.status,
        &mut notices,
    );
    if notices.is_empty() && bar_targets_settling() {
        push_veil(scene.solids, grid, bar, settling_veil_rgba(), true);
    }
    notices
}

/// Built-in mark colors for protected bar notices.
///
/// Dark bars keep Original's exact shades; light bars use a built-in dark-ink
/// counterpart so notices read cleanly on light themes without stamping a dark
/// slab across the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BarNoticePalette {
    warning: Color,
    on_warning: Color,
    recording: Color,
    text: Color,
    status_dim: Color,
    volume_muted: Color,
    panel_disabled: Color,
    button_hover: Color,
    scheme: Scheme,
}

impl BarNoticePalette {
    const DARK: Self = Self {
        warning: ShellPalette::ORIGINAL.status.warning,
        on_warning: ShellPalette::ORIGINAL.status.on_warning,
        recording: ShellPalette::ORIGINAL.status.recording,
        text: ShellPalette::ORIGINAL.text,
        status_dim: ShellPalette::ORIGINAL.status_dim,
        volume_muted: ShellPalette::ORIGINAL.volume_muted,
        panel_disabled: ShellPalette::ORIGINAL.panel_disabled,
        button_hover: ShellPalette::ORIGINAL.button_hover,
        scheme: Scheme::Dark,
    };

    /// Built-in dark-ink counterpart for light bars and high-contrast light
    /// grounds. Stored directly as compile-time constants beside
    /// `ShellPalette::ORIGINAL` so light bars never depend on optional
    /// packaged themes in `SHIPPED`.
    const LIGHT: Self = Self {
        warning: ShellPalette::LIGHT_BAR_NOTICE_WARNING,
        on_warning: ShellPalette::LIGHT_BAR_NOTICE_ON_WARNING,
        recording: ShellPalette::LIGHT_BAR_NOTICE_RECORDING,
        text: ShellPalette::LIGHT_BAR_NOTICE_TEXT,
        status_dim: ShellPalette::LIGHT_BAR_NOTICE_MUTED,
        volume_muted: ShellPalette::LIGHT_BAR_NOTICE_MUTED,
        panel_disabled: ShellPalette::LIGHT_BAR_NOTICE_MUTED,
        button_hover: ShellPalette::LIGHT_BAR_NOTICE_BUTTON_HOVER,
        scheme: Scheme::Light,
    };

    const fn light() -> Self {
        Self::LIGHT
    }

    /// Lighter built-in neutral ink for a hovered dark-bar dim or muted
    /// microphone when Original's `#828282` sits just under 3:1 on a theme's
    /// own hover shade. Original itself passes without lifting.
    const DARK_HOVER_DIM: Color = ShellPalette::ORIGINAL.frame_rate;

    fn contrasts_with(self, background: [u8; 3]) -> bool {
        contrast_ratio(self.warning.rgb_channels(), background) >= 3.0
            && contrast_ratio(self.recording.rgb_channels(), background) >= 3.0
            && contrast_ratio(self.text.rgb_channels(), background) >= 4.5
            && contrast_ratio(self.status_dim.rgb_channels(), background) >= 3.0
            && contrast_ratio(self.volume_muted.rgb_channels(), background) >= 3.0
            && contrast_ratio(self.panel_disabled.rgb_channels(), background) >= 3.0
    }
}

#[derive(Clone, Copy)]
enum BarNoticeHover {
    Warning,
    Microphone {
        recording: bool,
        muted: bool,
        dot: MicrophoneDot,
    },
}

fn composite_over_opaque(background: [u8; 3], foreground: Color) -> [u8; 3] {
    let [red, green, blue, alpha] = foreground.to_rgba();
    let alpha = f32::from(alpha) / 255.0;
    let mix = |bg: u8, fg: u8| {
        (f32::from(bg) * (1.0 - alpha) + f32::from(fg) * alpha)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [
        mix(background[0], red),
        mix(background[1], green),
        mix(background[2], blue),
    ]
}

fn bar_slot_clear(output: ShellOutput, inlay_slots: &[Rect], slot: Rect) -> bool {
    let bar = bar_rect(output);
    if !rectangle_fits(slot, bar) {
        return false;
    }
    if inlay_slots.iter().any(|&inlay| overlaps(inlay, slot)) {
        return false;
    }
    if overlaps(menu_button_rect(output), slot) {
        return false;
    }
    if virtual_desktop_selector(output, output.desktops)
        .is_some_and(|selector| overlaps(selector, slot))
    {
        return false;
    }
    if window_strip(output).is_some_and(|strip| overlaps(strip, slot)) {
        return false;
    }
    let status = bar_status(output);
    if status.clock.is_some_and(|clock| overlaps(clock, slot))
        || status.frame_rate.is_some_and(|rate| overlaps(rate, slot))
        || status
            .recording
            .is_some_and(|recording| recording != slot && overlaps(recording, slot))
    {
        return false;
    }
    if let Some(tray) = status.tray {
        for index in 0..built_in_tray_items().len() {
            let item = tray_item_rect(output.edge, tray, index);
            if item != slot && overlaps(item, slot) {
                return false;
            }
        }
        if program_boxes_of(output)
            .into_iter()
            .chain(tray_overflow_box_of(output))
            .any(|item| overlaps(item, slot))
        {
            return false;
        }
    }
    if let Some(area) = status.status {
        match area {
            StatusArea::Overflow(rectangle) => {
                if overlaps(rectangle, slot) {
                    return false;
                }
            }
            StatusArea::Group(group) => {
                if status_button_rects(output.edge, group, output.status)
                    .into_iter()
                    .any(|(_, rectangle)| rectangle != slot && overlaps(rectangle, slot))
                {
                    return false;
                }
            }
        }
    }
    true
}

/// Checks whether the active theme's already-painted bar gives `slot` an
/// opaque, unobstructed, high-contrast ground for SeedDesk's built-in dark or
/// light notice palette. `painted` is what the bar's skin or recipe painted
/// ([`painted_bar`]); the palette must read against all of it that stands over
/// `slot` beyond the face ([`skin::bar_surface_over`]) as well as against the
/// face. Returns `None` when an opaque built-in backing is needed to keep the
/// mark visible.
fn bar_notice_ground(
    active: &Theme,
    painted: Option<&[skin::Op]>,
    output: ShellOutput,
    inlay_slots: &[Rect],
    slot: Rect,
) -> Option<BarNoticePalette> {
    if !bar_slot_clear(output, inlay_slots, slot) {
        return None;
    }
    let bar = active.palette.shell.bar;
    if bar.alpha() != 255 || !(0..=2).contains(&active.shape.shell.edge) {
        return None;
    }
    if high_contrast() {
        let [red, green, blue, _] = contrasted_in(bar.to_rgba(), Ink::Fill, active.scheme);
        return match active.scheme {
            // Under dark high contrast, only a bar that maps to pure black
            // gives the built-in dark marks (including thick solid marks
            // darkened by `Ink::Fill`) the same separation as Original.
            Scheme::Dark => ([red, green, blue] == [0, 0, 0]).then_some(BarNoticePalette::DARK),
            Scheme::Light => {
                let light = BarNoticePalette::light();
                light.contrasts_with([red, green, blue]).then_some(light)
            }
        };
    }
    let layers = match painted {
        Some(painted) => skin::bar_surface_over(painted, area(bar_rect(output)), area(slot))?,
        None => Vec::new(),
    };
    // Every ground a mark may stand on: the face, and each layer laid over every ground under it,
    // which may cover the slot only in part and so leaves those showing too.
    let mut grounds = vec![bar.rgb_channels()];
    for layer in layers {
        let laid = grounds
            .iter()
            .flat_map(|ground| {
                layer
                    .iter()
                    .map(move |tint| composite_over_opaque(*ground, *tint))
            })
            .collect::<Vec<_>>();
        for ground in laid {
            if !grounds.contains(&ground) {
                grounds.push(ground);
            }
        }
        if grounds.len() > MAX_NOTICE_GROUNDS {
            return None;
        }
    }
    let light = BarNoticePalette::light();
    let order = match active.scheme {
        Scheme::Light => [light, BarNoticePalette::DARK],
        Scheme::Dark => [BarNoticePalette::DARK, light],
    };
    order.into_iter().find(|candidate| {
        grounds
            .iter()
            .all(|ground| candidate.contrasts_with(*ground))
    })
}

/// The most grounds a bar's art may leave under one notice before SeedDesk lays its own backing
/// there instead of weighing them all.
const MAX_NOTICE_GROUNDS: usize = 64;

/// What `active` paints `output`'s bar with, exactly as it is drawn; nothing for a bar drawn by
/// the plain standard skin, which lays only its face and edge.
fn painted_bar(active: &Theme, output: ShellOutput) -> Option<Vec<skin::Op>> {
    // High contrast draws the standard bar, and its notices are judged on its face alone.
    if high_contrast() || skin::Kind::Bar.draws_standard(active) {
        return None;
    }
    let mut painted = skin::Recording::new();
    paint_bar(&mut painted, active, output.edge, bar_rect(output));
    Some(painted.ops)
}

/// Which built-in notice palette `slot` on `output`'s bar is drawn in under `active`, as the bar's
/// notices decide it; none where it needs an opaque built-in backing.
#[cfg(test)]
pub(super) fn bar_notice_scheme(active: &Theme, output: ShellOutput, slot: Rect) -> Option<Scheme> {
    let painted = painted_bar(active, output);
    bar_notice_ground(active, painted.as_deref(), output, &[], slot).map(|palette| palette.scheme)
}

fn bar_notice_active_hover(
    active: &Theme,
    base: BarNoticePalette,
    notice: BarNoticeHover,
) -> Option<BarNoticePalette> {
    let hover = active.palette.shell.button_hover;
    if hover.alpha() != 255 {
        return None;
    }
    let background = if high_contrast() {
        let [red, green, blue, _] = contrasted_in(hover.to_rgba(), Ink::Fill, active.scheme);
        [red, green, blue]
    } else {
        hover.rgb_channels()
    };
    match notice {
        BarNoticeHover::Warning => {
            (contrast_ratio(base.warning.rgb_channels(), background) >= 3.0).then_some(base)
        }
        BarNoticeHover::Microphone {
            recording,
            muted,
            dot,
        } => {
            let dot_color = match dot {
                MicrophoneDot::Recording => base.recording,
                MicrophoneDot::Unsure => base.warning,
            };
            if contrast_ratio(dot_color.rgb_channels(), background) < 3.0 {
                return None;
            }
            let mut adjusted = base;
            if recording {
                if contrast_ratio(adjusted.text.rgb_channels(), background) < 4.5 {
                    return None;
                }
            } else if contrast_ratio(adjusted.status_dim.rgb_channels(), background) < 3.0 {
                if adjusted.scheme == Scheme::Dark
                    && contrast_ratio(BarNoticePalette::DARK_HOVER_DIM.rgb_channels(), background)
                        >= 3.0
                {
                    adjusted.status_dim = BarNoticePalette::DARK_HOVER_DIM;
                } else {
                    return None;
                }
            }
            if muted && contrast_ratio(adjusted.volume_muted.rgb_channels(), background) < 3.0 {
                if adjusted.scheme == Scheme::Dark
                    && contrast_ratio(BarNoticePalette::DARK_HOVER_DIM.rgb_channels(), background)
                        >= 3.0
                {
                    adjusted.volume_muted = BarNoticePalette::DARK_HOVER_DIM;
                } else {
                    return None;
                }
            }
            Some(adjusted)
        }
    }
}

impl BarNotices {
    fn is_empty(&self) -> bool {
        self.warning.is_none() && self.microphone.is_none() && self.recording.is_none()
    }

    pub(super) fn draw(
        self,
        mut scene: SceneLayers<'_>,
        grid: OutputGrid,
        output: ShellOutput,
        pointer: Point,
        detail: SceneDetail,
        readings: &StatusReadings,
    ) -> (Vec<TrustedRun>, Option<MicrophoneSlot>) {
        if self.is_empty() {
            return (Vec::new(), None);
        }
        let bar = bar_rect(output);
        let active_theme = shell_theme();
        let active_bar_painted = painted_bar(&active_theme, output);
        let active_button_look = bar_button_look();
        let mut runs = Vec::new();

        // Keep the active theme's bar background and decorative trim intact
        // whenever it already gives SeedDesk's built-in marks an opaque,
        // unobstructed, high-contrast ground; otherwise stamp an opaque
        // built-in bar piece over `slot`. Always register `slot` for renderer
        // protection and leave pointer claims on the real bar beneath.
        let mut paint_slot = |scene: &mut SceneLayers<'_>,
                              slot: Rect,
                              hover: Option<BarNoticeHover>,
                              draw_mark: &mut dyn FnMut(&mut SceneLayers<'_>, BarNoticePalette)|
         -> bool {
            let ground = bar_notice_ground(
                &active_theme,
                active_bar_painted.as_deref(),
                output,
                &self.inlay_slots,
                slot,
            );
            let hovered = hover.is_some() && slot.contains(pointer);
            let active_hover = ground
                .zip(hover)
                .filter(|_| hovered)
                .and_then(|(base, kind)| bar_notice_active_hover(&active_theme, base, kind));
            if active_hover.is_some() {
                skin::bar_button(
                    &mut ScenePainter::solids(scene.solids, grid),
                    &active_theme,
                    area(slot),
                    &active_button_look,
                    skin::State::REST.hovered(true),
                );
            }
            let run_start = scene.solids.len();
            shown_text::record_notice(slot, run_start);
            let (palette, contrast) = if let Some(base) = ground {
                let palette = active_hover.unwrap_or(base);
                if hovered && active_hover.is_none() {
                    let _trusted = TrustedSurface::enter();
                    if palette.scheme == Scheme::Light {
                        let fill = if high_contrast() {
                            contrasted_in(palette.button_hover.to_rgba(), Ink::Fill, Scheme::Light)
                        } else {
                            palette.button_hover.premultiplied()
                        };
                        push_solid(scene.solids, slot, fill, false);
                    } else {
                        let original = shell_theme();
                        let mut painter = ScenePainter::solids(scene.solids, grid);
                        skin::bar_button(
                            &mut painter,
                            &original,
                            area(slot),
                            &bar_button_look(),
                            skin::State::REST.hovered(true),
                        );
                    }
                }
                let contrast = if palette.scheme == Scheme::Light {
                    TrustedContrast::Keep
                } else {
                    TrustedContrast::Dark
                };
                (palette, contrast)
            } else {
                let _trusted = TrustedSurface::enter();
                let original = shell_theme();
                let mut painter = ScenePainter::solids(scene.solids, grid);
                paint_bar(&mut painter, &original, output.edge, slot);
                if hovered {
                    skin::bar_button(
                        &mut painter,
                        &original,
                        area(slot),
                        &bar_button_look(),
                        skin::State::REST.hovered(true),
                    );
                }
                (BarNoticePalette::DARK, TrustedContrast::Dark)
            };
            draw_mark(scene, palette);
            runs.push(TrustedRun {
                range: run_start..scene.solids.len(),
                contrast,
            });
            ground.is_some()
        };

        if let Some(slot) = self.warning {
            let _ = paint_slot(
                &mut scene,
                slot,
                Some(BarNoticeHover::Warning),
                &mut |scene, palette| {
                    let _trusted = TrustedSurface::enter();
                    push_warning_badge_with(
                        scene,
                        grid,
                        slot,
                        warning_count(),
                        detail.draws_controls(),
                        palette.warning.premultiplied(),
                        palette.on_warning.premultiplied(),
                    );
                },
            );
        }
        let mut microphone_slot = None;
        if let Some(slot) = self.microphone {
            let dot = readings.microphone.unwrap_or(MicrophoneDot::Unsure);
            let known = readings.input.available && readings.input.muted.is_some();
            let muted = known && readings.input.muted.unwrap_or(false);
            let recording = known && dot == MicrophoneDot::Recording;
            let before_backing = SlotPosition::of(&scene);
            let mut before_mark = before_backing;
            let mut before_dot = before_backing;
            let kept_bar_ground = paint_slot(
                &mut scene,
                slot,
                Some(BarNoticeHover::Microphone {
                    recording,
                    muted,
                    dot,
                }),
                &mut |scene, palette| {
                    before_mark = SlotPosition::of(scene);
                    let _trusted = TrustedSurface::enter();
                    before_dot = push_microphone_mark_with(scene, grid, slot, readings, palette);
                },
            );
            microphone_slot = Some(MicrophoneSlot {
                slot,
                bar_ground: kept_bar_ground.then_some(self.bar_ground),
                before_backing,
                before_mark,
                before_dot,
                end: SlotPosition::of(&scene),
            });
        }
        if let Some((slot, readout)) = self.recording {
            let _ = paint_slot(&mut scene, slot, None, &mut |scene, palette| {
                push_recording_readout(scene, grid, slot, output.edge, readout, detail, palette);
            });
        }
        if bar_targets_settling() {
            push_veil(scene.solids, grid, bar, settling_veil_rgba(), true);
        }
        let end = SlotPosition::of(&scene);
        if let Some(slot) = &mut microphone_slot {
            slot.end = end;
        }
        (runs, microphone_slot)
    }
}

/// A busy desktop can shed the text. The live dot stays at every detail
/// level, even on a bar with room for that alone.
fn push_recording_readout(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    slot: Rect,
    edge: BarEdge,
    readout: RecordingReadout,
    detail: SceneDetail,
    palette: BarNoticePalette,
) {
    let running = matches!(readout, RecordingReadout::Running { .. });
    let gap = RECORDING_MARK_LENGTH;
    let light_high_contrast = high_contrast() && palette.scheme == Scheme::Light;
    let text_rgba = palette.text.premultiplied();
    let push_readout_label =
        |scene: &mut SceneLayers<'_>, font: ShellFont, text: &str, x: i32, y: i32| {
            let rasters_before = scene.rasters.len();
            if light_high_contrast {
                push_label(scene, grid, font, text, x, y, text_rgba);
            } else {
                let _trusted = TrustedSurface::enter();
                push_label(scene, grid, font, text, x, y, text_rgba);
            }
            #[cfg(test)]
            for raster in &mut scene.rasters[rasters_before..] {
                raster.trusted = true;
            }
            let _ = rasters_before;
        };
    if edge.is_side() || slot.width <= gap {
        push_solid(
            scene.solids,
            Rect {
                x: slot.x + (slot.width - RECORDING_DOT) / 2,
                y: if edge.is_side() {
                    slot.y
                } else {
                    slot.y + (slot.height - RECORDING_DOT) / 2
                },
                width: RECORDING_DOT,
                height: RECORDING_DOT,
            },
            if running {
                palette.recording.premultiplied()
            } else {
                palette.panel_disabled.premultiplied()
            },
            false,
        );
        if edge.is_side() && detail.draws_readings() && slot.height > gap {
            let (font, lines) = {
                let _trusted = TrustedSurface::enter();
                let font = detail_font();
                let mut lines = side_recording_lines(readout, slot.width - 2);
                lines.truncate(((slot.height - gap) / font.line_height) as usize);
                (font, lines)
            };
            let mut y = slot.y + gap;
            for line in &lines {
                let x = slot.x + (slot.width - text_width(font, line)) / 2;
                push_readout_label(scene, font, line, x, y);
                y += font.line_height;
            }
        }
        return;
    }
    let (font, label, x) = {
        let _trusted = TrustedSurface::enter();
        let font = body_font();
        let label = fitted_text(
            font,
            &readout.label(),
            slot.width - if running { gap } else { 0 },
        );
        let x = slot.right() - text_width(font, &label);
        (font, label, x)
    };
    if running {
        push_solid(
            scene.solids,
            Rect {
                x: x - gap,
                y: slot.y + (slot.height - RECORDING_DOT) / 2,
                width: RECORDING_DOT,
                height: RECORDING_DOT,
            },
            palette.recording.premultiplied(),
            false,
        );
    }
    if detail.draws_readings() {
        push_readout_label(
            scene,
            font,
            &label,
            x,
            slot.y + (slot.height - font.line_height) / 2,
        );
    }
}

/// Draws the bar face and its window-facing border: skins draw that line along the top for bottom
/// bars, so non-bottom bars relocate it to their inner edge unless the theme uses a full shaped-box
/// outline.
fn paint_bar(
    painter: &mut dyn skin::Painter,
    theme: &seeddesk_ui::appearance::theme::Theme,
    edge: BarEdge,
    bar: Rect,
) {
    let look = bar_look();
    let Some(outline) = look.edge.filter(|_| {
        edge != BarEdge::Bottom
            && look
                .shaped(area(bar), skin::State::REST)
                .is_some_and(|shaped| shaped.is_plain())
    }) else {
        skin::bar(painter, theme, area(bar), &look);
        return;
    };
    let faced = skin::Look { edge: None, ..look };
    skin::bar(painter, theme, area(bar), &faced);
    let inner = match edge {
        BarEdge::Bottom => BarEdge::Top,
        BarEdge::Top => BarEdge::Bottom,
        BarEdge::Left => BarEdge::Right,
        BarEdge::Right => BarEdge::Left,
    };
    painter.part(skin::Part::Edge);
    painter.fill(area(inner.strip(bar, outline.width as i32)), outline.color);
}

fn push_column_lines(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    font: ShellFont,
    lines: &[String],
    column: Rect,
    y: i32,
    rgba: [u8; 4],
) {
    let mut y = y;
    for line in lines {
        push_label(
            scene,
            grid,
            font,
            line,
            column.x + (column.width - text_width(font, line)) / 2,
            y,
            rgba,
        );
        y += font.line_height;
    }
}

/// Draws the bar's system-status group (or a single collapsed button when too narrow). Keeps the
/// microphone button when recording or unsure so its privacy notice survives detail shedding.
fn push_status_area(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    output: ShellOutput,
    pointer: Point,
    detail: SceneDetail,
    readings: &StatusReadings,
    notices: &mut BarNotices,
) {
    let Some(area) = bar_status(output).status else {
        return;
    };
    let theme = shell_theme();
    let button_look = bar_button_look();
    match area {
        StatusArea::Overflow(rectangle) => {
            skin::bar_button(
                &mut ScenePainter::solids(scene.solids, grid),
                &theme,
                self::area(rectangle),
                &button_look,
                skin::State::REST.hovered(rectangle.contains(pointer)),
            );
            if detail.draws_controls() {
                push_status_mark_in(
                    scene,
                    grid,
                    StatusMark::Overflow,
                    rectangle,
                    status_mark_half(),
                    tray_icon_rgba(),
                );
            }
        }
        StatusArea::Group(group) => {
            for (button, rectangle) in status_button_rects(output.edge, group, output.status) {
                if button == SystemButton::Microphone && readings.microphone.is_some() {
                    notices.microphone = Some(rectangle);
                    continue;
                }
                skin::bar_button(
                    &mut ScenePainter::solids(scene.solids, grid),
                    &theme,
                    self::area(rectangle),
                    &button_look,
                    skin::State::REST.hovered(rectangle.contains(pointer)),
                );
                if detail.draws_controls() {
                    if output.edge.is_side() {
                        push_side_status_button(scene, grid, button, rectangle, readings);
                    } else {
                        push_status_button(scene, grid, button, rectangle, readings);
                    }
                }
            }
        }
    }
}

fn push_side_status_button(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    button: SystemButton,
    rectangle: Rect,
    readings: &StatusReadings,
) {
    let width = tray_item_width().min(rectangle.width);
    let mark = Rect {
        x: rectangle.x + (rectangle.width - width) / 2,
        width,
        ..rectangle
    };
    let Some(battery) = readings.battery.filter(|_| button == SystemButton::Battery) else {
        // A row's button is deeper than a column's is long, and the level
        // under a mark is drawn that far from its middle.
        let deeper = ((bar_height() - rectangle.height) / 2).clamp(0, STATUS_LEVEL_HEIGHT);
        return push_status_button(
            scene,
            grid,
            button,
            Rect {
                y: mark.y - deeper,
                height: mark.height + deeper * 2,
                ..mark
            },
            readings,
        );
    };
    let width = status_icon_size();
    push_battery_mark_in(
        scene,
        grid,
        Rect {
            x: rectangle.x + (rectangle.width - width) / 2,
            width,
            height: tray_item_width(),
            ..rectangle
        },
        battery,
    );
    let (label, ink) = battery_charge_label(battery);
    push_column_lines(
        scene,
        grid,
        detail_font(),
        &[label],
        rectangle,
        rectangle.bottom() - detail_font().line_height - status_label_gap() / 2,
        ink,
    );
}

fn push_status_button(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    button: SystemButton,
    rectangle: Rect,
    readings: &StatusReadings,
) {
    let half = status_mark_half();
    let mark = |scene: &mut SceneLayers<'_>, mark, rgba| {
        push_status_mark_in(scene, grid, mark, rectangle, half, rgba);
    };
    match button {
        SystemButton::Network => {
            push_network_mark(scene, grid, rectangle, &readings.network);
        }
        SystemButton::Bluetooth => {
            let theme = shell_theme();
            let p = &theme.palette.shell;
            let (rgba, crossed) = match (
                readings.bluetooth.adapter,
                readings.bluetooth.powered,
                readings.bluetooth.connected,
            ) {
                (false, _, _) => (p.status_dim.premultiplied(), true),
                (_, false, _) => (p.status_dim.premultiplied(), true),
                (_, _, 0) => (p.tray_icon.premultiplied(), false),
                _ => (p.status_active.premultiplied(), false),
            };
            mark(scene, StatusMark::Bluetooth, rgba);
            if crossed {
                mark(scene, StatusMark::Cross, rgba);
            }
        }
        SystemButton::Audio => {
            let reading = readings.output.reading;
            let rgba = if reading.is_some() {
                tray_icon_rgba()
            } else {
                shell_rgba(|p| p.status_dim)
            };
            mark(scene, StatusMark::Speaker, rgba);
            match reading {
                Some(reading) if reading.muted => {
                    mark(scene, StatusMark::SpeakerMuted, volume_muted_rgba());
                }
                Some(_) => mark(scene, StatusMark::SpeakerWaves, rgba),
                None => mark(scene, StatusMark::Cross, rgba),
            }
            // The volume itself, as a line under the mark. It is a reading and
            // never a slider: the volume is set with the keys and in Audio
            // Control, and a bar that could be dragged would be a mixer.
            if let Some(reading) = reading.filter(|reading| !reading.muted) {
                push_status_level(scene.solids, grid, rectangle, reading.percent);
            }
        }
        SystemButton::Microphone => {
            let _ = push_microphone_mark(scene, grid, rectangle, readings);
        }
        SystemButton::Keyboard => {
            let label = keyboard_button_label(readings);
            push_label(
                scene,
                grid,
                detail_font(),
                &label,
                rectangle.x + (rectangle.width - text_width(detail_font(), &label)) / 2,
                rectangle.y + (rectangle.height - detail_font().line_height) / 2,
                if readings.typing.input_method {
                    shell_rgba(|p| p.status_active)
                } else {
                    text_rgba()
                },
            );
        }
        SystemButton::Battery => push_battery_mark(scene, grid, rectangle, readings.battery),
        SystemButton::Displays => mark(scene, StatusMark::Display, tray_icon_rgba()),
    }
}

fn push_status_level(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    rectangle: Rect,
    percent: u32,
) {
    let width = rectangle.width - status_label_padding() * 2;
    if width <= 0 {
        return;
    }
    let track = Rect {
        x: rectangle.x + status_label_padding(),
        y: rectangle.bottom() - status_label_padding(),
        width,
        height: STATUS_LEVEL_HEIGHT,
    };
    skin::progress(
        &mut ScenePainter::solids(elements, grid),
        &shell_theme(),
        area(track),
        filled_track(track.width, percent),
        &level_look(),
    );
}

fn push_network_mark(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    rectangle: Rect,
    network: &crate::system_status::NetworkStatus,
) {
    use crate::system_status::{NetworkKind, NetworkState};
    let half = status_mark_half();
    let mark = |scene: &mut SceneLayers<'_>, mark, rgba| {
        push_status_mark_in(scene, grid, mark, rectangle, half, rgba);
    };
    let theme = shell_theme();
    let p = &theme.palette.shell;
    let dim = p.status_dim.premultiplied();
    let connected = network.state == NetworkState::Connected;
    let rgba = match network.state {
        NetworkState::Connected => p.tray_icon.premultiplied(),
        NetworkState::Connecting => p.status_active.premultiplied(),
        _ => dim,
    };
    if network.kind == NetworkKind::Ethernet && connected {
        mark(scene, StatusMark::WiredNetwork, rgba);
        return;
    }
    // Everything else is drawn as reception, including a machine with nothing
    // connected: the outline says how many bands there are and the filled ones
    // say how many are really there.
    mark(scene, StatusMark::Wireless, dim);
    if connected {
        let arcs = match network.signal {
            Some(0..=25) => 0,
            Some(26..=50) => 1,
            Some(51..=75) => 2,
            // A connection whose strength nothing states — a cable, a modem —
            // is drawn whole rather than guessed at a level.
            Some(_) | None => WIRELESS_ARCS,
        };
        mark(scene, StatusMark::WirelessBands(arcs), rgba);
        return;
    }
    if network.state == NetworkState::Connecting {
        mark(scene, StatusMark::WirelessBands(0), rgba);
        return;
    }
    mark(scene, StatusMark::Cross, dim);
}

fn push_microphone_mark(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    rectangle: Rect,
    readings: &StatusReadings,
) -> SlotPosition {
    let theme = shell_theme();
    let p = &theme.palette.shell;
    push_microphone_mark_with(
        scene,
        grid,
        rectangle,
        readings,
        BarNoticePalette {
            warning: p.status.warning,
            on_warning: p.status.on_warning,
            recording: p.status.recording,
            text: p.text,
            status_dim: p.status_dim,
            volume_muted: p.volume_muted,
            panel_disabled: p.panel_disabled,
            button_hover: p.button_hover,
            scheme: theme.scheme,
        },
    )
}

fn push_microphone_mark_with(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    rectangle: Rect,
    readings: &StatusReadings,
    palette: BarNoticePalette,
) -> SlotPosition {
    let dim = palette.status_dim.premultiplied();
    let half = status_mark_half();
    let mark = |scene: &mut SceneLayers<'_>, mark, rgba| {
        push_status_mark_in(scene, grid, mark, rectangle, half, rgba);
    };
    let known = readings.input.available && readings.input.muted.is_some();
    let muted = readings.input.muted.unwrap_or(false);
    let recording = readings.microphone == Some(MicrophoneDot::Recording);
    let rgba = if !known {
        dim
    } else if recording {
        palette.text.premultiplied()
    } else {
        // The idle appearance, in the button's own place: a microphone that
        // is there and quiet, drawn back rather than taken away.
        dim
    };
    mark(scene, StatusMark::Microphone, rgba);
    if known && muted {
        mark(
            scene,
            StatusMark::Cross,
            palette.volume_muted.premultiplied(),
        );
    }
    // The dim cross says "no input device" or "no server", never "no answer
    // yet": while the desktop has no answer, the amber dot says that instead.
    if !known && (readings.activity.known || readings.activity.no_server) {
        mark(scene, StatusMark::Cross, dim);
    }
    let before_dot = SlotPosition::of(scene);
    // The dot follows the combined microphone state (remembered sound-server
    // evidence, stale-list state, PipeWire's graph, and the kernel's
    // open-microphone check), whatever the default input is. A muted microphone
    // with a program still attached to it keeps its dot: the two are separate
    // facts, and hiding one behind the other is exactly the mistake that makes
    // somebody think they cannot be heard.
    let dot = match readings.microphone {
        Some(MicrophoneDot::Recording) => palette.recording,
        Some(MicrophoneDot::Unsure) => palette.warning,
        None => return before_dot,
    };
    push_corner_dot(scene, grid, rectangle, half, dot.premultiplied());
    before_dot
}

/// The dot a mark wears in the top right of the square it is drawn in, for the
/// one fact about it that has to be visible at a glance whatever the mark
/// itself is saying.
pub(super) fn push_corner_dot(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    rectangle: Rect,
    half: i32,
    rgba: [u8; 4],
) {
    let dot = shell_metric(|s| s.status_dot_half);
    let center = box_center(rectangle);
    push_status_mark(
        scene,
        grid,
        StatusMark::Dot,
        (center.0 + half - dot, center.1 - half + dot),
        dot,
        rgba,
    );
}

fn push_battery_mark(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    rectangle: Rect,
    battery: Option<BatteryReading>,
) {
    let Some(battery) = battery else {
        return;
    };
    // The battery stands at its button's left-hand end with its charge in
    // words beside it, so its own square is that end of the box rather than
    // the whole of it.
    push_battery_mark_in(
        scene,
        grid,
        Rect {
            x: rectangle.x + status_label_padding(),
            width: status_icon_size(),
            ..rectangle
        },
        battery,
    );
    let (label, ink) = battery_charge_label(battery);
    push_label(
        scene,
        grid,
        detail_font(),
        &label,
        rectangle.right() - status_label_padding() - text_width(detail_font(), &label),
        rectangle.y + (rectangle.height - detail_font().line_height) / 2,
        ink,
    );
}

fn battery_is_low(battery: BatteryReading) -> bool {
    battery.percent.is_some_and(|percent| percent <= 20) && !battery.charging
}

fn battery_charge_label(battery: BatteryReading) -> (String, [u8; 4]) {
    (
        match battery.percent {
            Some(percent) => format!("{percent}%"),
            None => "?".to_owned(),
        },
        if battery_is_low(battery) {
            warning_rgba()
        } else {
            text_rgba()
        },
    )
}

fn push_battery_mark_in(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    box_rectangle: Rect,
    battery: BatteryReading,
) {
    let half = status_mark_half();
    let low = battery_is_low(battery);
    let outline = if low {
        warning_rgba()
    } else {
        tray_icon_rgba()
    };
    push_status_mark_in(
        scene,
        grid,
        StatusMark::Battery,
        box_rectangle,
        half,
        outline,
    );
    if let Some(percent) = battery.percent {
        let fill = battery_fill_rect(box_rectangle, half, percent);
        if fill.width > 0 {
            push_solid(
                scene.solids,
                fill,
                if low {
                    warning_rgba()
                } else {
                    shell_rgba(|p| p.status_active)
                },
                false,
            );
        }
    }
    if battery.charging {
        // The bolt crosses the level, which is drawn in a colour of the same
        // weight, so it carries a ring of the bar's own colour a device pixel
        // wide: it stands on the bar there, as it does past the level.
        let center = box_center(box_rectangle);
        let step = device_pixel_scene_units(1, grid.scale_percent);
        for (dx, dy) in [(-step, 0), (step, 0), (0, -step), (0, step)] {
            push_status_mark(
                scene,
                grid,
                StatusMark::BatteryBolt,
                (center.0 + dx, center.1 + dy),
                half,
                bar_rgba(),
            );
        }
        push_status_mark_in(
            scene,
            grid,
            StatusMark::BatteryBolt,
            box_rectangle,
            half,
            shell_rgba(|p| p.status.unread),
        );
    }
}

/// The charge drawn inside a battery's outline, as far along as the reading
/// stands. The box comes from the same design grid the outline is written on,
/// so the two stay together at every size.
pub(super) fn battery_fill_rect(box_rectangle: Rect, half: i32, percent: u8) -> Rect {
    let unit = |design: f32| (design * half as f32 / STATUS_MARK_HALF).round() as i32;
    let (left, top, width, height) = BATTERY_FILL_DESIGN;
    let center_x = box_rectangle.x + box_rectangle.width / 2;
    let center_y = box_rectangle.y + box_rectangle.height / 2;
    let full = unit(width);
    Rect {
        x: center_x + unit(left),
        y: center_y + unit(top),
        width: i32::from(percent.min(100)) * full / 100,
        height: unit(height),
    }
}

/// Draws the status button hover caption above the bar; must claim no pointer or press so it never
/// swallows clicks on windows underneath.
pub(super) fn push_status_tip(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    layout: StatusTipLayout,
) {
    let theme = shell_theme();
    skin::tooltip(
        &mut ScenePainter::layers(scene, grid),
        &theme,
        area(layout.panel),
        &tooltip_look(),
    );
    push_label(
        scene,
        grid,
        detail_font(),
        &layout.text,
        layout.panel.x + shell_px(theme.spacing.shell.status_tip_padding),
        layout.panel.y + (layout.panel.height - detail_font().line_height) / 2,
        theme.palette.shell.text.premultiplied(),
    );
}

/// Draws the conditional warning badge: a smoothly rasterized amber warning
/// triangle carrying the exact number of rows in the bounded aggregate. The
/// triangle is the control's mark at every detail level; the digits follow the
/// other control labels when an exceptionally busy scene has to shed text.
fn push_warning_badge_with(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    item: Rect,
    count: usize,
    with_text: bool,
    triangle_rgba: [u8; 4],
    count_rgba: [u8; 4],
) {
    let center_x = item.x + item.width / 2;
    let center_y = item.y + item.height / 2;
    let device_x = grid.device_x(center_x);
    let device_y = grid.device_y(center_y);
    for run in warning_badge_runs(grid.scale_percent).iter() {
        push_device_run(
            scene.solids,
            grid,
            device_x + run.x,
            device_y + run.y,
            run.width,
            run.height,
            premultiplied_rgba(triangle_rgba, run.sample),
        );
    }
    if with_text {
        let label = count.min(warnings::MAX_WARNINGS).to_string();
        push_label(
            scene,
            grid,
            detail_font(),
            &label,
            center_x - text_width(detail_font(), &label) / 2,
            center_y + WARNING_BADGE_HALF_HEIGHT - detail_font().line_height - 2,
            count_rgba,
        );
    }
}

pub(super) const BAR_CHIP_DRAW: WidgetSite = widget_site!(Draw);

/// Draws an output's window/pinned-app chips (focused armed/outlined, hovered lit). Chips remain as
/// click targets at every detail level while marks and names shed; narrow open chips drop text
/// before the mark.
pub(super) fn push_window_buttons(
    mut scene: SceneLayers<'_>,
    grid: OutputGrid,
    index: usize,
    output: ShellOutput,
    state: &DesktopState,
    listed: &[BarEntry],
    detail: SceneDetail,
) {
    let theme = shell_theme();
    let dragged = bar_button_drag_state(state).map(|drag| drag.slot);
    let put_away = bar_put_away_windows(state);
    let keyboard = focused_window_place(state);
    let generation = generation_state(state);
    let attention = generation.attention_windows.clone();
    let Some(view) = displayed_bar_projection(state, index) else {
        return;
    };
    push_shell_scrollbar(scene.solids, grid, view.scrollbar, false);
    if detail.draws_readings() && detail.draws_labels_as_images() {
        chrome_slots::offer_panel_bar(state, output, index, &view);
    }
    for button in view.buttons {
        // Closed pinned apps sink darker than the bar and put-away windows draw as a shallower
        // recess; multi-window chips use `.all()` so one visible window keeps the chip active.
        let closed = button.entry.windows.is_empty();
        let away = closed
            || button
                .entry
                .windows
                .iter()
                .all(|window| put_away.contains(window));
        let dragging = dragged.as_ref() == Some(&button.entry.slot);
        // Matches any window in the chip (including owned dialogs holding keyboard focus) so the
        // strip highlights whichever program is receiving input.
        let focused = keyboard.is_some_and(|focused| button.entry.windows.contains(&focused));
        // A window of this place is waiting to be switched to: the button is
        // lit orange for the lit half of each flash and for good once the
        // flashing is over, exactly as a Windows taskbar button is.
        let lit = attention.iter().any(|window| {
            button.entry.windows.contains(&window_place(state, *window))
                && attention_lit(&generation, *window)
        });
        // Focus outline follows keyboard focus alone (never `dragging`, even though both arm the
        // fill) and stays drawn at every detail level the fill is.
        skin::bar_button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(button.rectangle),
            &window_button_look(closed, away).disabled(ink(panel_inset_rgba())),
            skin::State::REST
                .disabled(!button.available)
                .attention(lit)
                .pressed(focused || dragging)
                .selected(button.open)
                .focused(focused && button.available),
        );
        if !detail.draws_controls() {
            continue;
        }
        let ink = if !button.available {
            menu_disabled_text_rgba()
        } else if closed {
            pinned_closed_text_rgba()
        } else if away {
            panel_disabled_rgba()
        } else if lit {
            theme.palette.shell.status.on_attention.premultiplied()
        } else {
            text_rgba()
        };
        let content = window_button_content(&button);
        push_window_mark(
            scene.solids,
            grid,
            content.icon,
            &button.entry.mark,
            ink,
            if closed { PINNED_CLOSED_PERCENT } else { 100 },
        );
        push_label(
            &mut scene,
            grid,
            body_font(),
            &content.label,
            content.label_x,
            content.label_y,
            ink,
        );
        push_window_count(
            &mut scene,
            grid,
            button.rectangle,
            listed
                .iter()
                .find(|entry| bar_identity(state, &button.entry) == bar_identity(state, entry))
                .map_or(0, |entry| entry.windows.len()),
        );
    }
}

/// Draws the multi-window count badge over the corner of the program's mark rather than beside it
/// so every chip keeps uniform mark geometry across the strip.
pub(super) fn push_window_count(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    chip: Rect,
    windows: usize,
) {
    if windows < 2 {
        return;
    }
    let theme = shell_theme();
    let inset = shell_px(theme.spacing.shell.window_count_inset);
    let count = windows.to_string();
    let width = (text_width(detail_font(), &count)
        + shell_px(theme.spacing.shell.window_count_padding) * 2)
        .max(WINDOW_COUNT_SIZE);
    let plate = Rect {
        x: chip.x + inset,
        y: chip.y + inset,
        width,
        height: WINDOW_COUNT_SIZE,
    };
    push_mark_plate(
        scene.solids,
        grid,
        plate,
        theme.palette.shell.seed.premultiplied(),
    );
    push_label(
        scene,
        grid,
        detail_font(),
        &count,
        plate.x + (plate.width - text_width(detail_font(), &count)) / 2,
        plate.y + (plate.height - detail_font().line_height) / 2,
        theme.palette.shell.window_count_text.premultiplied(),
    );
}

/// Left-aligns the mark and name columns inside each chip (instead of centering) so marks stay
/// aligned across chips and do not shift when a resting chip expands its label.
pub(super) struct WindowButtonContent {
    pub(super) icon: Rect,
    /// The name as it is drawn, cut to what fits beside the mark, and empty on
    /// a chip with room for nothing but the mark.
    pub(super) label: String,
    pub(super) label_x: i32,
    pub(super) label_y: i32,
}

pub(super) fn window_button_content(button: &WindowButton) -> WindowButtonContent {
    let s = shell_spacing();
    let padding = shell_px(s.window_button_padding);
    let icon_w = shell_px(s.window_icon_half_width) * 2 + 1;
    let icon_h = shell_px(s.window_icon_half_height) * 2 + 1;
    let icon_gap = shell_px(s.window_icon_gap);
    let rectangle = button.rectangle;
    let label = fitted_text(
        body_font(),
        &button.entry.label,
        rectangle.width - padding * 2 - icon_w - icon_gap,
    );
    let left = rectangle.x + padding;
    WindowButtonContent {
        icon: Rect {
            x: left,
            y: rectangle.y + (rectangle.height - icon_h) / 2,
            width: icon_w,
            height: icon_h,
        },
        label,
        label_x: left + icon_w + icon_gap,
        label_y: rectangle.y + (rectangle.height - body_font().line_height) / 2,
    }
}

/// Draws a pointer-transparent window mark, falling back to a shell icon if the program's image is
/// unreadable; `light` (0-100%) dims program pictures to match closed/away chip brightness.
pub(super) fn push_window_mark(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    box_rectangle: Rect,
    mark: &WindowMark,
    rgba: [u8; 4],
    light: u32,
) {
    let picture = mark_picture(mark, mark_device_size(grid, box_rectangle));
    if let Some(picture) = picture {
        push_device_picture(elements, grid, box_rectangle, &picture, light);
        return;
    }
    let icon = match mark {
        WindowMark::Art(icon) => *icon,
        WindowMark::Picture(_) | WindowMark::Embedded { .. } | WindowMark::Owned { .. } => {
            WindowIcon::Plain
        }
    };
    push_window_icon(elements, grid, box_rectangle, icon, rgba);
}

/// Returns the largest square in device pixels inside `box_rectangle` so HiDPI displays rasterize
/// marks at native pixels rather than scaling logical ones, preserving aspect ratio via
/// `width.min(height)`.
pub(super) fn mark_device_size(grid: OutputGrid, box_rectangle: Rect) -> u32 {
    let width = grid.device_x(box_rectangle.right()) - grid.device_x(box_rectangle.x);
    let height = grid.device_y(box_rectangle.bottom()) - grid.device_y(box_rectangle.y);
    u32::try_from(width.min(height).max(0)).expect("a non-negative mark size fits u32")
}

pub(super) fn push_device_picture(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    box_rectangle: Rect,
    picture: &ProgramPicture,
    light: u32,
) {
    let width = grid.device_x(box_rectangle.right()) - grid.device_x(box_rectangle.x);
    let height = grid.device_y(box_rectangle.bottom()) - grid.device_y(box_rectangle.y);
    let size = i32::try_from(picture.size).expect("a mark size fits i32");
    let left = grid.device_x(box_rectangle.x) + (width - size) / 2;
    let top = grid.device_y(box_rectangle.y) + (height - size) / 2;
    for (rectangle, colour) in &picture.runs {
        push_device_run(
            elements,
            grid,
            left + rectangle.x,
            top + rectangle.y,
            rectangle.width,
            rectangle.height,
            dimmed(*colour, light),
        );
    }
}

/// One colour at `light` percent of its own brightness, keeping exactly the
/// coverage it had: what is dimmed is the picture, not how much of the chip it
/// covers, so a mark drawn dark is the same drawing rather than a fainter one.
pub(super) fn dimmed(colour: [u8; 4], light: u32) -> [u8; 4] {
    if light >= 100 {
        return colour;
    }
    let scaled = |channel: u8| {
        u8::try_from(u32::from(channel) * light / 100).expect("a scaled channel fits a byte")
    };
    [
        scaled(colour[0]),
        scaled(colour[1]),
        scaled(colour[2]),
        colour[3],
    ]
}

pub(super) fn push_window_icon(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    box_rectangle: Rect,
    icon: WindowIcon,
    rgba: [u8; 4],
) {
    let s = shell_spacing();
    let center_x = grid.device_x(box_rectangle.x + shell_px(s.window_icon_half_width));
    let center_y = grid.device_y(box_rectangle.y + shell_px(s.window_icon_half_height));
    for run in window_icon_runs(icon, grid.scale_percent).iter() {
        push_device_run(
            elements,
            grid,
            center_x + run.x,
            center_y + run.y,
            run.width,
            run.height,
            premultiplied_rgba(rgba, run.sample),
        );
    }
}

pub(super) const DESKTOP_ITEM_DRAW: WidgetSite = widget_site!(Draw);

/// Draws the `~/Desktop` icon grid. Must take `draws_names` (`SceneDetail::draws_entry_names`)
/// rather than the full detail level so composition stays coupled to `DesktopCompositionKey`
/// caching.
pub(super) fn push_desktop_grid(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    output: ShellOutput,
    entries: &[DesktopEntry],
    available: &[bool],
    total: usize,
    draws_names: bool,
) {
    let print_ground = print_ground();
    if draws_names {
        if let Some(note) = desktop_unavailable() {
            let desk = clear_of_bar(output);
            let top = desk.bottom() - 24;
            if let Some(ground) = print_ground {
                push_solid(
                    elements,
                    Rect {
                        x: desk.x,
                        y: top - 4,
                        width: desk.width,
                        height: detail_font().line_height + 8,
                    },
                    ground,
                    false,
                );
            }
            push_text(
                elements,
                grid,
                detail_font(),
                &fitted_text(detail_font(), &note, output.rectangle.width - 32),
                desk.x + 16,
                top,
                start_detail_rgba(),
            );
        }
    }
    for tile in desktop_grid(output, entries, total) {
        let faded = tile
            .entry
            .is_some_and(|index| !available.get(index).copied().unwrap_or(true));
        // The checker measures these labels and marks against the theme's
        // desktop colour. Keep that colour under them even over a print.
        if let Some(ground) = print_ground {
            push_solid(elements, tile.rectangle, ground, false);
        }
        let from = elements.len();
        let icon = Rect {
            x: tile.rectangle.x + (DESKTOP_TILE_WIDTH - DESKTOP_ICON_WIDTH) / 2,
            y: tile.rectangle.y + DESKTOP_ICON_TOP,
            width: DESKTOP_ICON_WIDTH,
            height: DESKTOP_ICON_HEIGHT,
        };
        let shown = tile.entry.and_then(|index| entries.get(index));
        // Sanitizes bidi/invisible code points via `on_one_line` and keeps the extension from the
        // last dot whole when truncating (matching File Explorer); renaming edits the raw name.
        let (label, suffix, folder) = match shown {
            Some(entry) => {
                let label = seeddesk_ui::hidden_characters::on_one_line(&entry.label).into_owned();
                let suffix = label.rfind('.').filter(|&dot| dot > 0);
                (label, suffix, entry.directory)
            }
            // The overflow tile stands for entries of every kind, and opens
            // the directory holding them, so it wears the folder.
            None => (format!("+{} more", tile.remaining), None, true),
        };
        let (marks, colors) = if folder {
            (
                [PatchMark::FolderBack, PatchMark::FolderFront],
                [folder_back_rgba(), folder_front_rgba()],
            )
        } else {
            (
                [PatchMark::FilePage, PatchMark::FileMark],
                [file_page_rgba(), file_mark_rgba()],
            )
        };
        for (mark, rgba) in marks.into_iter().zip(colors) {
            push_patch_mark(elements, grid, mark, icon.x, icon.y, rgba);
        }
        if draws_names {
            let text = Rect {
                x: tile.rectangle.x + DESKTOP_LABEL_PADDING,
                y: icon.bottom() + DESKTOP_LABEL_GAP,
                width: DESKTOP_TILE_WIDTH - DESKTOP_LABEL_PADDING * 2,
                height: tile.rectangle.bottom() - icon.bottom() - DESKTOP_LABEL_GAP,
            };
            let rows = shell_text_rows_keeping_end(
                body_font(),
                &label,
                text.width,
                DESKTOP_LABEL_LINES,
                suffix,
            );
            for (index, row) in rows.iter().enumerate() {
                let y = text.y + index as i32 * body_font().line_height;
                if y + body_font().line_height > text.bottom() {
                    break;
                }
                let width = row.line.width.round() as i32;
                if width <= text.width {
                    push_text_line(
                        elements,
                        grid,
                        body_font(),
                        &row.line,
                        (&row.text, row.whole(&label)),
                        (text.x + (text.width - width) / 2, y),
                        text_rgba(),
                    );
                }
            }
        }
        if faded {
            for element in &mut elements[from..] {
                element.rgba = element.rgba.map(|channel| channel / 2);
            }
        }
    }
}

/// Draws a published tray icon (falling back to a first-letter mark if unreadable so the click
/// target remains). Under detail shedding, keeps the empty box target and drops the picture.
pub(super) fn push_published_icon(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    square: Rect,
    item: &PublishedIcon,
    detail: SceneDetail,
) {
    let Some(picture) = item.icon.as_ref().filter(|_| detail.draws_controls()) else {
        push_mark_frame(elements, grid, square, tray_icon_rgba());
        if !detail.draws_controls() {
            return;
        }
        let initial = item
            .title
            .chars()
            .find(|letter| letter.is_alphanumeric())
            .map_or_else(
                || "?".to_owned(),
                |letter| letter.to_uppercase().to_string(),
            );
        push_centered_text(
            elements,
            grid,
            body_font(),
            &initial,
            square,
            square.y + (square.height - body_font().line_height) / 2,
            tray_icon_rgba(),
        );
        return;
    };
    for (rectangle, colour) in picture_runs(picture) {
        push_solid(
            elements,
            Rect {
                x: square.x + rectangle.x,
                y: square.y + rectangle.y,
                ..rectangle
            },
            colour,
            false,
        );
    }
}

/// Compresses a bitmap into 2D color-merged rectangles over post-`quantized_coverage` painted
/// colors; skips alpha=0 pixels to keep scenes small and satisfy the broker's rejection of
/// invisible elements.
pub(super) fn picture_runs(picture: &icon::Bitmap) -> Vec<(Rect, [u8; 4])> {
    let painted = |index: usize| -> Option<[u8; 4]> {
        let pixel = picture.pixels[index];
        let alpha = quantized_coverage(pixel[3]);
        (alpha != 0).then(|| premultiplied_rgba([pixel[0], pixel[1], pixel[2], 255], alpha))
    };
    // One entry per rectangle still growing downward, holding where it started
    // in `drawn` so that a matching run on the next row can lengthen it.
    let mut drawn: Vec<(Rect, [u8; 4])> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    for row in 0..picture.height {
        let mut previous = std::mem::take(&mut open);
        let mut column = 0;
        while column < picture.width {
            let start = (row * picture.width + column) as usize;
            let painted_run = painted(start);
            let mut run = 1;
            while column + run < picture.width && painted(start + run as usize) == painted_run {
                run += 1;
            }
            if let Some(colour) = painted_run {
                let x = i32::try_from(column).expect("an icon column fits i32");
                let width = i32::try_from(run).expect("an icon run fits i32");
                let above = previous.iter().position(|index| {
                    let (rectangle, held) = &drawn[*index];
                    rectangle.x == x && rectangle.width == width && *held == colour
                });
                match above {
                    Some(position) => {
                        let index = previous.remove(position);
                        drawn[index].0.height += 1;
                        open.push(index);
                    }
                    None => {
                        open.push(drawn.len());
                        drawn.push((
                            Rect {
                                x,
                                y: i32::try_from(row).expect("an icon row fits i32"),
                                width,
                                height: 1,
                            },
                            colour,
                        ));
                    }
                }
            }
            column += run;
        }
    }
    drawn
}

/// Draws a status mark centered within `half` logical pixels, using cached rasters on image-capable
/// surfaces and coverage runs elsewhere (sampled once per size and render scale).
pub(super) fn push_status_mark(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    mark: StatusMark,
    center: (i32, i32),
    half: i32,
    rgba: [u8; 4],
) {
    let device_x = grid.device_x(center.0);
    let device_y = grid.device_y(center.1);
    if scene.images {
        if let Some(raster) = mark_raster(mark, half, grid.scale_percent, rgba) {
            let rectangle = grid.device_rect(
                device_x + raster.left,
                device_y + raster.top,
                i32::try_from(raster.image.width).expect("bounded raster width fits i32"),
                i32::try_from(raster.image.height).expect("bounded raster height fits i32"),
            );
            // A mark reaching an output's edge keeps the run path rather than
            // costing the generation its whole response, exactly as a label
            // placed against one does.
            if rectangle.fits(grid.output) {
                scene.rasters.push(PendingRasterSceneElement::new(
                    scene.solids.len(),
                    rectangle,
                    Arc::clone(&raster.image),
                    false,
                ));
                return;
            }
        }
    }
    push_status_mark_runs(scene.solids, grid, mark, center, half, rgba);
}

pub(super) fn push_status_mark_runs(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    mark: StatusMark,
    center: (i32, i32),
    half: i32,
    rgba: [u8; 4],
) {
    let device_x = grid.device_x(center.0);
    let device_y = grid.device_y(center.1);
    for run in status_mark_runs(mark, half, grid.scale_percent).iter() {
        push_device_run(
            elements,
            grid,
            device_x + run.x,
            device_y + run.y,
            run.width,
            run.height,
            premultiplied_rgba(rgba, run.sample),
        );
    }
}

pub(super) fn box_center(box_rectangle: Rect) -> (i32, i32) {
    (
        box_rectangle.x + box_rectangle.width / 2,
        box_rectangle.y + box_rectangle.height / 2,
    )
}

pub(super) fn push_status_mark_in(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    mark: StatusMark,
    box_rectangle: Rect,
    half: i32,
    rgba: [u8; 4],
) {
    push_status_mark(scene, grid, mark, box_center(box_rectangle), half, rgba);
}

pub(super) fn push_icon(
    elements: &mut Vec<SolidSceneElement>,
    patches: &[(i32, i32, i32, i32)],
    x: i32,
    y: i32,
    rgba: [u8; 4],
) {
    for (dx, dy, width, height) in patches.iter().copied() {
        push_solid(
            elements,
            Rect {
                x: x + dx,
                y: y + dy,
                width,
                height,
            },
            rgba,
            false,
        );
    }
}

/// Draws a patch mark at `(x, y)` as raw solid rectangles under the default icon-set theme, or
/// pixel-sampled from `ink_figure` with style weight, corners, and hollowing otherwise.
pub(super) fn push_patch_mark(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    mark: PatchMark,
    x: i32,
    y: i32,
    rgba: [u8; 4],
) {
    if seeddesk_ui::appearance::icon_set::Style::current().is_as_designed() {
        push_icon(elements, mark.rects(), x, y, rgba);
        return;
    }
    let (width, height) = mark.size();
    let runs = shell_art(ShellArt::Patch(mark), grid.scale_percent, || {
        let scale = grid.scale_percent as f32 / 100.0;
        let figure = ink_figure(seeddesk_ui::appearance::icon_set::Icon::Patch(mark));
        let (middle_x, middle_y) = (width as f32 / 2.0, height as f32 / 2.0);
        let margin = (PATCH_MARK_MARGIN * scale).ceil() as i32;
        coverage_runs(
            -margin,
            -margin,
            (width as f32 * scale).ceil() as i32 + margin,
            (height as f32 * scale).ceil() as i32 + margin,
            |device_x, device_y| {
                figure.covers(device_x / scale - middle_x, device_y / scale - middle_y)
            },
        )
    });
    push_coverage_runs(
        elements,
        grid,
        &runs,
        Rect {
            x,
            y,
            width,
            height,
        },
        rgba,
    );
}

/// How far past its grid a rectangle mark drawn heavier than designed may
/// reach, in logical pixels.
const PATCH_MARK_MARGIN: f32 = 3.0;

/// Draws a solid backing plate (plain solid under the default theme, styled corners sampled per
/// pixel otherwise); always stays solid regardless of theme fill style so marks on it remain
/// legible.
pub(super) fn push_mark_plate(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    rectangle: Rect,
    rgba: [u8; 4],
) {
    push_mark_box(elements, grid, rectangle, 0, rgba);
}

/// Draws the fallback frame where a picture failed to arrive, using the shell's plain outline under
/// the default icon-set theme and matching the style's line weight and corners otherwise.
pub(super) fn push_mark_frame(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    rectangle: Rect,
    rgba: [u8; 4],
) {
    let wall = shell_shape().edge.max(1);
    push_mark_box(elements, grid, rectangle, wall, rgba);
}

fn push_mark_box(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    rectangle: Rect,
    wall: i32,
    rgba: [u8; 4],
) {
    use seeddesk_ui::appearance::icon_set::ink::{penned, Shape, Span};
    use seeddesk_ui::appearance::icon_set::Style;
    let style = Style::current();
    if style.is_as_designed() || rectangle.width <= 0 || rectangle.height <= 0 {
        if wall == 0 {
            push_solid(elements, rectangle, rgba, false);
        } else {
            push_border(elements, rectangle, rgba);
        }
        return;
    }
    let (width, height) = (rectangle.width, rectangle.height);
    let runs = shell_art(
        ShellArt::MarkBox {
            width,
            height,
            wall,
        },
        grid.scale_percent,
        || {
            let scale = grid.scale_percent as f32 / 100.0;
            let (width_f, height_f) = (width as f32, height as f32);
            let wall = wall as f32 * style.weight();
            // As round or as cut as the style turns a line of the frame's own
            // weight, or a third of a plate's height, never more than half
            // the box holds.
            let corner = if wall > 0.0 {
                wall * 1.5
            } else {
                height_f / 3.0
            }
            .min(width_f / 2.0)
            .min(height_f / 2.0);
            let boxed = |left: f32, top: f32, right: f32, bottom: f32, corner: f32| {
                let shape = Shape::Box {
                    x: Span::between(left, right),
                    y: Span::between(top, bottom),
                };
                match style.pen() {
                    Some(pen) if corner > 0.0 => penned(shape, pen, corner / 1.5),
                    _ => vec![shape],
                }
            };
            let outer = boxed(0.0, 0.0, width_f, height_f, corner);
            let inner = if wall > 0.0 {
                boxed(
                    wall,
                    wall,
                    width_f - wall,
                    height_f - wall,
                    (corner - wall).max(0.0),
                )
            } else {
                Vec::new()
            };
            coverage_runs(
                0,
                0,
                (width_f * scale).ceil() as i32,
                (height_f * scale).ceil() as i32,
                |x, y| {
                    let (x, y) = (x / scale, y / scale);
                    outer.iter().any(|shape| shape.covers(x, y))
                        && !inner.iter().any(|shape| shape.covers(x, y))
                },
            )
        },
    );
    push_coverage_runs(elements, grid, &runs, rectangle, rgba);
}

pub(super) fn push_border(elements: &mut Vec<SolidSceneElement>, rectangle: Rect, rgba: [u8; 4]) {
    let width = shell_shape().edge;
    for edge in [
        Rect {
            height: width,
            ..rectangle
        },
        Rect {
            y: rectangle.bottom() - width,
            height: width,
            ..rectangle
        },
        Rect { width, ..rectangle },
        Rect {
            x: rectangle.right() - width,
            width,
            ..rectangle
        },
    ] {
        push_solid(elements, edge, rgba, false);
    }
}

pub(super) fn push_arrow(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    center_x: i32,
    center_y: i32,
    pointing_right: bool,
    rgba: [u8; 4],
) {
    push_patch_mark(
        elements,
        grid,
        if pointing_right {
            PatchMark::StepRight
        } else {
            PatchMark::StepLeft
        },
        center_x - 2,
        center_y - 4,
        rgba,
    );
}

pub(super) const START_MENU_DRAW: WidgetSite = widget_site!(Draw);

pub(super) use seeddesk_shell_paint::primitives::push_solid;

#[cfg(test)]
pub(super) mod bar_notice_palette_checks {
    use super::*;

    pub(in crate::desktop) fn assert_bar_notice_light_palette_const() {
        // Compile-time evaluation proves `BarNoticePalette::light()` is a pure
        // constant with zero runtime lookup into `SHIPPED`.
        const LIGHT: BarNoticePalette = BarNoticePalette::light();
        assert_eq!(BarNoticePalette::light(), LIGHT);
        assert_eq!(LIGHT, BarNoticePalette::LIGHT);
        assert_eq!(LIGHT.warning.to_rgba(), [0x6c, 0x49, 0x00, 0xff]);
        assert_eq!(LIGHT.on_warning.to_rgba(), [0xee, 0xea, 0xe5, 0xff]);
        assert_eq!(LIGHT.recording.to_rgba(), [0xae, 0x2b, 0x23, 0xff]);
        assert_eq!(LIGHT.text.to_rgba(), [0x1b, 0x18, 0x13, 0xff]);
        assert_eq!(LIGHT.status_dim.to_rgba(), [0x50, 0x4c, 0x47, 0xff]);
        assert_eq!(LIGHT.volume_muted.to_rgba(), [0x50, 0x4c, 0x47, 0xff]);
        assert_eq!(LIGHT.panel_disabled.to_rgba(), [0x50, 0x4c, 0x47, 0xff]);
        assert_eq!(LIGHT.button_hover.to_rgba(), [0xcb, 0xc0, 0xac, 0xff]);
        assert_eq!(LIGHT.scheme, Scheme::Light);
        assert!(LIGHT.contrasts_with([0xff, 0xff, 0xff]));
        assert!(LIGHT.contrasts_with([0xef, 0xea, 0xe0]));
    }
}
